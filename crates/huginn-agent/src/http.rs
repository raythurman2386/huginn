//! HTTP transport, retry/400-fallback, provider compatibility cache, and wire
//! serialization for OpenAI-compatible `/chat/completions` requests.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tokio::sync::mpsc;

use super::core::Agent;
use huginn_proto::{cap_http_body, AgentError, AgentEvent, ChatMessage};

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
/// Process-wide: whether `stream_options.include_usage` is tolerated per
/// provider base URL. TUI/ACP rebuild `Agent` every turn, so this must live
/// outside the struct or every prompt re-probes with a 400.
static USAGE_COMPAT: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
static REASONING_REPLAY: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();

fn usage_compat_map() -> &'static Mutex<HashMap<String, bool>> {
    USAGE_COMPAT.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn load_usage_supported(base_url: &str) -> bool {
    usage_compat_map()
        .lock()
        .ok()
        .and_then(|g| g.get(base_url).copied())
        .unwrap_or(true)
}

pub(crate) fn store_usage_supported(base_url: &str, supported: bool) {
    if let Ok(mut g) = usage_compat_map().lock() {
        g.insert(base_url.to_string(), supported);
    }
}

fn reasoning_replay_map() -> &'static Mutex<HashMap<String, bool>> {
    REASONING_REPLAY.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn load_reasoning_replay(base_url: &str) -> bool {
    reasoning_replay_map()
        .lock()
        .ok()
        .and_then(|g| g.get(base_url).copied())
        .unwrap_or(true)
}

pub(crate) fn store_reasoning_replay(base_url: &str, supported: bool) {
    if let Ok(mut g) = reasoning_replay_map().lock() {
        g.insert(base_url.to_string(), supported);
    }
}

/// Default timeout (seconds) waiting for HTTP response headers (TTFB).
const DEFAULT_HTTP_FIRST_BYTE_TIMEOUT_SECS: u64 = 120;

