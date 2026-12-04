//! A single entry point for choosing a writable scratch (temporary) directory.
//!
//! Callers used to reach for `std::env::temp_dir()` directly. On machines whose
//! security policy denies a freshly built binary write access to the system temp
//! directory, that made `install` fail and turned ordinary tests red. This module
//! centralises the choice and falls back through a short list of writable
//! candidates, so production code and tests share one rule and one failure mode.
//!
//! ```no_run
//! use sheen_core::scratch;
//!
//! let scratch = scratch::scratch_dir("extract").expect("a writable scratch dir");
//! std::fs::write(scratch.path().join("manifest.json"), b"{}").unwrap();
//! // The directory, and everything in it, is removed when `scratch` drops.
//! ```
#![allow(clippy::module_name_repetitions)]

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Distinguishes scratch directories created within one process.
static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// Prefix every scratch directory name starts with. `Drop` and `sweep_stale`
/// both key off it.
const PREFIX: &str = "sheen-";

/// A writable, uniquely named scratch directory that deletes itself on drop.
#[derive(Debug)]
pub struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    /// The directory this handle owns.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Release the directory so it is **not** deleted on drop; the caller then
    /// owns cleanup. Used where a stable root must outlive this handle.
    #[must_use]
    pub fn into_path(self) -> PathBuf {
        let mut this = std::mem::ManuallyDrop::new(self);
        std::mem::take(&mut this.path)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Why every candidate directory was rejected.
#[derive(Debug, Clone)]
pub struct ScratchError {
    attempted: Vec<PathBuf>,
}

impl ScratchError {
    /// The candidate base directories that were tried, in order.
    #[must_use]
    pub fn attempted(&self) -> &[PathBuf] {
        &self.attempted
    }
}

impl fmt::Display for ScratchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "no writable scratch directory among {} candidate(s)",
            self.attempted.len()
        )
    }
}

impl std::error::Error for ScratchError {}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

/// Candidate base directories, most specific first. Duplicates are dropped while
/// keeping order. A candidate's validity is decided by trying to create a
/// directory under it, so an unset or empty environment variable simply omits
/// that candidate.
fn candidates() -> Vec<PathBuf> {
    let mut bases: Vec<PathBuf> = Vec::new();
    // An explicit override always wins, so a user or CI can pin the location.
    if let Some(dir) = non_empty_env("SHEEN_SCRATCH_DIR") {
        bases.push(PathBuf::from(dir));
    }
    // Cargo sets this for integration tests / benches; it is a guaranteed
    // writable per-package temp root while running under `cargo test`.
    if let Some(dir) = non_empty_env("CARGO_TARGET_TMPDIR") {
        bases.push(PathBuf::from(dir));
    }
    // The historical default.
    bases.push(std::env::temp_dir());
    // A project-local fallback next to the current working directory.
    if let Ok(cwd) = std::env::current_dir() {
        bases.push(cwd.join(".sheen-tmp"));
    }
    // A stable anchor inside the crate this module is compiled into. Normally
    // writable even when the system temp directory is locked down, which is the
    // exact situation this module exists to survive.
    bases.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".sheen-tmp"));

    let mut unique: Vec<PathBuf> = Vec::with_capacity(bases.len());
    for base in bases {
        if !unique.contains(&base) {
            unique.push(base);
        }
    }
    unique
}

/// Try each candidate in order, returning a unique scratch directory under the
/// first that accepts a `create_dir_all`.
fn pick_dir(bases: &[PathBuf], kind: &str) -> Result<ScratchDir, ScratchError> {
    let pid = std::process::id();
    let mut attempted = Vec::with_capacity(bases.len());
    for base in bases {
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("{PREFIX}{kind}-{pid}-{seq}"));
        match std::fs::create_dir_all(&path) {
            Ok(()) => return Ok(ScratchDir { path }),
            Err(_) => attempted.push(base.clone()),
        }
    }
    Err(ScratchError { attempted })
}

