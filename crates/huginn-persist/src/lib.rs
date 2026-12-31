//! Session transcripts, session-scoped goals and todos, and memory files.

use anyhow::{Context, Result};
use std::path::Path;

pub mod memory;
pub mod session;
pub mod state;

/// Write bytes to a unique temp file then rename atomically.
///
/// Uses a unique temp name (`.<pid>.<counter>.tmp`) so concurrent writers
/// never clobber each other's in-flight temp file, and removes the temp file
/// if writing or renaming fails.
pub(crate) fn write_atomic(path: &Path, content: &[u8]) -> Result<()> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let unique = format!(".{}.{}.tmp", std::process::id(), n);
    let tmp = path.with_extension(unique);
    let write_res = std::fs::write(&tmp, content).context("write temp file");
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return write_res;
    }
    let rename_res = std::fs::rename(&tmp, path).context("rename temp file");
    if rename_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    rename_res
}