/// Read `HUGINN_HTTP_TIMEOUT_SECS` (clamped to >= 5s) or return the default.
pub(crate) fn http_first_byte_timeout() -> std::time::Duration {
    let secs = std::env::var("HUGINN_HTTP_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.max(5))
        .unwrap_or(DEFAULT_HTTP_FIRST_BYTE_TIMEOUT_SECS);
    std::time::Duration::from_secs(secs)
}

/// Shared HTTP client so each TUI send does not re-init TLS.
pub(crate) fn shared_http_client() -> Result<reqwest::Client> {
    if let Some(client) = HTTP_CLIENT.get() {
        return Ok(client.clone());
    }
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .context("build HTTP client")?;
    Ok(HTTP_CLIENT.get_or_init(|| client.clone()).clone())
}

impl Agent {
    /// Build and send the request with auth headers, applying retry logic
    /// for transient failures (connection errors, 5xx, 429).
    ///
    /// Usage-request fallback: if the provider answers 400 and the error body
    /// blames `stream_options`, the field is stripped, the incompatibility is
    /// cached process-wide for this base URL, and the request is retried
    /// without consuming a transient-retry slot.
    pub(crate) async fn send_with_retry(
        &mut self,
        url: &str,
        body: &mut Value,
        tx: &mpsc::Sender<AgentEvent>,
    ) -> Result<reqwest::Response, AgentError> {
        let max_retries = 3usize;
        let mut delay = std::time::Duration::from_secs(1);
        let mut attempt = 0usize;
        let mut grok_refreshed = false;

        while attempt < max_retries {
            let mut req = self
                .client
                .post(url)
                .header("Content-Type", "application/json");
            req = self.settings.apply_auth(req);
            if self.settings.provider.name == "grok" {
                if let Some(id) =
                    conversation_id_from_state_dir(self.settings.session_state_dir.as_deref())
                {
                    req = req.header("x-grok-conv-id", id);
                }
            }

            let first_byte_timeout = http_first_byte_timeout();
            let send_res =
                match tokio::time::timeout(first_byte_timeout, req.json(body).send()).await {
                    Ok(res) => res,
                    Err(_) => {
                        if attempt + 1 < max_retries {
                            attempt += 1;
                            let _ = tx
                                .send(AgentEvent::Retry {
                                    attempt,
                                    delay_ms: delay.as_millis() as u64,
                                })
                                .await;
                            tokio::time::sleep(delay).await;
                            delay *= 2;
                            continue;
                        }
                        return Err(AgentError::ProviderUnreachable {
                            provider: self.settings.provider.name.clone(),
                            url: url.to_string(),
                            detail: format!(
                                "timed out waiting for response headers after {}s",
                                first_byte_timeout.as_secs()
                            ),
                        });
                    }
                };
            match send_res {
                Ok(resp) if resp.status().is_success() => return Ok(resp),

                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if status == 401 && self.settings.provider.name == "grok" && !grok_refreshed {
                        let _ = resp.text().await;
                        grok_refreshed = true;
                        match tokio::task::spawn_blocking(huginn_config::grok_auth::force_refresh)
                            .await
                        {
                            Ok(Ok(token)) => {
                                tracing::info!("grok auth: refreshed session after HTTP 401");
                                self.settings.provider.api_key = Some(token);
                                continue;
                            }
                            Ok(Err(e)) => {
                                return Err(AgentError::HttpError {
                                    provider: self.settings.provider.name.clone(),
                                    status,
                                    body: format!(
                                        "{e}. Run `grok login` (or `huginn login`), then retry."
                                    ),
                                });
                            }
                            Err(e) => {
                                return Err(AgentError::HttpError {
                                    provider: self.settings.provider.name.clone(),
                                    status,
                                    body: format!("token refresh task failed: {e}"),
                                });
                            }
                        }
                    }
                    if status == 404 {
                        let text = resp.text().await.unwrap_or_default();
                        if text.contains("model") && text.to_lowercase().contains("not found") {
                            return Err(AgentError::ModelNotFound {
                                provider: self.settings.provider.name.clone(),
                                model: self.settings.model.clone(),
                            });
                        }
                        return Err(AgentError::HttpError {
                            provider: self.settings.provider.name.clone(),
                            status,
                            body: cap_http_body(text),
                        });
                    }
                    if status == 400
                        && (body.get("reasoning_effort").is_some()
                            || body.get("stream_options").is_some()
                            || body_has_reasoning_content(body))
                    {
                        let text = resp.text().await.unwrap_or_default();
                        let (dropped_effort, dropped_usage, dropped_reasoning) =
                            strip_rejected_optional_fields(body, &text);
                        if dropped_effort {
                            self.settings.reasoning_effort = None;
                            tracing::info!(
                                "provider rejected reasoning_effort (400); retrying without it"
                            );
                        }
                        if dropped_usage {
                            self.usage_supported = false;
                            store_usage_supported(self.settings.base_url(), false);
                            tracing::info!(
                                "provider rejected stream_options.include_usage (400); \
                                 retrying without it — usage calibration disabled for this provider"
                            );
                        }
                        if dropped_reasoning {
                            self.reasoning_replay = false;
                            store_reasoning_replay(self.settings.base_url(), false);
                            tracing::warn!(
                                "provider rejected reasoning_content (400); \
                                 retrying without replayed reasoning"
                            );
                            if attempt + 1 >= max_retries {
                                return Err(AgentError::HttpError {
                                    provider: self.settings.provider.name.clone(),
                                    status,
                                    body: cap_http_body(text),
                                });
                            }
                            attempt += 1;
                        }
                        if dropped_effort || dropped_usage || dropped_reasoning {
                            continue;
                        }
                        return Err(AgentError::HttpError {
                            provider: self.settings.provider.name.clone(),
                            status,
                            body: cap_http_body(text),
                        });
                    }
                    if ((500..600).contains(&status) || status == 429) && attempt + 1 < max_retries
                    {
                        attempt += 1;
                        let _ = tx
                            .send(AgentEvent::Retry {
                                attempt,
                                delay_ms: delay.as_millis() as u64,
                            })
                            .await;
                        tokio::time::sleep(delay).await;
                        delay *= 2;
                        continue;
                    }
                    let text = resp.text().await.unwrap_or_default();
                    return Err(AgentError::HttpError {
                        provider: self.settings.provider.name.clone(),
                        status,
                        body: cap_http_body(text),
                    });
                }
                Err(e) if e.is_connect() || e.is_timeout() => {
                    if attempt + 1 < max_retries {
                        attempt += 1;
                        let _ = tx
                            .send(AgentEvent::Retry {
                                attempt,
                                delay_ms: delay.as_millis() as u64,
                            })
                            .await;
                        tokio::time::sleep(delay).await;
                        delay *= 2;
                        continue;
                    }
                    return Err(AgentError::ProviderUnreachable {
                        provider: self.settings.provider.name.clone(),
                        url: url.to_string(),
                        detail: e.to_string(),
                    });
                }
                Err(e) => {
                    return Err(AgentError::ProviderUnreachable {
                        provider: self.settings.provider.name.clone(),
                        url: url.to_string(),
                        detail: e.to_string(),
                    });
                }
            }
        }
        Err(AgentError::HttpError {
            provider: self.settings.provider.name.clone(),
            status: 503,
            body: "retries exhausted — all attempts failed with transient errors".into(),
        })
    }
}

