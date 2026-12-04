//! Round 1349 — a store as git holds it: at a revision, or in the index.
//!
//! The ledger may be sealed into segments (Round 1344), so the store a revision
//! committed is its main file with every segment it lists, read from the SAME
//! revision and spliced in. Validate's committed-store reader (Round 1345) and
//! `check-sequence-stamp` both read a store this way, so the reading lives here
//! once: the object lookup, the blob read, and the splice.

use std::path::Path;

use serde_json::Value;

/// Where in git a store is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitSide<'a> {
    /// The tree a revision committed (`<rev>:<path>`).
    Revision(&'a str),
    /// The index: what the next commit would hold (`:<path>`).
    Index,
}

impl GitSide<'_> {
    /// The object spec of `relative` (a path relative to the directory git runs
    /// in) on this side.
    pub fn spec(&self, relative: &str) -> String {
        match self {
            GitSide::Revision(rev) => format!("{rev}:./{relative}"),
            GitSide::Index => format!(":./{relative}"),
        }
    }

    fn describe(&self) -> String {
        match self {
            GitSide::Revision(rev) => format!("at {rev}"),
            GitSide::Index => "in the index".to_string(),
        }
    }
}

/// The object id `spec` names, run in `dir`; `Ok(None)` when git has no such
/// object (outside a repository, before the first commit, or a path not there).
pub fn object_id(dir: &Path, spec: &str) -> Result<Option<String>, String> {
    let out = mnemosyne_core::git_in(dir)
        .args(["rev-parse", "--verify", "--quiet", spec])
        .output()
        .map_err(|_| "git is not runnable here".to_string())?;
    if !out.status.success() {
        return Ok(None);
    }
    Ok(Some(
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
    ))
}

/// The bytes of blob `id`; `Ok(None)` when git cannot produce it.
pub fn blob(dir: &Path, id: &str) -> Result<Option<Vec<u8>>, String> {
    let out = mnemosyne_core::git_in(dir)
        .args(["cat-file", "blob", id])
        .output()
        .map_err(|_| "git is not runnable here".to_string())?;
    Ok(out.status.success().then_some(out.stdout))
}

/// One file of `side`, by its path relative to `dir`.
pub fn file(dir: &Path, side: GitSide<'_>, relative: &str) -> Result<Vec<u8>, String> {
    let missing = || format!("git has no `{relative}` {}", side.describe());
    let id = object_id(dir, &side.spec(relative))?.ok_or_else(missing)?;
    blob(dir, &id)?.ok_or_else(missing)
}

/// The store `side` holds for the sidecar `sidecar`, as the ONE ledger it is:
/// the raw main document with every segment it lists spliced in from the same
/// side. A segment that cannot be read, or that disagrees with the sha256 the
/// main file records, is an error, never a shorter ledger.
pub fn spliced_store(sidecar: &Path, side: GitSide<'_>) -> Result<Value, String> {
    let dir = sidecar
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = sidecar
        .file_name()
        .ok_or_else(|| format!("`{}` names no file", sidecar.display()))?
        .to_string_lossy();
    let main = file(dir, side, &name)?;
    let mut store: Value = serde_json::from_slice(&main)
        .map_err(|_| format!("the store {} does not parse as JSON", side.describe()))?;
    mnemosyne_atomic::splice_ledger_segments_from(&mut store, |f| file(dir, side, f))
        .map_err(|e| format!("the ledger {} cannot be read whole: {e}", side.describe()))?;
    Ok(store)
}