/// Create a fresh, writable scratch directory under the first candidate that
/// accepts it. The directory is unique per call and removed on drop.
///
/// # Errors
/// Returns [`ScratchError`] when no candidate directory could be created; the
/// caller maps that to an `io_error` with a hint.
pub fn scratch_dir(kind: &str) -> Result<ScratchDir, ScratchError> {
    pick_dir(&candidates(), kind)
}

/// Best-effort, idempotent cleanup of leftover `sheen-*` scratch directories
/// under every candidate base. Directories still in use by another process
/// simply fail to delete and are skipped. Returns how many were removed.
pub fn sweep_stale() -> usize {
    let mut removed = 0;
    for base in candidates() {
        let Ok(entries) = std::fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_scratch = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(PREFIX))
                && path.is_dir();
            if is_scratch && std::fs::remove_dir_all(&path).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // Scratch tests share the filesystem base directory, and `sweep_stale`
    // removes every `sheen-*` sibling, so they must not run concurrently.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn scratch_dir_is_unique_writable_and_cleans_up_on_drop() {
        let _guard = TEST_LOCK.lock().unwrap();
        let first = scratch_dir("unit-a").expect("a writable scratch dir");
        let second = scratch_dir("unit-b").expect("a writable scratch dir");
        assert_ne!(first.path(), second.path(), "each call must be unique");
        assert!(first.path().is_dir());

        // Prove the directory is usable, then prove Drop removes it.
        std::fs::write(first.path().join("probe.txt"), b"x").unwrap();
        let first_path = first.path().to_path_buf();
        drop(first);
        assert!(!first_path.exists(), "scratch dir must be removed on drop");

        let _ = second;
    }

    #[test]
    fn pick_dir_skips_an_unwritable_candidate_and_uses_the_next() {
        let _guard = TEST_LOCK.lock().unwrap();
        // A known-writable base to place both the blocker file and the good base.
        let anchor = scratch_dir("unit-anchor").expect("a writable scratch dir");
        let good_base = anchor.path().parent().expect("parent").to_path_buf();

        // `<regular-file>/nested` can never be created: its parent is a file.
        let blocker = good_base.join("regular-file");
        std::fs::write(&blocker, b"x").unwrap();
        let unwritable = blocker.join("nested");

        let picked = pick_dir(&[unwritable.clone(), good_base], "fallback")
            .expect("must fall back to the next candidate");
        assert!(picked.path().is_dir());
        assert!(
            !picked.path().starts_with(&unwritable),
            "must not land under the unwritable candidate"
        );

        let _ = anchor;
    }

    #[test]
    fn pick_dir_reports_the_candidates_when_all_fail() {
        let _guard = TEST_LOCK.lock().unwrap();
        let anchor = scratch_dir("unit-anchor2").expect("a writable scratch dir");
        let base = anchor.path().parent().expect("parent").to_path_buf();
        let blocker = base.join("regular-file-2");
        std::fs::write(&blocker, b"x").unwrap();
        let unwritable = blocker.join("nested");

        let err = pick_dir(&[unwritable], "fail").expect_err("all candidates unwritable");
        assert_eq!(err.attempted().len(), 1);
        assert!(err.to_string().contains("no writable scratch"));

        let _ = anchor;
    }

    #[test]
    fn sweep_stale_removes_leftover_scratch_dirs() {
        let _guard = TEST_LOCK.lock().unwrap();
        let handle = scratch_dir("unit-sweep").expect("a writable scratch dir");
        let base = handle.path().parent().expect("parent").to_path_buf();
        let leftover = base.join(format!("sheen-leftover-{}", std::process::id()));
        std::fs::create_dir_all(&leftover).unwrap();

        let removed = sweep_stale();

        assert!(
            !leftover.exists(),
            "sweep must remove leftover scratch dirs"
        );
        assert!(removed >= 1, "at least the planted leftover is removed");

        let _ = handle;
    }
}