/// Drop optional request fields the provider's 400 body actually names.
///
/// Returns `(dropped_reasoning_effort, dropped_stream_options, dropped_reasoning_content)`.
pub(crate) fn strip_rejected_optional_fields(
    body: &mut Value,
    error_text: &str,
) -> (bool, bool, bool) {
    let mut dropped_effort = false;
    let mut dropped_usage = false;
    let mut dropped_reasoning = false;
    let lower = error_text.to_lowercase();
    if body.get("reasoning_effort").is_some()
        && lower.contains("reasoning")
        && !lower.contains("reasoning_content")
    {
        if let Some(obj) = body.as_object_mut() {
            obj.remove("reasoning_effort");
        }
        dropped_effort = true;
    }
    if lower.contains("reasoning_content") && strip_reasoning_fields(body) {
        dropped_reasoning = true;
    }
    if body.get("stream_options").is_some() && error_text.contains("stream_options") {
        if let Some(obj) = body.as_object_mut() {
            obj.remove("stream_options");
        }
        dropped_usage = true;
    }
    (dropped_effort, dropped_usage, dropped_reasoning)
}

/// Session id derived from `{sessions}/{id}/state`.
pub(crate) fn conversation_id_from_state_dir(
    state_dir: Option<&std::path::Path>,
) -> Option<String> {
    let dir = state_dir?;
    let id = dir.parent().and_then(|p| p.file_name())?.to_string_lossy();
    if id.is_empty() || id == "state" {
        None
    } else {
        Some(id.into_owned())
    }
}

pub(crate) fn completion_body(
    model: &str,
    tools: &Value,
    messages: &[ChatMessage],
    temperature: f64,
    max_tokens: u32,
    stream: bool,
) -> Value {
    let mut body = serde_json::Map::new();
    body.insert("model".into(), json!(model));
    body.insert("tools".into(), tools.clone());
    body.insert("tool_choice".into(), json!("auto"));
    body.insert("messages".into(), request_messages_json(messages));
    body.insert("temperature".into(), json!(temperature));
    body.insert("max_tokens".into(), json!(max_tokens));
    body.insert("stream".into(), json!(stream));
    Value::Object(body)
}

fn body_has_reasoning_content(body: &Value) -> bool {
    body.get("messages")
        .and_then(|m| m.as_array())
        .is_some_and(|msgs| msgs.iter().any(|m| m.get("reasoning_content").is_some()))
}

/// Remove replayed `reasoning_content` fields. Returns whether any were present.
pub(crate) fn strip_reasoning_fields(body: &mut Value) -> bool {
    let Some(messages) = body.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return false;
    };
    let mut removed = false;
    for msg in messages {
        if let Some(obj) = msg.as_object_mut() {
            if obj.remove("reasoning_content").is_some() {
                removed = true;
            }
        }
    }
    removed
}

/// Serialize chat messages for the wire format.
///
/// Assistant messages that only carry `tool_calls` omit `content` in our
/// in-memory type (`None` + `skip_serializing_if`). Some OpenAI-compatible
/// validators want an explicit `"content": null` instead — emit that here
/// without changing the persisted `ChatMessage` shape. The persisted `usage`
/// meter is stripped so provider-bound bodies never echo local bookkeeping.
pub(crate) fn request_messages_json(messages: &[ChatMessage]) -> Value {
    Value::Array(
        messages
            .iter()
            .map(|m| {
                let mut v = serde_json::to_value(m).unwrap_or_else(|_| json!({}));
                if let Some(obj) = v.as_object_mut() {
                    obj.remove("usage");
                    if m.tool_calls.is_some() && !obj.contains_key("content") {
                        obj.insert("content".into(), Value::Null);
                    }
                }
                v
            })
            .collect(),
    )
}

#[cfg(test)]
mod wire_format_tests {
    use super::request_messages_json;
    use huginn_proto::{ChatMessage, FunctionCall, ToolCall};
    use huginn_tokenizer::TokenUsage;
    use serde_json::json;

    #[test]
    fn request_messages_json_sets_null_content_for_tool_only_assistant() {
        let msgs = vec![ChatMessage {
            role: "assistant".into(),
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "c1".into(),
                type_: "function".into(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: r#"{"path":"a"}"#.into(),
                },
            }]),
            tool_call_id: None,
            reasoning_content: None,
            usage: None,
        }];
        let v = request_messages_json(&msgs);
        let obj = v.as_array().unwrap()[0].as_object().unwrap();
        assert!(obj.get("content").unwrap().is_null());
        assert!(obj.get("tool_calls").is_some());
    }

    #[test]
    fn request_messages_json_keeps_text_content() {
        let msgs = vec![ChatMessage {
            role: "assistant".into(),
            content: Some("hi".into()),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            usage: None,
        }];
        let v = request_messages_json(&msgs);
        assert_eq!(v.as_array().unwrap()[0]["content"], json!("hi"));
    }

    #[test]
    fn request_messages_json_strips_usage_from_replayed_history() {
        let msgs = vec![ChatMessage {
            role: "assistant".into(),
            content: Some("hi".into()),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            usage: Some(TokenUsage {
                prompt_tokens: 12,
                completion_tokens: 3,
                total_tokens: 15,
                cached_tokens: 0,
                reasoning_tokens: 0,
            }),
        }];
        let v = request_messages_json(&msgs);
        assert!(v.as_array().unwrap()[0].get("usage").is_none());
    }

    #[test]
    fn stream_options_rejection_still_strips_when_effort_is_set() {
        let mut body = json!({
            "reasoning_effort": "low",
            "stream_options": {"include_usage": true}
        });
        let (effort, usage, reasoning) =
            super::strip_rejected_optional_fields(&mut body, "unknown field stream_options");
        assert!(!effort);
        assert!(usage);
        assert!(!reasoning);
        assert!(body.get("reasoning_effort").is_some());
        assert!(body.get("stream_options").is_none());
    }

    #[test]
    fn reasoning_content_is_replayed_and_usage_is_not() {
        let msgs = vec![ChatMessage {
            role: "assistant".into(),
            content: Some("hi".into()),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: Some("plan".into()),
            usage: Some(TokenUsage {
                prompt_tokens: 12,
                completion_tokens: 3,
                total_tokens: 15,
                cached_tokens: 0,
                reasoning_tokens: 0,
            }),
        }];
        let v = request_messages_json(&msgs);
        let obj = &v.as_array().unwrap()[0];
        assert_eq!(obj["reasoning_content"], json!("plan"));
        assert!(obj.get("usage").is_none());
    }

    #[test]
    fn reasoning_content_rejection_does_not_drop_effort() {
        let mut body = json!({
            "reasoning_effort": "low",
            "messages": [{"role": "assistant", "reasoning_content": "x"}]
        });
        let (effort, usage, reasoning) =
            super::strip_rejected_optional_fields(&mut body, "unknown field reasoning_content");
        assert!(!effort);
        assert!(!usage);
        assert!(reasoning);
        assert!(body.get("reasoning_effort").is_some());
        assert!(body["messages"][0].get("reasoning_content").is_none());
    }

    #[test]
    fn reasoning_content_rejection_is_a_noop_when_absent() {
        let mut body = json!({
            "messages": [{"role": "assistant", "content": "hi"}]
        });
        let (effort, usage, reasoning) =
            super::strip_rejected_optional_fields(&mut body, "unknown field reasoning_content");
        assert!(!effort);
        assert!(!usage);
        assert!(!reasoning);
    }

    #[test]
    fn reasoning_rejection_strips_only_effort() {
        let mut body = json!({"reasoning_effort": "high", "model": "grok-4.7"});
        let (effort, usage, reasoning) =
            super::strip_rejected_optional_fields(&mut body, "Unsupported reasoning_effort");
        assert!(effort);
        assert!(!usage);
        assert!(!reasoning);
        assert!(body.get("reasoning_effort").is_none());
    }
}
