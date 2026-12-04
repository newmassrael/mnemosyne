//! Atomic mutate CLI subcommands — spec mutate API atomic scope
//!.
//!
//! Spec binding: §atomic-store-mutate-api.
//!
//! 10 subcommands cover the 9 atomic Section primitives + 1 atomic ChangelogEntry primitive:
//! - `set-section-intent` — set Section.intent (1-3 sentence summary)
//! - `set-section-rationale` — set Section.rationale_bullets (list)
//! - `set-section-inputs` — set Section.inputs_bullets
//! - `set-section-outputs` — set Section.outputs_bullets
//! - `add-section-caveat` — append to Section.caveats_bullets
//! - `set-section-alternatives` — set Section.alternatives_rejected
//! - `set-section-impact-scope` — set Section.impact_scope (cross-ref list)
//! - `add-section-example` — append to Section.examples (code block)
//! - `add-section-binding` — append to Section.bindings
//!
//! - `append-changelog-entry` — atomic-aware changelog append
//! (decision_summary + changes + verification + impact + carry_forward)
//!
//! Each subcommand:
//! 1. Loads `AtomicStore` from sidecar JSON (default `docs/.atomic/
//! workspace.atomic.json`, configurable via `--sidecar <path>`).
//! 2. Invokes the relevant mutate primitive (T3 threshold validation).
//! 3. Persists the store atomically (temp + rename, pattern).
//! 4. Prints `AtomicMutateReceipt` (text or `--json`).
//!
//! permission boundary: production crate atomic scope only — DESIGN.md / ROADMAP.md
//! / 6-doc scope — 0 mutations. frozen ledger consistency (legacy body /
//! sub_bullets field preserved).

use std::fs;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};

use crate::CliError;
use mnemosyne_atomic::{
    add_inventory_entry, add_section_binding, add_section_caveat, add_section_example,
    append_changelog_entry, append_confirmation_event, remove_inventory_entry, remove_section,
    remove_section_binding, set_inventory_section_ref, set_inventory_status,
    set_ledger_segmentation, set_section_alternatives, set_section_binding_kind,
    set_section_coverage_expectation, set_section_decision_status, set_section_impact_scope,
    set_section_inputs, set_section_intent, set_section_outputs, set_section_parent_doc,
    set_section_parent_section, set_section_rationale, set_section_title,
    set_section_verification_expectation, ArtifactHashes, AtomicMutateError, AtomicMutateReceipt,
    AtomicStore, BindingKind, ChangelogEntryDraft, ConfirmMethod, ConfirmationClaim,
    ConfirmationEvent, Confirmer, ConfirmerKind, ExampleBlock, RejectedAlternative, Verdict,
};
use mnemosyne_config::discover_config;
// Round 730 (DEBT-K) — the parameter-gate op; parsed from the CLI via serde (the
// ONE IntervalOp mapping, no second string-array mirror).
use mnemosyne_core::IntervalOp;
use mnemosyne_core::{
    strip_section_marker, CoverageExpectation, DecisionStatus, InventoryStatus,
    VerificationExpectation,
};
use mnemosyne_ops::cascade::resolve_sidecar;
use mnemosyne_validate::code_refs::{scan_inventory_decay, scan_section_decay};

fn print_receipt(r: &AtomicMutateReceipt, json: bool) {
    if json {
        if let Ok(s) = serde_json::to_string_pretty(r) {
            println!("{}", s);
        }
    } else {
        println!("=== mnemosyne-cli {} ===", r.primitive);
        println!("primitive: {}", r.primitive);
        println!("target_kind: {}", r.target_kind);
        println!("target_id: {}", r.target_id);
        println!("sidecar_path: {}", r.sidecar_path);
        println!("written_bytes: {}", r.written_bytes);
    }
}

fn print_error(e: &AtomicMutateError, json: bool) {
    if json {
        let v = serde_json::json!({
        "kind": match e {
         AtomicMutateError::Validation(_) => "validation",
         AtomicMutateError::NotFound(_) => "not_found",
         AtomicMutateError::FrozenLedger(_) => "frozen_ledger",
         AtomicMutateError::Store(_) => "store",
        },
        "detail": format!("{}", e),
        });
        eprintln!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        eprintln!("=== mnemosyne-cli atomic mutate FAILED ===");
        eprintln!("error: {}", e);
    }
}

/// Read a "bullets" file: one bullet per non-empty line, stripping leading
/// `- ` if present. Empty lines and trailing whitespace are ignored.
fn parse_bullets_file(path: &str) -> Result<Vec<String>> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("bullets-file recovery failed: {}", path))?;
    let bullets: Vec<String> = content
        .lines()
        .map(|l| l.trim_end())
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let s = l.trim_start();
            s.strip_prefix("- ").unwrap_or(s).to_string()
        })
        .collect();
    Ok(bullets)
}

/// A prose field handed over a FILE rather than an inline shell argument.
///
/// Round 971. A changelog entry's three bullet fields have always been
/// file-fed and are therefore out of the shell's reach; `decision_summary` was
/// the one that was not, and it is the one the shell corrupted three times —
/// Round 819 (caught at readback, the append discarded and re-authored), Round
/// 907 (caught at readback, the store reverted to the previous commit and
/// re-appended through a heredoc), Round 969 (NOT caught, and the ledger is
/// append-only so the damage is permanent). A backtick inside a double-quoted
/// shell argument is command substitution: what reaches this primitive is the
/// substitution's OUTPUT, so no invariant it could enforce would ever see the
/// loss. Round 819 wrote the rule in prose — "an id belongs in a file passed
/// to the primitive, never inline in a shell argument" — and the field had no
/// file to be passed in for another hundred and fifty rounds.
///
/// The ONE thing this boundary can still check is the shape the failure takes:
/// silent emptiness. An all-whitespace file is rejected rather than stored.
fn parse_prose_file(path: &str) -> Result<String> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("prose-file recovery failed: {}", path))?;
    let prose = content.trim_end();
    if prose.trim().is_empty() {
        return Err(anyhow!(
            "prose-file is empty after trim: {path} — silent emptiness is the shape \
             the shell-substitution failure takes, so a blank prose field is a \
             reject here, never a stored value"
        ));
    }
    Ok(prose.to_string())
}

fn parse_alternatives_file(path: &str) -> Result<Vec<RejectedAlternative>> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("alternatives-file recovery failed: {}", path))?;
    let mut out = Vec::new();
    for (lineno, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Format: `<alternative> -- <reason>` or `<alternative> — <reason>`.
        let parsed = RejectedAlternative::parse_line(trimmed).ok_or_else(|| {
            anyhow!(
                "alternatives-file:{}: line format violation — `<alternative> -- <reason>` or ` — ` separator required",
                lineno + 1
            )
        })?;
        out.push(parsed);
    }
    Ok(out)
}

/// Parse `--section` or `--section 43` → "43". Owned-`String` adapter over
/// the canonical [`strip_section_marker`] for CLI arg-parse ergonomics
/// (stored in arg structs, used as a `.map(..)` fn pointer).
fn strip_section_prefix(s: &str) -> String {
    strip_section_marker(s).to_string()
}

// ============================================================================
// CLI subcommand entry points (each takes args slice = post-subcommand args)
// ============================================================================

/// ROUND 538's RULE, AT THE BOUNDARY THAT OWNS IT (Round 1000).
///
/// A path typed on the command line is relative to where the USER STANDS, so
/// the CLI — and only the CLI — reads the process's working directory. The
/// shared library used to do this, which meant the same argument resolved
/// against a directory the MCP caller could neither see nor choose.
///
/// # Errors
///
/// If the working directory cannot be read, or the path cannot be made
/// absolute against it.
pub fn cli_path(raw: Option<&str>) -> anyhow::Result<Option<mnemosyne_config::AbsolutePath>> {
    let Some(raw) = raw else { return Ok(None) };
    let cwd =
        std::env::current_dir().map_err(|e| anyhow!("CWD lookup for an explicit CLI path: {e}"))?;
    Ok(Some(mnemosyne_config::AbsolutePath::resolve(&cwd, raw)?))
}

pub fn cmd_set_section_intent(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut intent: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--intent" => {
                intent = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--intent missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let intent = intent.ok_or_else(|| anyhow!("--intent arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        set_section_intent(&mut store, &sidecar_path, &section, &intent),
        json,
    )
}

/// Round 287 / 289 — atomic `add-section` CLI surface (Phase F).
///
/// Replaces the legacy markdown-surgical `add-section` (mutate.rs) with the
/// atomic primitive. Closed-form Section creation: only outline fields
/// (`section_id`, `parent_doc`, `title`, optional `parent_section`); content
/// fields (intent / rationale / etc.) populate via subsequent `set-section-*`
/// calls. The legacy `--body-file` and `--numbered-id` flags are retired —
/// atomic mode has no monolithic body, and section_id is explicit.
pub fn cmd_add_section(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut parent_doc: Option<String> = None;
    let mut title: Option<String> = None;
    let mut parent: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--parent-doc" => {
                parent_doc = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--parent-doc missing"))?
                        .clone(),
                )
            }
            "--title" => {
                title = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--title missing"))?
                        .clone(),
                )
            }
            "--parent" => {
                parent = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--parent missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let parent_doc = parent_doc.ok_or_else(|| anyhow!("--parent-doc arg required"))?;
    let title = title.ok_or_else(|| anyhow!("--title arg required"))?;
    let parent_stripped = parent.as_deref().map(strip_section_prefix);
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_section(
            &mut store,
            &sidecar_path,
            &section,
            &parent_doc,
            &title,
            parent_stripped.as_deref(),
        ),
        json,
    )
}

/// RFC-001 UC-1 "A2" — bulk section-create from a JSON manifest, as one
/// atomic transaction. Manifest = a JSON array of
/// `{section_id, parent_doc, title, parent_section?, normative_excerpt?}`.
/// Per-entry 3-way: absent → create / byte-identical → no-op / divergent →
/// reject the WHOLE manifest. One save for the batch (no-op
/// entries don't count; an all-no-op manifest writes nothing). Reuses
/// `add_section`'s in-memory core — the same single section-create write-path.
pub fn cmd_import_sections(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut manifest: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--manifest" => {
                manifest = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--manifest missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let manifest_path = manifest.ok_or_else(|| anyhow!("--manifest <path> arg required"))?;
    // Round 1001 — through the same boundary as every other CLI path, so one
    // rule covers what the wire OPENS as well as what it hands to `ops`.
    let manifest_path = cli_path(Some(&manifest_path))?.expect("a Some input yields a Some path");
    let raw = fs::read_to_string(manifest_path.as_path())
        .with_context(|| format!("read manifest {manifest_path}"))?;
    let entries: Vec<mnemosyne_atomic::SectionImport> =
        serde_json::from_str(&raw).with_context(|| {
            format!(
                "parse manifest {} (JSON array of section imports)",
                manifest_path
            )
        })?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::import_sections(&mut store, &sidecar_path, &entries),
        json,
    )
}

/// Round 430 — bulk frames + narrative facts from a manifest (one atomic
/// transaction; forward succession refs within the manifest are legal).
pub fn cmd_import_facts(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut manifest: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--manifest" => {
                manifest = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--manifest missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let manifest_path = manifest.ok_or_else(|| anyhow!("--manifest <path> arg required"))?;
    // Round 1001 — through the same boundary as every other CLI path, so one
    // rule covers what the wire OPENS as well as what it hands to `ops`.
    let manifest_path = cli_path(Some(&manifest_path))?.expect("a Some input yields a Some path");
    let raw = fs::read_to_string(manifest_path.as_path())
        .with_context(|| format!("read manifest {manifest_path}"))?;
    let parsed = mnemosyne_atomic::parse_facts_manifest(&raw)
        .map_err(|e| anyhow!("{}", e))
        .with_context(|| {
            format!(
                "parse manifest {} ({})",
                manifest_path,
                mnemosyne_atomic::FACTS_MANIFEST_SHAPE
            )
        })?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::import_facts(&mut store, &sidecar_path, &parsed),
        json,
    )
}

/// Round 430 — register one epistemic frame.
pub fn cmd_add_frame(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut frame_id: Option<String> = None;
    let mut description = String::new();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--frame" => {
                frame_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--frame missing"))?
                        .clone(),
                )
            }
            "--description" => {
                description = iter
                    .next()
                    .ok_or_else(|| anyhow!("--description missing"))?
                    .clone()
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let frame_id = frame_id.ok_or_else(|| anyhow!("--frame arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_frame(&mut store, &sidecar_path, &frame_id, &description),
        json,
    )
}

/// Round 436 — register one world-line branch (the frames-registry
/// symmetry; `main` is known by construction and never registered).
pub fn cmd_add_branch(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut branch_id: Option<String> = None;
    let mut description = String::new();
    let mut forks_from: Option<String> = None;
    let mut forks_at: Option<String> = None;
    let mut converges: Vec<(String, String)> = Vec::new();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--branch" => {
                branch_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--branch missing"))?
                        .clone(),
                )
            }
            "--description" => {
                description = iter
                    .next()
                    .ok_or_else(|| anyhow!("--description missing"))?
                    .clone()
            }
            "--forks-from" => {
                forks_from = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--forks-from missing"))?
                        .clone(),
                )
            }
            "--forks-at" => {
                forks_at = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--forks-at missing"))?
                        .clone(),
                )
            }
            // Round 532 — repeatable `<parent>=<merge-section>` incoming-merge
            // edge of a confluence world-line.
            "--converges" => {
                let pair = iter.next().ok_or_else(|| anyhow!("--converges missing"))?;
                let (parent, at) = pair.split_once('=').ok_or_else(|| {
                    anyhow!("--converges expects `<parent-branch>=<merge-section>`")
                })?;
                converges.push((parent.to_string(), at.to_string()));
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let branch_id = branch_id.ok_or_else(|| anyhow!("--branch arg required"))?;
    let fork = match (&forks_from, &forks_at) {
        (None, None) => None,
        (Some(p), Some(a)) => Some((p.as_str(), a.as_str())),
        _ => return Err(anyhow!("--forks-from and --forks-at must be given together").into()),
    };
    let converges_from: Vec<(&str, &str)> = converges
        .iter()
        .map(|(p, a)| (p.as_str(), a.as_str()))
        .collect();
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_branch(
            &mut store,
            &sidecar_path,
            &branch_id,
            &description,
            fork,
            &converges_from,
        ),
        json,
    )
}

/// Round 437 — register one narrative entity (third registry; the
/// retrieval key for "all facts about X").
pub fn cmd_add_entity(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut entity_id: Option<String> = None;
    let mut kind = String::new();
    let mut description = String::new();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--entity" => {
                entity_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--entity missing"))?
                        .clone(),
                )
            }
            "--kind" => {
                kind = iter
                    .next()
                    .ok_or_else(|| anyhow!("--kind missing"))?
                    .clone()
            }
            "--description" => {
                description = iter
                    .next()
                    .ok_or_else(|| anyhow!("--description missing"))?
                    .clone()
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let entity_id = entity_id.ok_or_else(|| anyhow!("--entity arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_entity(&mut store, &sidecar_path, &entity_id, &kind, &description),
        json,
    )
}

/// Register one entity kind — the vocabulary `--kind` refs on `add-entity`.
/// The members are the consumer's; the substrate only enforces that a kind in
/// use was declared (Round 661's machine-slot rule, invariant 4 routing).
pub fn cmd_add_entity_kind(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut kind_id: Option<String> = None;
    let mut parents: Vec<String> = Vec::new();
    let mut description = String::new();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--kind" => {
                kind_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--kind missing"))?
                        .clone(),
                )
            }
            // Round 732 (DEBT-M) / Round 738 (DAG): the kind's direct super-kinds,
            // forming the inheritance graph — REPEATABLE for multiple inheritance
            // (`--parent weapon --parent magic-item`); each must already be
            // registered (parent-first).
            "--parent" => parents.push(
                iter.next()
                    .ok_or_else(|| anyhow!("--parent missing"))?
                    .clone(),
            ),
            "--description" => {
                description = iter
                    .next()
                    .ok_or_else(|| anyhow!("--description missing"))?
                    .clone()
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let kind_id = kind_id.ok_or_else(|| anyhow!("--kind arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let parents: Vec<&str> = parents.iter().map(String::as_str).collect();
    finalize_mutate(
        mnemosyne_atomic::add_entity_kind(
            &mut store,
            &sidecar_path,
            &kind_id,
            &parents,
            &description,
        ),
        json,
    )
}

/// Round 739 — REPLACE an existing entity-kind's direct super-kinds. `--parent`
/// is REPEATABLE (0..N); an empty set roots the kind. Rejects self, an
/// unregistered parent, or a parent that would close a cycle.
pub fn cmd_set_entity_kind_parents(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut kind_id: Option<String> = None;
    let mut parents: Vec<String> = Vec::new();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--kind" => {
                kind_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--kind missing"))?
                        .clone(),
                )
            }
            "--parent" => parents.push(
                iter.next()
                    .ok_or_else(|| anyhow!("--parent missing"))?
                    .clone(),
            ),
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let kind_id = kind_id.ok_or_else(|| anyhow!("--kind arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let parents: Vec<&str> = parents.iter().map(String::as_str).collect();
    finalize_mutate(
        mnemosyne_atomic::set_entity_kind_parents(&mut store, &sidecar_path, &kind_id, &parents),
        json,
    )
}

/// Round 740 — the remove peer of add-entity-kind. Refuses while any entity,
/// child kind, or predicate endpoint still names it (no orphan); absent rejects.
pub fn cmd_remove_entity_kind(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut kind_id: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--kind" => {
                kind_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--kind missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let kind_id = kind_id.ok_or_else(|| anyhow!("--kind arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::remove_entity_kind(&mut store, &sidecar_path, &kind_id),
        json,
    )
}

/// Round 706 — register one unit of measure (the `quantity` object shape's
/// unit vocabulary). `--unit` mandatory; the members are the consumer's
/// (`day`, `minute`), core never enumerates them (invariant 4).
pub fn cmd_add_unit(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut unit_id: Option<String> = None;
    let mut description = String::new();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--unit" => {
                unit_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--unit missing"))?
                        .clone(),
                )
            }
            "--description" => {
                description = iter
                    .next()
                    .ok_or_else(|| anyhow!("--description missing"))?
                    .clone()
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let unit_id = unit_id.ok_or_else(|| anyhow!("--unit arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_unit(&mut store, &sidecar_path, &unit_id, &description),
        json,
    )
}

/// Round 728 design → Round 729 (DEBT-K) — register a numeric PARAMETER (a
/// meter: affection / karma / gold). `--parameter` mandatory; `--description`
/// optional. Mirrors `add-unit` (the registry precedent).
pub fn cmd_add_parameter(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut param_id: Option<String> = None;
    let mut description = String::new();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--parameter" => {
                param_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--parameter missing"))?
                        .clone(),
                )
            }
            "--description" => {
                description = iter
                    .next()
                    .ok_or_else(|| anyhow!("--description missing"))?
                    .clone()
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let param_id = param_id.ok_or_else(|| anyhow!("--parameter arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_parameter(&mut store, &sidecar_path, &param_id, &description),
        json,
    )
}

/// Round 729 (DEBT-K) — attach a SIGNED per-beat delta to a parameter.
/// `--fact` (the beat fact), `--parameter` (registered), `--delta` (non-zero
/// signed integer) mandatory. The delta is beat metadata (a side-table entry),
/// never evaluated by Mnemosyne (the consumer accumulates the running sum).
pub fn cmd_add_parameter_delta(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut parameter: Option<String> = None;
    let mut delta: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--parameter" => {
                parameter = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--parameter missing"))?
                        .clone(),
                )
            }
            "--delta" => {
                delta = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--delta missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let parameter = parameter.ok_or_else(|| anyhow!("--parameter arg required"))?;
    let delta = delta
        .ok_or_else(|| anyhow!("--delta arg required"))?
        .trim()
        .parse::<i64>()
        .map_err(|_| anyhow!("--delta must be an integer"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_parameter_delta(
            &mut store,
            &sidecar_path,
            &fact_id,
            &parameter,
            delta,
        ),
        json,
    )
}

/// Round 729 (DEBT-K) — remove ONE (fact, parameter) delta (the peer of
/// `add-parameter-delta`). The beat's key is deleted when the last delta goes.
/// Fail-loud if the beat has no delta on that parameter.
pub fn cmd_remove_parameter_delta(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut parameter: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--parameter" => {
                parameter = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--parameter missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let parameter = parameter.ok_or_else(|| anyhow!("--parameter arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::remove_parameter_delta(&mut store, &sidecar_path, &fact_id, &parameter),
        json,
    )
}

/// Round 730 (DEBT-K) — attach a numeric-value THRESHOLD gate to a choice edge.
/// `--fact` (the choice fact), `--parameter` (registered), `--op` (ge|le|eq|gt|lt),
/// `--threshold` (signed integer) mandatory. The gate references the meter
/// DIRECTLY (no boolean proxy), rides ANY fact (no map-edge check), and is never
/// evaluated by Mnemosyne (the consumer accumulates the meter and compares).
pub fn cmd_add_parameter_gate(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut parameter: Option<String> = None;
    let mut op_token: Option<String> = None;
    let mut threshold: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--parameter" => {
                parameter = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--parameter missing"))?
                        .clone(),
                )
            }
            "--op" => op_token = Some(iter.next().ok_or_else(|| anyhow!("--op missing"))?.clone()),
            "--threshold" => {
                threshold = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--threshold missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let parameter = parameter.ok_or_else(|| anyhow!("--parameter arg required"))?;
    let op_token = op_token.ok_or_else(|| anyhow!("--op arg required (ge|le|eq|gt|lt)"))?;
    // Parse the op via serde — the ONE IntervalOp mapping (no second string array
    // mirror, the R629 lesson). The snake_case variant names are ge|le|eq|gt|lt.
    let op: IntervalOp =
        serde_json::from_value(serde_json::Value::String(op_token.trim().to_lowercase()))
            .map_err(|_| anyhow!("--op must be one of ge|le|eq|gt|lt, got `{op_token}`"))?;
    let threshold = threshold
        .ok_or_else(|| anyhow!("--threshold arg required"))?
        .trim()
        .parse::<i64>()
        .map_err(|_| anyhow!("--threshold must be an integer"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_parameter_gate(
            &mut store,
            &sidecar_path,
            &fact_id,
            &parameter,
            op,
            threshold,
        ),
        json,
    )
}

/// Round 730 (DEBT-K) — remove a choice's parameter gate (the peer of
/// `add-parameter-gate`; mirrors `remove-edge-cost`). Drops a stray gate off a
/// fact without retracting the fact. Fail-loud if the fact has no gate.
pub fn cmd_remove_parameter_gate(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::remove_parameter_gate(&mut store, &sidecar_path, &fact_id),
        json,
    )
}

/// Round 709 → DEBT-J — attach a cost to one map edge (the adjacent fact).
/// `--fact` (the adjacent fact id) + `--n` (positive integer) + `--unit`
/// (registered) mandatory. The cost is edge metadata (a side-table entry), not
/// a fact.
pub fn cmd_add_edge_cost(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut n: Option<String> = None;
    let mut unit: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--n" => n = Some(iter.next().ok_or_else(|| anyhow!("--n missing"))?.clone()),
            "--unit" => {
                unit = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--unit missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let n = n
        .ok_or_else(|| anyhow!("--n arg required"))?
        .trim()
        .parse::<i64>()
        .map_err(|_| anyhow!("--n must be an integer"))?;
    let unit = unit.ok_or_else(|| anyhow!("--unit arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_edge_cost(&mut store, &sidecar_path, &fact_id, n, &unit),
        json,
    )
}

/// Round 711 — remove a map edge's cost (the peer of `add-edge-cost`). Drops a
/// stray cost off a NON-edge fact (which `validate-continuity` flags) without
/// retracting the fact, and cleans an out-of-band orphan cost.
pub fn cmd_remove_edge_cost(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::remove_edge_cost(&mut store, &sidecar_path, &fact_id),
        json,
    )
}

/// Round 731 (DEBT-L) — attach a multiset COUNT to a fact: `--fact` (the custody
/// fact) with a POSITIVE `--count` (holds(A,potion) count 5 = A holds 5 potions).
/// Rides any fact (no custody-predicate check); retract cascade-drops it.
pub fn cmd_add_fact_count(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut count: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--count" => {
                count = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--count missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let count = count
        .ok_or_else(|| anyhow!("--count arg required"))?
        .trim()
        .parse::<i64>()
        .map_err(|_| anyhow!("--count must be an integer"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_fact_count(&mut store, &sidecar_path, &fact_id, count),
        json,
    )
}

/// Round 731 — remove a fact's multiset count (the peer of `add-fact-count`).
/// Drops a stray count off a fact without retracting the fact, and cleans an
/// out-of-band orphan count. Fail-loud if none.
pub fn cmd_remove_fact_count(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::remove_fact_count(&mut store, &sidecar_path, &fact_id),
        json,
    )
}

/// Round 717 design → Round 720 — attach a place-access GUARD to one map edge:
/// `--fact` (the adjacent edge fact) REQUIRES `--condition` (the condition fact).
/// Both must exist (a dangling-ref check); the guard is edge metadata (a
/// side-table entry), NEVER evaluated by Mnemosyne (the consumer's job).
pub fn cmd_add_edge_guard(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut condition: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--condition" => {
                condition = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--condition missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let condition = condition.ok_or_else(|| anyhow!("--condition arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_edge_guard(&mut store, &sidecar_path, &fact_id, &condition),
        json,
    )
}

/// Round 720 — remove a map edge's guard (the peer of `add-edge-guard`). Drops a
/// stray guard off a NON-edge fact (which `validate-continuity` flags) without
/// retracting the fact, and cleans an out-of-band orphan guard.
pub fn cmd_remove_edge_guard(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::remove_edge_guard(&mut store, &sidecar_path, &fact_id),
        json,
    )
}

/// Round 722 — remove ONE condition from a map edge's guard SET (the granular
/// peer of `add-edge-guard`). Drops `--condition` from `--fact`'s set; the edge's
/// key is deleted when the set empties. Fail-loud if the edge lacks that condition.
pub fn cmd_remove_edge_guard_condition(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut condition: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--condition" => {
                condition = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--condition missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let condition = condition.ok_or_else(|| anyhow!("--condition arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::remove_edge_guard_condition(
            &mut store,
            &sidecar_path,
            &fact_id,
            &condition,
        ),
        json,
    )
}

/// Round 723 — set (or clear) a map edge guard's K-of-N THRESHOLD. `--threshold k`
/// makes the guard "at least k of the conditions" (1<=k<=len; k==len normalizes to
/// AND); `--clear` reverts to AND (require all). Exactly one of the two is required.
pub fn cmd_set_edge_guard_threshold(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut threshold: Option<usize> = None;
    let mut clear = false;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--threshold" => {
                let v = iter.next().ok_or_else(|| anyhow!("--threshold missing"))?;
                threshold = Some(v.parse::<usize>().map_err(|_| {
                    anyhow!("--threshold must be a non-negative integer, got `{v}`")
                })?);
            }
            "--clear" => clear = true,
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    if threshold.is_some() == clear {
        return Err(anyhow!("provide exactly one of --threshold <k> or --clear").into());
    }
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::set_edge_guard_threshold(&mut store, &sidecar_path, &fact_id, threshold),
        json,
    )
}

/// Round 446 — register one predicate (fourth registry; load-bearing refs
/// the narrative rules key off). `--object-kind entity|token|quantity|fact`
/// mandatory (Round 708 removed free-text `scalar`).
/// Round 701 — optional `--subject-kind` / `--object-entity-kind` declare the
/// required endpoint entity-kind (registered `entity_kinds`); the write path
/// then rejects a fact whose endpoint is not that kind (the spatial-map gate).
pub fn cmd_add_predicate(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut predicate_id: Option<String> = None;
    let mut object_kind: Option<String> = None;
    let mut subject_kind: Option<String> = None;
    let mut object_entity_kind: Option<String> = None;
    let mut object_tokens: Vec<String> = Vec::new();
    let mut description = String::new();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--predicate" => {
                predicate_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--predicate missing"))?
                        .clone(),
                )
            }
            "--object-kind" => {
                object_kind = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--object-kind missing"))?
                        .clone(),
                )
            }
            "--subject-kind" => {
                subject_kind = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--subject-kind missing"))?
                        .clone(),
                )
            }
            "--object-entity-kind" => {
                object_entity_kind = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--object-entity-kind missing"))?
                        .clone(),
                )
            }
            "--object-tokens" => {
                // Comma-separated closed vocabulary (Round 705); required under
                // `--object-kind token`, rejected otherwise (build_predicate).
                object_tokens = iter
                    .next()
                    .ok_or_else(|| anyhow!("--object-tokens missing"))?
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "--description" => {
                description = iter
                    .next()
                    .ok_or_else(|| anyhow!("--description missing"))?
                    .clone()
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let predicate_id = predicate_id.ok_or_else(|| anyhow!("--predicate arg required"))?;
    let object_kind =
        parse_object_kind(&object_kind.ok_or_else(|| anyhow!("--object-kind arg required"))?)?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_predicate(
            &mut store,
            &sidecar_path,
            &predicate_id,
            object_kind,
            subject_kind.as_deref(),
            object_entity_kind.as_deref(),
            &object_tokens,
            &description,
        ),
        json,
    )
}

/// Round 658 — re-type or re-describe an EXISTING predicate. Full replace
/// (PUT), so BOTH `--object-kind` and `--description` are mandatory here even
/// though `add-predicate` defaults the description: omitting one on an update
/// path would wipe it silently, and this primitive exists precisely because
/// silent registry damage had no repair.
pub fn cmd_set_predicate(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut predicate_id: Option<String> = None;
    let mut object_kind: Option<String> = None;
    let mut subject_kind: Option<String> = None;
    let mut object_entity_kind: Option<String> = None;
    let mut object_tokens: Vec<String> = Vec::new();
    let mut description: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--predicate" => {
                predicate_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--predicate missing"))?
                        .clone(),
                )
            }
            "--object-kind" => {
                object_kind = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--object-kind missing"))?
                        .clone(),
                )
            }
            "--subject-kind" => {
                subject_kind = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--subject-kind missing"))?
                        .clone(),
                )
            }
            "--object-entity-kind" => {
                object_entity_kind = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--object-entity-kind missing"))?
                        .clone(),
                )
            }
            "--object-tokens" => {
                object_tokens = iter
                    .next()
                    .ok_or_else(|| anyhow!("--object-tokens missing"))?
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "--description" => {
                description = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--description missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let predicate_id = predicate_id.ok_or_else(|| anyhow!("--predicate arg required"))?;
    let object_kind =
        parse_object_kind(&object_kind.ok_or_else(|| anyhow!("--object-kind arg required"))?)?;
    let description = description.ok_or_else(|| {
        anyhow!("--description arg required (set-predicate is a full replace; state it explicitly)")
    })?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::set_predicate(
            &mut store,
            &sidecar_path,
            &predicate_id,
            object_kind,
            subject_kind.as_deref(),
            object_entity_kind.as_deref(),
            &object_tokens,
            &description,
        ),
        json,
    )
}

/// Round 658 — remove a predicate from the registry. Rejects while any typed
/// leg still names it.
pub fn cmd_remove_predicate(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut predicate_id: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--predicate" => {
                predicate_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--predicate missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let predicate_id = predicate_id.ok_or_else(|| anyhow!("--predicate arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::remove_predicate(&mut store, &sidecar_path, &predicate_id),
        json,
    )
}

/// Round 506 — register one disclosure (discourse) plan: a named telling over
/// the fact base. `--default-mode withhold|state|hint|imply` mandatory (no
/// silent default for a load-bearing policy).
pub fn cmd_add_disclosure_plan(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut telling_id: Option<String> = None;
    let mut default_mode: Option<String> = None;
    let mut description = String::new();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--telling" => {
                telling_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--telling missing"))?
                        .clone(),
                )
            }
            "--default-mode" => {
                default_mode = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--default-mode missing"))?
                        .clone(),
                )
            }
            "--description" => {
                description = iter
                    .next()
                    .ok_or_else(|| anyhow!("--description missing"))?
                    .clone()
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let telling_id = telling_id.ok_or_else(|| anyhow!("--telling arg required"))?;
    let default_mode = default_mode.ok_or_else(|| anyhow!("--default-mode arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_disclosure_plan(
            &mut store,
            &sidecar_path,
            &telling_id,
            &default_mode,
            &description,
        ),
        json,
    )
}

/// Round 506 / 752 — set one per-fact disclosure override within a telling.
/// `--first-at <branch>=<coord>` is repeatable and ACCUMULATES coords per branch
/// into a first-reached trigger SET; `--first-at-threshold <branch>=<k>` pins the
/// K-of-N threshold for a branch (omit = first-reached); `--surface
/// <scene>[,<object>]` is optional (the diegetic carrier).
pub fn cmd_set_disclosure(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut telling_id: Option<String> = None;
    let mut fact_id: Option<String> = None;
    let mut mode: Option<String> = None;
    // branch -> (accumulated coord set, optional threshold). BTreeMap keeps a
    // deterministic branch order for the built reveal list.
    let mut first_at: std::collections::BTreeMap<String, (Vec<String>, Option<usize>)> =
        std::collections::BTreeMap::new();
    let mut surface_scene: Option<String> = None;
    let mut surface_object: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--telling" => {
                telling_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--telling missing"))?
                        .clone(),
                )
            }
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--mode" => {
                mode = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--mode missing"))?
                        .clone(),
                )
            }
            "--first-at" => {
                let raw = iter.next().ok_or_else(|| anyhow!("--first-at missing"))?;
                let (branch, coord) = raw
                    .split_once('=')
                    .ok_or_else(|| anyhow!("--first-at format: <branch>=<coord>"))?;
                first_at
                    .entry(branch.to_string())
                    .or_default()
                    .0
                    .push(coord.to_string());
            }
            "--first-at-threshold" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| anyhow!("--first-at-threshold missing"))?;
                let (branch, k) = raw
                    .split_once('=')
                    .ok_or_else(|| anyhow!("--first-at-threshold format: <branch>=<k>"))?;
                let k = k.parse::<usize>().map_err(|_| {
                    anyhow!("--first-at-threshold k must be a non-negative integer, got `{k}`")
                })?;
                first_at.entry(branch.to_string()).or_default().1 = Some(k);
            }
            "--surface" => {
                let raw = iter.next().ok_or_else(|| anyhow!("--surface missing"))?;
                match raw.split_once(',') {
                    Some((scene, object)) => {
                        surface_scene = Some(scene.to_string());
                        surface_object = Some(object.to_string());
                    }
                    None => surface_scene = Some(raw.clone()),
                }
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let telling_id = telling_id.ok_or_else(|| anyhow!("--telling arg required"))?;
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let mode = mode.ok_or_else(|| anyhow!("--mode arg required"))?;
    let reveals: Vec<mnemosyne_atomic::DisclosureRevealImport> = first_at
        .into_iter()
        .map(
            |(branch, (coords, threshold))| mnemosyne_atomic::DisclosureRevealImport {
                branch,
                coords,
                threshold,
            },
        )
        .collect();
    let surface = surface_scene
        .as_deref()
        .map(|scene| (scene, surface_object.as_deref()));
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::set_disclosure(
            &mut store,
            &sidecar_path,
            mnemosyne_atomic::DisclosureDecision {
                telling_id: &telling_id,
                fact_id: &fact_id,
                mode: &mode,
                first_at: &reveals,
                surface,
            },
        ),
        json,
    )
}

/// Round 752 — add ONE trigger coordinate to a fact's per-world first-reveal SET
/// (the granular peer of `set-disclosure`, mirroring `add-edge-guard`). The
/// override must already exist (set-disclosure); the coord must be a section.
pub fn cmd_add_disclosure_reveal_coord(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let (telling, fact, branch, coord, sidecar, json) = parse_reveal_coord_args(args)?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_disclosure_reveal_coord(
            &mut store,
            &sidecar_path,
            &telling,
            &fact,
            &branch,
            &coord,
        ),
        json,
    )
}

/// Round 752 — remove ONE trigger coordinate from a fact's per-world first-reveal
/// SET (the granular peer of `add-disclosure-reveal-coord`). The branch key is
/// dropped when the set empties; refuses a removal below a set threshold.
pub fn cmd_remove_disclosure_reveal_coord(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let (telling, fact, branch, coord, sidecar, json) = parse_reveal_coord_args(args)?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::remove_disclosure_reveal_coord(
            &mut store,
            &sidecar_path,
            &telling,
            &fact,
            &branch,
            &coord,
        ),
        json,
    )
}

/// Round 752 — set (or clear) a fact's per-world first-reveal K-of-N THRESHOLD
/// (the granular peer of `set-edge-guard-threshold`). `--threshold k` = the
/// k-th-earliest trigger (2<=k<=len; k=1 normalizes to first-reached; k=len =
/// last-reached, kept distinct); `--clear` reverts to first-reached.
pub fn cmd_set_disclosure_reveal_threshold(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut telling: Option<String> = None;
    let mut fact: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut threshold: Option<usize> = None;
    let mut clear = false;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--telling" => {
                telling = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--telling missing"))?
                        .clone(),
                )
            }
            "--fact" => {
                fact = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--branch" => {
                branch = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--branch missing"))?
                        .clone(),
                )
            }
            "--threshold" => {
                let v = iter.next().ok_or_else(|| anyhow!("--threshold missing"))?;
                threshold = Some(v.parse::<usize>().map_err(|_| {
                    anyhow!("--threshold must be a non-negative integer, got `{v}`")
                })?);
            }
            "--clear" => clear = true,
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let telling = telling.ok_or_else(|| anyhow!("--telling arg required"))?;
    let fact = fact.ok_or_else(|| anyhow!("--fact arg required"))?;
    let branch = branch.ok_or_else(|| anyhow!("--branch arg required"))?;
    if threshold.is_some() == clear {
        return Err(anyhow!("provide exactly one of --threshold <k> or --clear").into());
    }
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::set_disclosure_reveal_threshold(
            &mut store,
            &sidecar_path,
            &telling,
            &fact,
            &branch,
            threshold,
        ),
        json,
    )
}

/// Shared `--telling --fact --branch --coord [--sidecar] [--json]` parser for
/// the add/remove disclosure-reveal-coord primitives (Round 752).
#[allow(clippy::type_complexity)]
fn parse_reveal_coord_args(
    args: &[String],
) -> Result<(String, String, String, String, Option<String>, bool)> {
    let mut telling: Option<String> = None;
    let mut fact: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut coord: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--telling" => {
                telling = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--telling missing"))?
                        .clone(),
                )
            }
            "--fact" => {
                fact = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--branch" => {
                branch = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--branch missing"))?
                        .clone(),
                )
            }
            "--coord" => {
                coord = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--coord missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other)),
        }
    }
    let telling = telling.ok_or_else(|| anyhow!("--telling arg required"))?;
    let fact = fact.ok_or_else(|| anyhow!("--fact arg required"))?;
    let branch = branch.ok_or_else(|| anyhow!("--branch arg required"))?;
    let coord = coord.ok_or_else(|| anyhow!("--coord arg required"))?;
    Ok((telling, fact, branch, coord, sidecar, json))
}

/// Round 626 — clear ONE telling's disclosure decision for one fact: the
/// escape hatch the R626 retract/amend guards require (a guard that says
/// "clear the decision first" with no way to clear it is a trap, not an
/// invariant).
pub fn cmd_remove_disclosure(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut telling_id: Option<String> = None;
    let mut fact_id: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--telling" => {
                telling_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--telling missing"))?
                        .clone(),
                )
            }
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let telling_id = telling_id.ok_or_else(|| anyhow!("--telling arg required"))?;
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let reason = reason.ok_or_else(|| anyhow!("--reason arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::remove_disclosure(
            &mut store,
            &sidecar_path,
            &telling_id,
            &fact_id,
            &reason,
        ),
        json,
    )
}

/// Round 430 — create one narrative fact (same shared build path as
/// `import-facts`; cross-fact refs must already exist in the store).
/// Parsed flag set shared by `add-fact` and `amend-fact` (Round 434: the two
/// verbs describe the same fact shape; only the primitive differs).
struct FactVerbArgs {
    entry: mnemosyne_atomic::FactImport,
    sidecar: Option<String>,
    json: bool,
    reason: Option<String>,
}

fn parse_fact_verb_args(args: &[String], accept_reason: bool) -> Result<FactVerbArgs> {
    let mut out = FactVerbArgs {
        entry: mnemosyne_atomic::FactImport {
            entities: vec![],
            fact_id: String::new(),
            frame: String::new(),
            branch: None,
            claim: String::new(),
            canon_from: String::new(),
            canon_to: None,
            evidence: vec![],
            conflicts_with: vec![],
            supersedes_in_frame: None,
            payoff_expectation: None,
            pays_off: vec![],
            typed: None,
            quote: None,
        },
        sidecar: None,
        json: false,
        reason: None,
    };
    let csv = |raw: &str| -> Vec<String> {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    let mut typed_subject: Option<String> = None;
    let mut typed_predicate: Option<String> = None;
    let mut typed_object_entity: Option<String> = None;
    let mut typed_object_token: Option<String> = None;
    let mut typed_object_quantity_n: Option<String> = None;
    let mut typed_object_quantity_unit: Option<String> = None;
    let mut typed_object_fact: Option<String> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                out.entry.fact_id = iter
                    .next()
                    .ok_or_else(|| anyhow!("--fact missing"))?
                    .clone()
            }
            "--frame" => {
                out.entry.frame = iter
                    .next()
                    .ok_or_else(|| anyhow!("--frame missing"))?
                    .clone()
            }
            "--branch" => {
                out.entry.branch = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--branch missing"))?
                        .clone(),
                )
            }
            "--claim" => {
                out.entry.claim = iter
                    .next()
                    .ok_or_else(|| anyhow!("--claim missing"))?
                    .clone()
            }
            "--canon-from" => {
                out.entry.canon_from = iter
                    .next()
                    .ok_or_else(|| anyhow!("--canon-from missing"))?
                    .clone()
            }
            "--canon-to" => {
                out.entry.canon_to = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--canon-to missing"))?
                        .clone(),
                )
            }
            "--evidence" => {
                out.entry.evidence =
                    csv(iter.next().ok_or_else(|| anyhow!("--evidence missing"))?)
            }
            "--conflicts" => {
                out.entry.conflicts_with =
                    csv(iter.next().ok_or_else(|| anyhow!("--conflicts missing"))?)
            }
            "--supersedes" => {
                out.entry.supersedes_in_frame = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--supersedes missing"))?
                        .clone(),
                )
            }
            "--quote" => {
                out.entry.quote = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--quote missing"))?
                        .clone(),
                )
            }
            "--payoff-expectation" => {
                out.entry.payoff_expectation = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--payoff-expectation missing"))?
                        .clone(),
                )
            }
            "--pays-off" => {
                out.entry.pays_off =
                    csv(iter.next().ok_or_else(|| anyhow!("--pays-off missing"))?)
            }
            "--entities" => {
                out.entry.entities =
                    csv(iter.next().ok_or_else(|| anyhow!("--entities missing"))?)
            }
            "--typed-subject" => {
                typed_subject = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--typed-subject missing"))?
                        .clone(),
                )
            }
            "--typed-predicate" => {
                typed_predicate = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--typed-predicate missing"))?
                        .clone(),
                )
            }
            "--typed-object-entity" => {
                typed_object_entity = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--typed-object-entity missing"))?
                        .clone(),
                )
            }
            "--typed-object-token" => {
                typed_object_token = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--typed-object-token missing"))?
                        .clone(),
                )
            }
            "--typed-object-quantity-n" => {
                typed_object_quantity_n = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--typed-object-quantity-n missing"))?
                        .clone(),
                )
            }
            "--typed-object-quantity-unit" => {
                typed_object_quantity_unit = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--typed-object-quantity-unit missing"))?
                        .clone(),
                )
            }
            "--typed-object-fact" => {
                typed_object_fact = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--typed-object-fact missing"))?
                        .clone(),
                )
            }
            "--reason" if accept_reason => {
                out.reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                out.sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => out.json = true,
            other => bail!("unknown flag `{}`", other),
        }
    }
    // Pair the two quantity flags into one candidate (Round 706) — both or
    // neither, since a Quantity object carries n AND unit; the number is parsed
    // fail-loud (an exact integer, never f64).
    let typed_object_quantity: Option<(i64, String)> =
        match (typed_object_quantity_n, typed_object_quantity_unit) {
            (Some(n), Some(unit)) => {
                let n = n.trim().parse::<i64>().map_err(|_| {
                    anyhow!("--typed-object-quantity-n must be an integer (got `{n}`)")
                })?;
                Some((n, unit))
            }
            (None, None) => None,
            _ => bail!(
                "--typed-object-quantity-n and --typed-object-quantity-unit must be given \
                 together (a quantity object is a number + a unit)"
            ),
        };
    // Assemble the optional typed leg (Round 446): all-or-nothing —
    // subject + predicate + exactly ONE object shape. Shape/registry
    // validation lives in the shared builder, not here.
    out.entry.typed = match (
        typed_subject,
        typed_predicate,
        typed_object_entity,
        typed_object_token,
        typed_object_quantity,
        typed_object_fact,
    ) {
        (None, None, None, None, None, None) => None,
        (
            Some(subject),
            Some(predicate),
            object_entity,
            object_token,
            object_quantity,
            object_fact,
        ) => {
            let object = mnemosyne_core::TypedObject::from_exclusive_args(
                object_entity,
                object_token,
                object_quantity,
                object_fact,
            )
            .map_err(|e| anyhow!("{e}"))?;
            Some(mnemosyne_core::TypedClaim {
                // CLI args are `String`; they become ids at the store boundary.
                subject: subject.into(),
                predicate: predicate.into(),
                object,
            })
        }
        _ => bail!(
            "typed leg is all-or-nothing: --typed-subject + --typed-predicate + one of \
             --typed-object-entity | --typed-object-token | \
             (--typed-object-quantity-n + --typed-object-quantity-unit) | --typed-object-fact"
        ),
    };
    Ok(out)
}

pub fn cmd_add_fact(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let parsed = parse_fact_verb_args(args, false)?;
    let sidecar_path = resolve_sidecar(
        workspace_root,
        cli_path(parsed.sidecar.as_deref())?.as_ref(),
    )?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_fact(&mut store, &sidecar_path, &parsed.entry),
        parsed.json,
    )
}

/// Round 434 — authorial in-place revision of an existing fact (the
/// author-correction path; in-world belief change stays `--supersedes`).
pub fn cmd_amend_fact(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let parsed = parse_fact_verb_args(args, true)?;
    let reason = parsed
        .reason
        .ok_or_else(|| anyhow!("--reason arg required"))?;
    let sidecar_path = resolve_sidecar(
        workspace_root,
        cli_path(parsed.sidecar.as_deref())?.as_ref(),
    )?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::amend_fact(&mut store, &sidecar_path, &parsed.entry, &reason),
        parsed.json,
    )
}

/// Round 434 — authorial retract of an unreferenced fact (fail-loud on
/// inbound refs; the retraction's transaction-time audit is git history).
pub fn cmd_retract_fact(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let reason = reason.ok_or_else(|| anyhow!("--reason arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::retract_fact(&mut store, &sidecar_path, &fact_id, &reason),
        json,
    )
}

/// Round 430 — record one conflict assertion edge between two existing facts.
pub fn cmd_add_fact_conflict(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut fact_id: Option<String> = None;
    let mut other: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--fact" => {
                fact_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--fact missing"))?
                        .clone(),
                )
            }
            "--conflicts-with" => {
                other = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--conflicts-with missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other_flag => return Err(anyhow!("unknown flag `{}`", other_flag).into()),
        }
    }
    let fact_id = fact_id.ok_or_else(|| anyhow!("--fact arg required"))?;
    let other = other.ok_or_else(|| anyhow!("--conflicts-with arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::add_fact_conflict(&mut store, &sidecar_path, &fact_id, &other),
        json,
    )
}

/// R393 — ingest a medium-forge `epub-anchor-map/v1` file, setting each
/// matching Section's `epub_locator` (EPUB-SSOT pointer). One save; ids absent
/// from the store are reported as a note, not an error.
pub fn cmd_import_epub_anchors(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    #[derive(serde::Deserialize)]
    struct AnchorEntry {
        id: String,
        locator: mnemosyne_atomic::EpubLocator,
    }
    #[derive(serde::Deserialize)]
    struct AnchorMap {
        anchors: Vec<AnchorEntry>,
    }
    let mut anchors_path: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--anchors" => {
                anchors_path = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--anchors missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let path = anchors_path.ok_or_else(|| anyhow!("--anchors <path> arg required"))?;
    let raw = fs::read_to_string(&path).with_context(|| format!("read anchors {}", path))?;
    let map: AnchorMap = serde_json::from_str(&raw)
        .with_context(|| format!("parse {} (epub-anchor-map/v1)", path))?;
    let pairs: Vec<(mnemosyne_core::SectionId, mnemosyne_atomic::EpubLocator)> = map
        .anchors
        .into_iter()
        .map(|a| (a.id.into(), a.locator))
        .collect();
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let outcome = mnemosyne_atomic::import_epub_anchors(&mut store, &sidecar_path, &pairs);
    if let Ok((_, unmatched)) = &outcome {
        if !unmatched.is_empty() {
            eprintln!(
                "note: {} anchor id(s) matched no section in the store",
                unmatched.len()
            );
        }
    }
    finalize_mutate(outcome.map(|(receipt, _)| receipt), json)
}

/// R756 (P3a) — bulk-set narrative-prose `content_excerpt`s from a consumer's
/// `content-excerpt-map/v1` (`{excerpts: [{section_id, anchor, text}]}`). The
/// consumer resolved each `text` against ITS manuscript; the store pins
/// `sha256(text)` so `validate-content-drift` catches later out-of-band edits.
pub fn cmd_import_content_excerpts(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ExcerptEntry {
        section_id: String,
        anchor: mnemosyne_core::ContentAnchor,
        text: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ExcerptMap {
        excerpts: Vec<ExcerptEntry>,
    }
    let mut map_path: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut grounding_paths: Vec<String> = Vec::new();
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--excerpts" => {
                map_path = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--excerpts missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            // Round 758 — the consumer's raw content-SSOT (repeatable for a
            // multi-file manuscript). When given, the store rejects any excerpt
            // line absent from it (no invented prose), enforced for EVERY consumer.
            "--grounding-source" => grounding_paths.push(
                iter.next()
                    .ok_or_else(|| anyhow!("--grounding-source missing"))?
                    .clone(),
            ),
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let path = map_path.ok_or_else(|| anyhow!("--excerpts <path> arg required"))?;
    let raw = fs::read_to_string(&path).with_context(|| format!("read excerpts {}", path))?;
    let map: ExcerptMap = serde_json::from_str(&raw)
        .with_context(|| format!("parse {} (content-excerpt-map/v1)", path))?;
    let imports: Vec<mnemosyne_atomic::ContentExcerptImport> = map
        .excerpts
        .into_iter()
        .map(|e| mnemosyne_atomic::ContentExcerptImport {
            section_id: e.section_id,
            anchor: e.anchor,
            text: e.text,
        })
        .collect();
    // Build the grounding line-set from the consumer's raw content-SSOT files, if
    // supplied — normalized the same way the store's grounding check normalizes each
    // excerpt line. Absent, the import trusts the supplied text (pre-758 behavior).
    let grounding: Option<std::collections::HashSet<String>> = if grounding_paths.is_empty() {
        None
    } else {
        let mut set = std::collections::HashSet::new();
        for path in &grounding_paths {
            let raw = fs::read_to_string(path)
                .with_context(|| format!("read grounding source {}", path))?;
            for line in raw.split('\n') {
                let n = mnemosyne_atomic::normalize_grounding(line);
                if !n.is_empty() {
                    set.insert(n);
                }
            }
        }
        Some(set)
    };
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let outcome = mnemosyne_atomic::import_content_excerpts(
        &mut store,
        &sidecar_path,
        &imports,
        grounding.as_ref(),
    );
    if let Ok((_, unmatched)) = &outcome {
        if !unmatched.is_empty() {
            eprintln!(
                "note: {} excerpt section_id(s) matched no section in the store",
                unmatched.len()
            );
        }
    }
    finalize_mutate(outcome.map(|(receipt, _)| receipt), json)
}

/// Round 806 — record the author's evidence reviews from an
/// `evidence-reviews/v1` artifact (`{reviews: [{fact, section,
/// reviewed_excerpt_sha256}]}`).
///
/// A file rather than flags on `add-fact`, for four reasons: JSON keys need no
/// separator convention (section ids in this very store already contain `/`, so
/// an inline `section@sha` rebuilds the id-swallowing bug class); it keeps the
/// affirmation to exactly ONE write path; it is one tracked artifact instead of
/// an edit to every fact-creating line; and it runs after the excerpts exist, so
/// the store can actually adjudicate it.
pub fn cmd_import_evidence_reviews(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ReviewEntry {
        fact: String,
        section: String,
        reviewed_excerpt_sha256: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ReviewMap {
        reviews: Vec<ReviewEntry>,
    }
    let mut map_path: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--reviews" => {
                map_path = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reviews missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let path = map_path.ok_or_else(|| anyhow!("--reviews <path> arg required"))?;
    let raw = fs::read_to_string(&path).with_context(|| format!("read reviews {}", path))?;
    let map: ReviewMap = serde_json::from_str(&raw)
        .with_context(|| format!("parse {} (evidence-reviews/v1)", path))?;
    let imports: Vec<mnemosyne_atomic::EvidenceReviewImport> = map
        .reviews
        .into_iter()
        .map(|r| mnemosyne_atomic::EvidenceReviewImport {
            fact_id: r.fact,
            section_id: r.section,
            reviewed_excerpt_sha256: r.reviewed_excerpt_sha256,
        })
        .collect();
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::import_evidence_reviews(&mut store, &sidecar_path, &imports),
        json,
    )
}

/// R757 (B0) — bulk-set narrative `scene_cast` from a consumer's
/// `scene-cast-map/v1` (`{presences: [{section_id, entity, modality, can_answer,
/// anchor, text}]}`). The consumer resolved each manuscript form → store id and
/// each quote `text` against ITS manuscript; the store pins `sha256(text)` so
/// `validate-content-drift` catches later out-of-band edits. Presences are grouped
/// by section (each section's `scene_cast` is replaced).
pub fn cmd_import_scene_cast(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PresenceEntry {
        section_id: String,
        entity: String,
        modality: mnemosyne_core::Modality,
        #[serde(default)]
        can_answer: bool,
        anchor: mnemosyne_core::ContentAnchor,
        text: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SceneCastMap {
        presences: Vec<PresenceEntry>,
    }
    let mut map_path: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--presences" => {
                map_path = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--presences missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let path = map_path.ok_or_else(|| anyhow!("--presences <path> arg required"))?;
    let raw = fs::read_to_string(&path).with_context(|| format!("read presences {}", path))?;
    let map: SceneCastMap = serde_json::from_str(&raw)
        .with_context(|| format!("parse {} (scene-cast-map/v1)", path))?;
    let imports: Vec<mnemosyne_atomic::ScenePresenceImport> = map
        .presences
        .into_iter()
        .map(|p| mnemosyne_atomic::ScenePresenceImport {
            section_id: p.section_id,
            entity: p.entity,
            modality: p.modality,
            can_answer: p.can_answer,
            anchor: p.anchor,
            text: p.text,
        })
        .collect();
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let outcome = mnemosyne_atomic::import_scene_cast(&mut store, &sidecar_path, &imports);
    if let Ok((_, unmatched)) = &outcome {
        if !unmatched.is_empty() {
            eprintln!(
                "note: {} presence section_id(s) matched no section in the store",
                unmatched.len()
            );
        }
    }
    finalize_mutate(outcome.map(|(receipt, _)| receipt), json)
}

/// Round 765 — bulk-set narrative `ladder` from a consumer's `ladder-map/v1`
/// (`{ladders: [{section_id, carrier, rungs: [{anchor, needs, reveals,
/// object}]}]}`). The consumer authored each hold against ITS manuscript and
/// resolved every name to a store id; the store checks that each fact and entity
/// exists before saving. Each section's ladder is REPLACED by its entry.
pub fn cmd_import_ladders(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LadderEntry {
        section_id: String,
        #[serde(default)]
        carrier: Option<String>,
        rungs: Vec<mnemosyne_atomic::LadderRung>,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LadderMap {
        ladders: Vec<LadderEntry>,
    }
    let mut map_path: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--ladders" => {
                map_path = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--ladders missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let path = map_path.ok_or_else(|| anyhow!("--ladders <path> arg required"))?;
    let raw = fs::read_to_string(&path).with_context(|| format!("read ladders {}", path))?;
    let map: LadderMap =
        serde_json::from_str(&raw).with_context(|| format!("parse {} (ladder-map/v1)", path))?;
    let imports: Vec<mnemosyne_atomic::LadderImport> = map
        .ladders
        .into_iter()
        .map(|l| mnemosyne_atomic::LadderImport {
            section_id: l.section_id,
            // CLI/manifest arg enters the store vocabulary here.
            carrier: l.carrier.map(Into::into),
            rungs: l.rungs,
        })
        .collect();
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let outcome = mnemosyne_atomic::import_ladders(&mut store, &sidecar_path, &imports);
    if let Ok((_, unmatched)) = &outcome {
        if !unmatched.is_empty() {
            eprintln!(
                "note: {} ladder section_id(s) matched no section in the store",
                unmatched.len()
            );
        }
    }
    finalize_mutate(outcome.map(|(receipt, _)| receipt), json)
}

/// Round 287 — outline setter CLI surface. set_section_title sets the
/// heading text on an existing Section (Phase C primitive).
pub fn cmd_set_section_title(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut title: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--title" => {
                title = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--title missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let title = title.ok_or_else(|| anyhow!("--title arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        set_section_title(&mut store, &sidecar_path, &section, &title),
        json,
    )
}

/// Round 1344 — seal the ledger into segment files of `--entries` entries each.
pub fn cmd_set_ledger_segmentation(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut entries: Option<u32> = None;
    let mut reason: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--entries" => {
                let text = iter.next().ok_or_else(|| anyhow!("--entries missing"))?;
                entries = Some(
                    text.parse()
                        .map_err(|_| anyhow!("--entries `{}` is not a count", text))?,
                )
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let entries = entries.ok_or_else(|| anyhow!("--entries arg required"))?;
    let reason = reason.ok_or_else(|| anyhow!("--reason arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        set_ledger_segmentation(&mut store, &sidecar_path, entries, &reason),
        json,
    )
}

/// Round 287 — set Section.parent_doc (doc binding).
pub fn cmd_set_section_parent_doc(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut parent_doc: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--parent-doc" => {
                parent_doc = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--parent-doc missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let parent_doc = parent_doc.ok_or_else(|| anyhow!("--parent-doc arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        set_section_parent_doc(&mut store, &sidecar_path, &section, &parent_doc),
        json,
    )
}

/// Round 287 — set Section.parent_section (hierarchy binding). Use `--parent
/// <section_id>` to re-parent; use `--no-parent` to promote to top-level.
/// The two flags are mutually exclusive; exactly one is required.
pub fn cmd_set_section_parent_section(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut parent: Option<String> = None;
    let mut clear_parent = false;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--parent" => {
                parent = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--parent missing"))?
                        .clone(),
                )
            }
            "--no-parent" => clear_parent = true,
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    if parent.is_some() && clear_parent {
        return Err(anyhow!("--parent and --no-parent are mutually exclusive").into());
    }
    if parent.is_none() && !clear_parent {
        return Err(anyhow!("exactly one of --parent <id> or --no-parent required").into());
    }
    let parent_stripped = parent.as_deref().map(strip_section_prefix);
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        set_section_parent_section(
            &mut store,
            &sidecar_path,
            &section,
            parent_stripped.as_deref(),
        ),
        json,
    )
}

pub fn cmd_set_section_rationale(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    cmd_set_section_bullets(workspace_root, args, "rationale", |s, p, id, b| {
        set_section_rationale(s, p, id, b)
    })
}

pub fn cmd_set_section_inputs(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    cmd_set_section_bullets(workspace_root, args, "inputs", |s, p, id, b| {
        set_section_inputs(s, p, id, b)
    })
}

pub fn cmd_set_section_outputs(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    cmd_set_section_bullets(workspace_root, args, "outputs", |s, p, id, b| {
        set_section_outputs(s, p, id, b)
    })
}

// Round 295 — publishable-half setters for ChangelogEntry. Mutate only
// publishable_*; audit_* is the permanent record and stays untouched.
// `--entry` arg names the changelog entry (must already exist); the audit
// half can only be authored by `append_changelog_entry`.

pub fn cmd_set_changelog_publishable_decision_summary(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    cmd_set_changelog_publishable_string(
        workspace_root,
        args,
        "decision_summary",
        mnemosyne_atomic::set_changelog_publishable_decision_summary,
    )
}

pub fn cmd_set_changelog_publishable_changes(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    cmd_set_changelog_publishable_bullets(
        workspace_root,
        args,
        "publishable_changes",
        mnemosyne_atomic::set_changelog_publishable_changes_bullets,
    )
}

pub fn cmd_set_changelog_publishable_verification(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    cmd_set_changelog_publishable_bullets(
        workspace_root,
        args,
        "publishable_verification",
        mnemosyne_atomic::set_changelog_publishable_verification_bullets,
    )
}

pub fn cmd_set_changelog_publishable_impact_refs(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    // The generic bullet-setter speaks prose bullets; impact refs are section
    // ids, so the vocabulary conversion happens at this one adapter.
    cmd_set_changelog_publishable_bullets(
        workspace_root,
        args,
        "publishable_impact_refs",
        |store, path, entry, bullets| {
            let refs: Vec<mnemosyne_core::SectionId> =
                bullets.iter().map(|b| b.as_str().into()).collect();
            mnemosyne_atomic::set_changelog_publishable_impact_refs(store, path, entry, &refs)
        },
    )
}

pub fn cmd_set_changelog_publishable_carry_forward(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    cmd_set_changelog_publishable_bullets(
        workspace_root,
        args,
        "publishable_carry_forward",
        mnemosyne_atomic::set_changelog_publishable_carry_forward_bullets,
    )
}

/// Round 300 — emit a `[[publishable_override_ledger]]` block for an
/// entry whose publishable half currently diverges from the audit half.
/// Read-only: never writes the sidecar. Pairs with the R295 bare setters
/// so callers who did not use `redact-term` can still obtain a draft to
/// paste into `mnemosyne.toml`.
pub fn cmd_emit_publishable_override_ledger_draft(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut entry: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut applied_in: Option<String> = None;
    let mut kind = "redaction".to_string();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(a) = iter.next() {
        match a.as_str() {
            "--entry" => {
                entry = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--entry missing"))?
                        .clone(),
                )
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--applied-in" => {
                applied_in = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--applied-in missing"))?
                        .clone(),
                )
            }
            "--kind" => {
                kind = iter
                    .next()
                    .ok_or_else(|| anyhow!("--kind missing"))?
                    .clone()
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let entry = entry.ok_or_else(|| anyhow!("--entry arg required"))?;
    let reason = reason.ok_or_else(|| anyhow!("--reason arg required"))?;
    let applied_in = applied_in.ok_or_else(|| anyhow!("--applied-in arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let draft = mnemosyne_atomic::emit_publishable_override_ledger_draft(
        &store,
        &entry,
        &reason,
        &applied_in,
        &kind,
    )
    .map_err(|e| anyhow!("{}", e))?;
    if json {
        let payload = serde_json::json!({
        "primitive": "emit_publishable_override_ledger_draft",
        "entry_id": entry,
        "in_sync": draft.is_none(),
        "ledger_draft": draft,
        });
        println!("{}", payload);
    } else {
        println!("=== mnemosyne-cli emit_publishable_override_ledger_draft ===");
        match draft {
            Some(ref s) => {
                println!("entry: {}", entry);
                println!("status: divergent (paste the block below into mnemosyne.toml)\n");
                print!("{}", s);
            }
            None => {
                println!("entry: {}", entry);
                println!("status: in sync — no ledger row required");
            }
        }
    }
    Ok(())
}

fn cmd_set_changelog_publishable_string(
    workspace_root: &Path,
    args: &[String],
    field: &str,
    primitive: impl Fn(
        &mut AtomicStore,
        &Path,
        &str,
        &str,
    ) -> Result<AtomicMutateReceipt, AtomicMutateError>,
) -> Result<(), CliError> {
    let mut entry: Option<String> = None;
    let mut value: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--entry" => {
                entry = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--entry missing"))?
                        .clone(),
                )
            }
            "--value" => {
                value = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--value missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let entry = entry.ok_or_else(|| anyhow!("--entry arg required ({} scope)", field))?;
    let value = value.ok_or_else(|| anyhow!("--value arg required ({} scope)", field))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(primitive(&mut store, &sidecar_path, &entry, &value), json)
}

fn cmd_set_changelog_publishable_bullets(
    workspace_root: &Path,
    args: &[String],
    field: &str,
    primitive: impl Fn(
        &mut AtomicStore,
        &Path,
        &str,
        &[String],
    ) -> Result<AtomicMutateReceipt, AtomicMutateError>,
) -> Result<(), CliError> {
    let mut entry: Option<String> = None;
    let mut bullets_file: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--entry" => {
                entry = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--entry missing"))?
                        .clone(),
                )
            }
            "--bullets-file" => {
                bullets_file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--bullets-file missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let entry = entry.ok_or_else(|| anyhow!("--entry arg required ({} scope)", field))?;
    let bullets_path =
        bullets_file.ok_or_else(|| anyhow!("--bullets-file arg required ({} scope)", field))?;
    let bullets = parse_bullets_file(&bullets_path)?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(primitive(&mut store, &sidecar_path, &entry, &bullets), json)
}

fn cmd_set_section_bullets(
    workspace_root: &Path,
    args: &[String],
    field: &str,
    primitive: impl Fn(
        &mut AtomicStore,
        &Path,
        &str,
        &[String],
    ) -> Result<AtomicMutateReceipt, AtomicMutateError>,
) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut bullets_file: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--bullets-file" => {
                bullets_file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--bullets-file missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let bullets_path =
        bullets_file.ok_or_else(|| anyhow!("--bullets-file arg required ({} scope)", field))?;
    let bullets = parse_bullets_file(&bullets_path)?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        primitive(&mut store, &sidecar_path, &section, &bullets),
        json,
    )
}

pub fn cmd_add_section_caveat(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut bullet: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--bullet" => {
                bullet = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--bullet missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let bullet = bullet.ok_or_else(|| anyhow!("--bullet arg required"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        add_section_caveat(&mut store, &sidecar_path, &section, &bullet),
        json,
    )
}

pub fn cmd_set_section_alternatives(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut alternatives_file: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--alternatives-file" => {
                alternatives_file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--alternatives-file missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let path = alternatives_file.ok_or_else(|| anyhow!("--alternatives-file arg required"))?;
    let alts = parse_alternatives_file(&path)?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        set_section_alternatives(&mut store, &sidecar_path, &section, &alts),
        json,
    )
}

pub fn cmd_set_section_impact_scope(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut refs_csv: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--refs" => {
                refs_csv = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--refs missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let refs_csv =
        refs_csv.ok_or_else(|| anyhow!("--refs arg required — e.g. --refs '15,39,41'"))?;
    let refs: Vec<String> = refs_csv
        .split(',')
        .map(|r| strip_section_prefix(r.trim()))
        .filter(|r| !r.is_empty())
        .collect();
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        set_section_impact_scope(
            &mut store,
            &sidecar_path,
            &section,
            &refs
                .iter()
                .map(|s| mnemosyne_core::SectionId::from(s.as_str()))
                .collect::<Vec<_>>(),
        ),
        json,
    )
}

pub fn cmd_add_section_example(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut language: Option<String> = None;
    let mut code_file: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--language" => {
                language = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--language missing"))?
                        .clone(),
                )
            }
            "--code-file" => {
                code_file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--code-file missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let language = language.unwrap_or_default();
    let code_file = code_file.ok_or_else(|| anyhow!("--code-file arg required"))?;
    let code = fs::read_to_string(&code_file)
        .with_context(|| format!("code-file recovery failed: {}", code_file))?;
    let example = ExampleBlock { language, code };
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        add_section_example(&mut store, &sidecar_path, &section, example),
        json,
    )
}

/// Path B (Spec ↔ Code bidirectional binding) substrate.
///
/// Parse a `--kind` flag value into a [`BindingKind`].
fn parse_binding_kind(raw: &str) -> Result<BindingKind> {
    BindingKind::from_tag(raw.trim()).ok_or_else(|| {
        anyhow!(
            "--kind must be {} (got `{}`)",
            BindingKind::vocabulary(),
            raw
        )
    })
}

/// The ONE argv boundary where an `--object-kind` tag becomes the enum
/// (Round 873). Both `add-predicate` and `set-predicate` route here, so the
/// rejection cannot be phrased two ways, and the expected set is DERIVED rather
/// than typed out — `build_predicate`'s hand-written "expected one of" still
/// offered `scalar` 165 rounds after Round 708 removed it.
fn parse_object_kind(raw: &str) -> Result<mnemosyne_core::PredicateObjectKind> {
    mnemosyne_core::PredicateObjectKind::from_tag(raw.trim()).ok_or_else(|| {
        anyhow!(
            "--object-kind must be {} (got `{}`)",
            mnemosyne_core::PredicateObjectKind::vocabulary(),
            raw
        )
    })
}

fn parse_coverage_expectation(raw: &str) -> Result<CoverageExpectation> {
    CoverageExpectation::from_tag(raw.trim()).ok_or_else(|| {
        anyhow!(
            "--expectation must be {} (got `{}`)",
            CoverageExpectation::vocabulary(),
            raw
        )
    })
}

fn parse_verification_expectation(raw: &str) -> Result<VerificationExpectation> {
    VerificationExpectation::from_tag(raw.trim()).ok_or_else(|| {
        anyhow!(
            "--expectation must be `dedicated` or `by_construction` (got `{}`)",
            raw
        )
    })
}

/// Append a `(file, symbol?, kind)` typed trace-link binding to
/// `Section.bindings`. File path is workspace-relative POSIX shape; symbol
/// is opaque (no language grammar regex); `--kind` is required and explicit
/// (`implements` = «satisfy» / `references` = «trace»). Set semantics:
/// duplicate `(file, symbol)` rejected at write time regardless of kind
/// (use `set-section-binding-kind` to change an existing binding's kind).
pub fn cmd_add_section_binding(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut file: Option<String> = None;
    let mut symbol: Option<String> = None;
    let mut kind: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--file" => {
                file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--file missing"))?
                        .clone(),
                )
            }
            "--symbol" => {
                symbol = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--symbol missing"))?
                        .clone(),
                )
            }
            "--kind" => {
                kind = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--kind missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let file =
        file.ok_or_else(|| anyhow!("--file arg required (workspace-relative POSIX path)"))?;
    let kind = parse_binding_kind(
        &kind.ok_or_else(|| anyhow!("--kind arg required (`implements` or `references`)"))?,
    )?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        add_section_binding(
            &mut store,
            &sidecar_path,
            &section,
            &file,
            symbol.as_deref(),
            kind,
        ),
        json,
    )
}

/// `remove-section-binding` CLI surface.
///
/// `--section §<id> --file <path> [--symbol <name>] --reason <text> [--sidecar <path>] [--json]`
///
/// Removes one `(file, symbol?)` binding from `Section.bindings` (matches on
/// the identity pair regardless of kind). Errors with NotFound when the
/// section or the specific binding is absent. `--reason` mandatory —
/// recorded on the mutate receipt for audit symmetry with `remove-section`
/// (R267) / `remove-inventory-entry` (R274).
pub fn cmd_remove_section_binding(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut file: Option<String> = None;
    let mut symbol: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--file" => {
                file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--file missing"))?
                        .clone(),
                )
            }
            "--symbol" => {
                symbol = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--symbol missing"))?
                        .clone(),
                )
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let file =
        file.ok_or_else(|| anyhow!("--file arg required (workspace-relative POSIX path)"))?;
    let reason = reason.ok_or_else(|| anyhow!("--reason arg required (audit safeguard)"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        remove_section_binding(
            &mut store,
            &sidecar_path,
            &section,
            &file,
            symbol.as_deref(),
            &reason,
        ),
        json,
    )
}

/// `set-section-binding-kind` CLI surface — reclassify an existing binding.
///
/// `--section §<id> --file <path> [--symbol <name>] --kind implements|references --reason <text> [--sidecar <path>] [--json]`
///
/// Second write path to `Binding.kind` (alongside `add-section-binding
/// --kind`); the binding must already exist. `--reason` mandatory
/// (auditable reclassification). This is the Stage-B reclassification verb
/// (`implements → references` for data/DTO fields).
pub fn cmd_set_section_binding_kind(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut file: Option<String> = None;
    let mut symbol: Option<String> = None;
    let mut kind: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--file" => {
                file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--file missing"))?
                        .clone(),
                )
            }
            "--symbol" => {
                symbol = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--symbol missing"))?
                        .clone(),
                )
            }
            "--kind" => {
                kind = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--kind missing"))?
                        .clone(),
                )
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let file =
        file.ok_or_else(|| anyhow!("--file arg required (workspace-relative POSIX path)"))?;
    let kind = parse_binding_kind(
        &kind.ok_or_else(|| anyhow!("--kind arg required (`implements` or `references`)"))?,
    )?;
    let reason = reason.ok_or_else(|| anyhow!("--reason arg required (audit safeguard)"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        set_section_binding_kind(
            &mut store,
            &sidecar_path,
            &section,
            &file,
            symbol.as_deref(),
            kind,
            &reason,
        ),
        json,
    )
}

pub fn cmd_set_section_coverage_expectation(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut expectation: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--expectation" => {
                expectation = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--expectation missing"))?
                        .clone(),
                )
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let expectation = parse_coverage_expectation(&expectation.ok_or_else(|| {
        anyhow!(
            "--expectation arg required ({})",
            CoverageExpectation::vocabulary()
        )
    })?)?;
    let reason = reason.ok_or_else(|| anyhow!("--reason arg required (audit safeguard)"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        set_section_coverage_expectation(&mut store, &sidecar_path, &section, expectation, &reason),
        json,
    )
}

/// R413 — classify a section's verification expectation
/// (`dedicated` | `by_construction`).
///
/// `--section §<id> --expectation dedicated|by_construction --reason <text>
///   [--sidecar <path>] [--json]`
pub fn cmd_set_section_verification_expectation(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut expectation: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--expectation" => {
                expectation = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--expectation missing"))?
                        .clone(),
                )
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let expectation = parse_verification_expectation(&expectation.ok_or_else(|| {
        anyhow!(
            "--expectation arg required ({})",
            VerificationExpectation::vocabulary()
        )
    })?)?;
    let reason = reason.ok_or_else(|| anyhow!("--reason arg required (audit safeguard)"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        set_section_verification_expectation(
            &mut store,
            &sidecar_path,
            &section,
            expectation,
            &reason,
        ),
        json,
    )
}

/// R417 — confirmation-event CLI surface. Builds a `ConfirmationEvent` from
/// flags and appends it; the `event_id` is derived in-core (never supplied).
/// A `--file` present makes it a `VerifiesBinding` claim, else a
/// `SectionCompleteness` claim. Enum flags take the snake_case tag.
pub fn cmd_add_confirmation_event(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut file: Option<String> = None;
    let mut symbol: Option<String> = None;
    let mut confirmer_kind: Option<String> = None;
    let mut confirmer_id: Option<String> = None;
    let mut confirmer_version: Option<String> = None;
    let mut method: Option<String> = None;
    let mut verdict: Option<String> = None;
    let mut authoring_run: Option<String> = None;
    let mut confirming_run: Option<String> = None;
    let mut rationale: Option<String> = None;
    let mut timestamp: Option<String> = None;
    let mut spec_sha256: Option<String> = None;
    let mut code_sha256: Vec<String> = Vec::new();
    let mut test_sha256: Vec<String> = Vec::new();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--file" => {
                file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--file missing"))?
                        .clone(),
                )
            }
            "--symbol" => {
                symbol = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--symbol missing"))?
                        .clone(),
                )
            }
            "--confirmer-kind" => {
                confirmer_kind = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--confirmer-kind missing"))?
                        .clone(),
                )
            }
            "--confirmer-id" => {
                confirmer_id = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--confirmer-id missing"))?
                        .clone(),
                )
            }
            "--confirmer-version" => {
                confirmer_version = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--confirmer-version missing"))?
                        .clone(),
                )
            }
            "--method" => {
                method = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--method missing"))?
                        .clone(),
                )
            }
            "--verdict" => {
                verdict = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--verdict missing"))?
                        .clone(),
                )
            }
            "--authoring-run" => {
                authoring_run = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--authoring-run missing"))?
                        .clone(),
                )
            }
            "--confirming-run" => {
                confirming_run = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--confirming-run missing"))?
                        .clone(),
                )
            }
            "--rationale" => {
                rationale = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--rationale missing"))?
                        .clone(),
                )
            }
            "--timestamp" => {
                timestamp = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--timestamp missing"))?
                        .clone(),
                )
            }
            "--spec-sha256" => {
                spec_sha256 = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--spec-sha256 missing"))?
                        .clone(),
                )
            }
            "--code-sha256" => code_sha256.push(
                iter.next()
                    .ok_or_else(|| anyhow!("--code-sha256 missing"))?
                    .clone(),
            ),
            "--test-sha256" => test_sha256.push(
                iter.next()
                    .ok_or_else(|| anyhow!("--test-sha256 missing"))?
                    .clone(),
            ),
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let claim = match file {
        Some(f) => ConfirmationClaim::VerifiesBinding {
            section_id: section,
            file: f,
            symbol,
        },
        None => {
            if symbol.is_some() {
                return Err(anyhow!("--symbol requires --file (a VerifiesBinding claim)").into());
            }
            ConfirmationClaim::SectionCompleteness {
                section_id: section,
            }
        }
    };
    let confirmer = Confirmer {
        kind: ConfirmerKind::from_tag(
            confirmer_kind
                .as_deref()
                .ok_or_else(|| anyhow!("--confirmer-kind arg required (`tool` or `model`)"))?
                .trim(),
        )
        .ok_or_else(|| anyhow!("--confirmer-kind must be `tool` or `model`"))?,
        id: confirmer_id.ok_or_else(|| anyhow!("--confirmer-id arg required"))?,
        version: confirmer_version.ok_or_else(|| anyhow!("--confirmer-version arg required"))?,
    };
    let method = ConfirmMethod::from_tag(
        method
            .as_deref()
            .ok_or_else(|| anyhow!("--method arg required"))?
            .trim(),
    )
    .ok_or_else(|| {
        anyhow!("--method must be `linkage_check`, `semantic_review`, or `coverage_attestation`")
    })?;
    let verdict = Verdict::from_tag(
        verdict
            .as_deref()
            .ok_or_else(|| anyhow!("--verdict arg required"))?
            .trim(),
    )
    .ok_or_else(|| anyhow!("--verdict must be {}", Verdict::vocabulary()))?;
    let event = ConfirmationEvent {
        claim,
        confirmer,
        method,
        artifact_hashes: ArtifactHashes {
            spec_sha256,
            code_sha256,
            test_sha256,
        },
        authoring_run: authoring_run.ok_or_else(|| anyhow!("--authoring-run arg required"))?,
        confirming_run: confirming_run.ok_or_else(|| anyhow!("--confirming-run arg required"))?,
        verdict,
        rationale: rationale.ok_or_else(|| anyhow!("--rationale arg required"))?,
        timestamp: timestamp.ok_or_else(|| anyhow!("--timestamp arg required"))?,
    };
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        append_confirmation_event(&mut store, &sidecar_path, event),
        json,
    )
}

/// Round 267 — section removal CLI surface.
///
/// `--section §<id> --reason <text> [--sidecar <path>] [--json]`
///
/// Removes a section from the atomic store. Requires `--reason` (audit
/// safeguard). Errors with NotFound when the section_id is absent — no
/// silent no-op, the caller asked for a specific removal.
pub fn cmd_remove_section(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let reason = reason.ok_or_else(|| anyhow!("--reason arg required (audit safeguard)"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        remove_section(&mut store, &sidecar_path, &section, &reason),
        json,
    )
}

/// Round 265 — atomic decision_status setter CLI surface.
///
/// `--section §<id> --status active|superseded|removed|open [--superseding §<M>] [--resolving §<M>] [--sidecar <path>] [--json]`
///
/// Sets `AtomicSection.decision_status` on the atomic store. Stage B
/// freshness substrate — once the atomic store carries non-Active status,
/// downstream tooling (auto-cascade trigger, decay scan) becomes wireable.
pub fn cmd_set_section_decision_status(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut section: Option<String> = None;
    let mut status_str: Option<String> = None;
    let mut superseding: Option<String> = None;
    let mut resolving: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--section" => {
                section = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--status" => {
                status_str = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--status missing"))?
                        .clone(),
                )
            }
            "--superseding" => {
                superseding = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--superseding missing"))?
                        .clone(),
                )
            }
            "--resolving" => {
                resolving = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--resolving missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let section = strip_section_prefix(&section.ok_or_else(|| anyhow!("--section arg required"))?);
    let status_raw = status_str.ok_or_else(|| {
        anyhow!(
            "--status arg required (must be {})",
            DecisionStatus::vocabulary()
        )
    })?;
    // EXACT, like every other closed-set flag on this surface. The tag was
    // lowercased here and at the MCP handler, so `Superseded` was accepted by
    // both and described by neither — and two MCP fixtures had drifted into
    // that spelling, which is how an undocumented leniency becomes load-bearing.
    let new_status = DecisionStatus::from_tag(status_raw.trim()).ok_or_else(|| {
        anyhow!(
            "--status `{}` invalid (must be {})",
            status_raw,
            DecisionStatus::vocabulary()
        )
    })?;
    // T1 rule 4 + the superseding/resolving pointer guards are homed in
    // `atomic::set_section_decision_status` (R678), so the CLI and MCP write
    // paths enforce the identical invariant set — no CLI-only guard for the MCP
    // path to undercut.
    let superseding_strip = superseding.as_deref().map(strip_section_prefix);
    let resolving_strip = resolving.as_deref().map(strip_section_prefix);
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let mutate_result = set_section_decision_status(
        &mut store,
        &sidecar_path,
        &section,
        new_status,
        superseding_strip.as_deref(),
        resolving_strip.as_deref(),
    );

    // Round 266 — auto-cascade trigger (Stage B freshness). When the new
    // status is Superseded or Removed, run a targeted §<id> decay scan
    // against [plugins.set_equality_validator].paths and surface citing locations to stderr.
    // Informational only — never alters the mutate's success/failure.
    // No-op when [plugins.set_equality_validator] is unconfigured (5-min setup promise carry).
    // NAMED ON BOTH SIDES (R1283): a `matches!` here would answer `false` for a
    // fifth status, so a new way for a decision to stop being in force would
    // silently skip the decay scan this block exists to run.
    let leaves_citations_behind = match new_status {
        DecisionStatus::Superseded | DecisionStatus::Removed => true,
        DecisionStatus::Active | DecisionStatus::Open => false,
    };
    if mutate_result.is_ok() && leaves_citations_behind {
        print_section_decay_trigger(workspace_root, &section, new_status);
    }

    finalize_mutate(mutate_result, json)
}

/// External-spec mirror — anchor a vendored normative excerpt onto a
/// Section (RFC-002 FR-1). Frozen-ledger semantic: the primitive
/// rejects overwrite, so spec revision drift is modeled by superseding
/// the existing Section and creating a new one with the updated
/// excerpt.
///
/// `--text-file` carries multi-line spec quotes verbatim (preserved
/// trailing newline trimmed). `--anchor-url` must be an absolute
/// http(s) URL. `--source-revision` is the upstream rev identifier
/// that was current when the excerpt was captured.
/// R403 — refresh `normative_excerpt.text` (+ `text_sha256`) from a medium-forge
/// `epub-anchor-map/v2`. Per-section text is the EPUB-projected cache; the
/// authored `anchor_url` + `source_revision` are preserved from the existing
/// excerpt (a section must already carry one to be refreshable). Ids that match
/// no refreshable excerpt are reported as a note, not an error. Replaces the
/// deleted hand-authoring `set-section-normative-excerpt` verb.
pub fn cmd_import_epub_excerpts(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    #[derive(serde::Deserialize)]
    struct EpubExcerptEntry {
        id: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        text_sha256: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct ExcerptAnchorMap {
        anchors: Vec<EpubExcerptEntry>,
    }
    let mut anchors_path: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--anchors" => {
                anchors_path = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--anchors missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let path = anchors_path.ok_or_else(|| anyhow!("--anchors <path> arg required"))?;
    let raw = fs::read_to_string(&path).with_context(|| format!("read anchors {}", path))?;
    let map: ExcerptAnchorMap = serde_json::from_str(&raw)
        .with_context(|| format!("parse {} (epub-anchor-map/v2)", path))?;
    // Only v2 entries carry text + text_sha256; v1/locator-only entries are skipped.
    let excerpts: Vec<mnemosyne_atomic::ExcerptImport> = map
        .anchors
        .into_iter()
        .filter_map(|a| match (a.text, a.text_sha256) {
            (Some(text), Some(text_sha256)) => Some(mnemosyne_atomic::ExcerptImport {
                section_id: a.id,
                text,
                text_sha256,
            }),
            _ => None,
        })
        .collect();
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let outcome = mnemosyne_atomic::import_epub_excerpts(&mut store, &sidecar_path, &excerpts);
    if let Ok((_, unmatched)) = &outcome {
        if !unmatched.is_empty() {
            eprintln!(
                "note: {} id(s) matched no refreshable excerpt in the store",
                unmatched.len()
            );
        }
    }
    finalize_mutate(outcome.map(|(receipt, _)| receipt), json)
}

/// Round 266 — mutate-time auto-cascade trigger.
///
/// Runs a §<section_id> decay scan over `[plugins.set_equality_validator].paths` and prints a
/// short report to stderr. Silent no-op when `[plugins.set_equality_validator]` is unconfigured.
/// Errors during config load or scan are logged but never propagated — the
/// mutate's success boundary stays clean.
fn print_section_decay_trigger(
    workspace_root: &Path,
    section_id: &str,
    new_status: DecisionStatus,
) {
    let loaded = match discover_config(workspace_root) {
        Ok(Some(cfg)) => cfg,
        Ok(None) => return,
        Err(e) => {
            eprintln!(
                "[cascade] decay-trigger skipped (config load failed: {})",
                e
            );
            return;
        }
    };
    let code_refs_cfg = match loaded
        .config
        .plugins
        .as_ref()
        .and_then(|p| p.set_equality_validator.as_ref())
    {
        Some(c) if !c.paths.is_empty() => c,
        _ => return,
    };
    // Round 867 — one attribution for this trigger, so a decay hit is a citation
    // by the same definition the gate uses.
    let attribution = mnemosyne_validate::code_refs::CitationAttribution::new(
        workspace_root,
        code_refs_cfg,
        mnemosyne_validate::code_refs::NumberingOriginAxis::derive(workspace_root),
    );
    let hits = match scan_section_decay(&attribution, &code_refs_cfg.paths, section_id) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("[cascade] decay-trigger scan io error: {}", e);
            return;
        }
    };
    let status_label = new_status.as_str();
    eprintln!(
        "[cascade] §{} → {} — {} citing location(s) in [plugins.set_equality_validator].paths",
        section_id,
        status_label,
        hits.len()
    );
    for c in &hits {
        eprintln!(" {}:{} §{}", c.file.display(), c.line, section_id);
    }
}

/// Round 276 — Inventory mutate-time auto-cascade trigger (Phase 1A).
///
/// Mirrors [`print_section_decay_trigger`] for the inventory axis. Runs a
/// targeted decay scan for `inventory_id` over `[plugins.set_equality_validator].paths` and
/// prints a short stderr report. Silent no-op when `[plugins.set_equality_validator]` is
/// unconfigured or `inventory_prefixes` is empty (axis disabled).
/// Errors during config load or scan are logged but never propagated —
/// the mutate's success boundary stays clean.
///
/// `transition_label` is rendered into the cascade line so the operator
/// sees what kind of transition prompted the cascade:
/// `"deprecated"`, `"removed"`, or `"added(deprecated)"`.
fn print_inventory_decay_trigger(
    workspace_root: &Path,
    inventory_id: &str,
    transition_label: &str,
) {
    let loaded = match discover_config(workspace_root) {
        Ok(Some(cfg)) => cfg,
        Ok(None) => return,
        Err(e) => {
            eprintln!(
                "[cascade] inventory-decay-trigger skipped (config load failed: {})",
                e
            );
            return;
        }
    };
    let code_refs_cfg = match loaded
        .config
        .plugins
        .as_ref()
        .and_then(|p| p.set_equality_validator.as_ref())
    {
        Some(c)
            if !c.paths.is_empty()
                && !mnemosyne_validate::code_refs::InventoryCitationAxes::of(c).is_empty() =>
        {
            c
        }
        _ => return,
    };
    let hits = match scan_inventory_decay(
        workspace_root,
        &code_refs_cfg.paths,
        inventory_id,
        &mnemosyne_validate::code_refs::InventoryCitationAxes::of(code_refs_cfg),
        code_refs_cfg.comment_only,
    ) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("[cascade] inventory-decay-trigger scan io error: {}", e);
            return;
        }
    };
    eprintln!(
        "[cascade] {} → {} — {} citing location(s) in [plugins.set_equality_validator].paths",
        inventory_id,
        transition_label,
        hits.len()
    );
    for c in &hits {
        eprintln!(" {}:{} {}", c.file.display(), c.line, c.entry_id);
    }
}

/// Complete a mutate primitive call: on success print the receipt; on failure
/// print the formatted error (the `--json` blob or the `FAILED` header +
/// detail) and return [`CliError::AlreadyReported`] so `main` exits non-zero
/// without reprinting. The atomic store is the only artifact, so there is
/// nothing to regenerate.
///
/// This is the ONE place the atomic-mutate path emits an error to stderr; the
/// returned variant — not a marker recovered by `downcast` — is what keeps
/// `main` from printing it a second time.
fn finalize_mutate(
    result: Result<AtomicMutateReceipt, AtomicMutateError>,
    json: bool,
) -> Result<(), CliError> {
    match result {
        Ok(receipt) => {
            print_receipt(&receipt, json);
            Ok(())
        }
        Err(error) => {
            print_error(&error, json);
            Err(CliError::AlreadyReported)
        }
    }
}

pub fn cmd_append_changelog_entry(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut decision_file: Option<String> = None;
    let mut changes_file: Option<String> = None;
    let mut verification_file: Option<String> = None;
    let mut impact_csv: Option<String> = None;
    let mut carry_file: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut record_census = false;
    let mut verification_records: Vec<String> = Vec::new();
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            // Round 1349 — the id is derived from the body, never supplied.
            "--entry-id" => {
                return Err(anyhow!(
                    "--entry-id was retired in Round 1349: the entry is keyed by a content id \
                     derived from its body (printed on append), and its round is stamped by \
                     `sequence-changelog-entries` when it lands"
                )
                .into())
            }
            "--decision-file" => {
                decision_file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--decision-file missing"))?
                        .clone(),
                )
            }
            "--changes-file" => {
                changes_file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--changes-file missing"))?
                        .clone(),
                )
            }
            "--verification-file" => {
                verification_file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--verification-file missing"))?
                        .clone(),
                )
            }
            "--impact" => {
                impact_csv = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--impact missing"))?
                        .clone(),
                )
            }
            "--carry-file" => {
                carry_file = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--carry-file missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            // Round 979 — a BOOLEAN, never a count. The numbers come from the
            // workspace's census report; a flag that took them would be a flag
            // through which a hand-typed population enters the frozen ledger.
            "--record-census" => record_census = true,
            // Round 1316 — a PATH, never a status. The command and the verdict
            // come out of the record the verification wrapper wrote, so this is
            // a flag through which no hand-typed "the suite was green" can
            // enter the frozen ledger.
            //
            // REPEATABLE, because the checklist a round follows verifies with
            // more than one run — the root suite and the separate-workspace
            // gate are two commands and two records — and a flag that took one
            // would make an entry that filed the root run look like an entry
            // that had run everything.
            "--record-verification" => verification_records.push(
                iter.next()
                    .ok_or_else(|| anyhow!("--record-verification missing"))?
                    .clone(),
            ),
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let decision_summary = decision_file.as_deref().map(parse_prose_file).transpose()?;
    let changes = changes_file
        .as_deref()
        .map(parse_bullets_file)
        .transpose()?
        .unwrap_or_default();
    let verification = verification_file
        .as_deref()
        .map(parse_bullets_file)
        .transpose()?
        .unwrap_or_default();
    let carry_forward = carry_file
        .as_deref()
        .map(parse_bullets_file)
        .transpose()?
        .unwrap_or_default();
    let impact_refs: Vec<String> = impact_csv
        .as_deref()
        .map(|csv| {
            csv.split(',')
                .map(|r| strip_section_prefix(r.trim()))
                .filter(|r| !r.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    // Round 979 — resolved through the one shared path, so this wire and the
    // MCP wire cannot record different populations from the same tree.
    let population_census = if record_census {
        mnemosyne_ops::workspace_population_census(workspace_root).map_err(|e| anyhow!("{}", e))?
    } else {
        Vec::new()
    };
    // Round 1316 — resolved through the one shared reader, so this wire and the
    // MCP wire cannot file different runs from the same record.
    let verification_runs = verification_records
        .iter()
        .map(|p| {
            let path = cli_path(Some(p.as_str()))?
                .ok_or_else(|| anyhow!("--record-verification needs a path"))?;
            mnemosyne_ops::read_verification_run(path.as_ref()).map_err(|e| anyhow!("{}", e))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        append_changelog_entry(
            &mut store,
            &sidecar_path,
            ChangelogEntryDraft {
                decision_summary: decision_summary.as_deref(),
                changes_bullets: &changes,
                verification_bullets: &verification,
                impact_refs: &impact_refs
                    .iter()
                    .map(|s| mnemosyne_core::SectionId::from(s.as_str()))
                    .collect::<Vec<_>>(),
                carry_forward_bullets: &carry_forward,
                population_census: &population_census,
                verification_runs: &verification_runs,
            },
        ),
        json,
    )
}

/// Round 1349 — the sequencer's verb: stamp `seq` on pending changelog entries.
/// The contract is [`mnemosyne_atomic::sequence_changelog_entries`]'s; this wire
/// parses the flags and prints one `<entry-id> -> Round <seq>` line per entry
/// (`already` for one that was sequenced before), or the receipt as JSON.
pub fn cmd_sequence_changelog_entries(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut named: Vec<String> = Vec::new();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--entry" => named.push(
                iter.next()
                    .ok_or_else(|| anyhow!("--entry missing"))?
                    .clone(),
            ),
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let prefix =
        mnemosyne_ops::workspace_entry_id_prefix(workspace_root).map_err(|e| anyhow!("{}", e))?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let receipt =
        match mnemosyne_atomic::sequence_changelog_entries(&mut store, &sidecar_path, &named) {
            Ok(receipt) => receipt,
            Err(error) => {
                print_error(&error, json);
                return Err(CliError::AlreadyReported);
            }
        };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&receipt).map_err(|e| anyhow!("{}", e))?
        );
        return Ok(());
    }
    for e in &receipt.stamped {
        println!("{} -> {}{}", e.entry_id, prefix, e.seq);
    }
    for e in &receipt.already {
        println!(
            "{} -> {}{} (already sequenced; unchanged)",
            e.entry_id, prefix, e.seq
        );
    }
    if receipt.stamped.is_empty() {
        println!("sequence-changelog-entries: nothing pending; store not written");
    }
    Ok(())
}

/// Round 1349 — `check-sequence-stamp`: whether the store in the index is the
/// store committed at `--against` plus a stamp and nothing else
/// ([`mnemosyne_atomic::check_sequence_stamp`]). A committer that stamps a tree
/// another step already validated asks this instead of validating again. Its exit
/// code is the verdict: 0 a stamp, 1 not a stamp, 2 cannot tell (an argument, or
/// a side that cannot be read). A caller that skips work on 0 therefore fails
/// closed on everything else.
pub fn cmd_check_sequence_stamp(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut against: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let cannot_tell = |why: String, json: bool| {
        if json {
            println!(
                "{}",
                serde_json::json!({"verdict": "unreadable", "error": why})
            );
        } else {
            eprintln!("check-sequence-stamp: cannot tell: {why}");
        }
        CliError::Exit(2)
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut value = |flag: &str| {
            iter.next()
                .cloned()
                .ok_or_else(|| cannot_tell(format!("{flag} missing"), json))
        };
        match arg.as_str() {
            "--against" => against = Some(value("--against")?),
            "--sidecar" => sidecar = Some(value("--sidecar")?),
            "--json" => json = true,
            other => return Err(cannot_tell(format!("unknown flag `{other}`"), json)),
        }
    }
    let against =
        against.ok_or_else(|| cannot_tell("--against <git rev> is required".into(), json))?;
    let sidecar_path = cli_path(sidecar.as_deref())
        .and_then(|over| resolve_sidecar(workspace_root, over.as_ref()))
        .map_err(|e| cannot_tell(format!("{e:#}"), json))?;
    let prefix = mnemosyne_ops::workspace_entry_id_prefix(workspace_root)
        .map_err(|e| cannot_tell(e.to_string(), json))?;
    use mnemosyne_ops::git_store::{spliced_store, GitSide};
    let before = spliced_store(&sidecar_path, GitSide::Revision(&against))
        .map_err(|e| cannot_tell(e, json))?;
    let after = spliced_store(&sidecar_path, GitSide::Index).map_err(|e| cannot_tell(e, json))?;
    match mnemosyne_atomic::check_sequence_stamp(&before, &after) {
        Ok(stamped) => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({"verdict": "stamp", "against": against, "stamped": stamped})
                );
            } else {
                println!(
                    "check-sequence-stamp: the index is {against} plus a stamp of {} entr{}",
                    stamped.len(),
                    if stamped.len() == 1 { "y" } else { "ies" }
                );
                for e in &stamped {
                    println!("  {} -> {}{}", e.entry_id, prefix, e.seq);
                }
            }
            Ok(())
        }
        Err(difference) => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({"verdict": "not-a-stamp", "against": against, "difference": difference})
                );
            } else {
                println!(
                    "check-sequence-stamp: the index is not {against} plus a stamp: {difference}"
                );
            }
            Err(CliError::Exit(1))
        }
    }
}

// ============================================================================
// Inventory mutate CLI handlers (Round 274, Phase 1A).
// ============================================================================

fn parse_inventory_status(raw: &str) -> Result<InventoryStatus> {
    raw.parse::<InventoryStatus>()
        .map_err(|e| anyhow!("--status {}", e))
}

/// The payload flags a `--disposition` may carry, as the serde field each one
/// fills. The disposition itself is parsed by `InventoryDisposition`'s own
/// deserializer from these fields, so which kinds exist and which fields a kind
/// requires or refuses have ONE definition — the type's — rather than a second
/// one written out here.
const DISPOSITION_PAYLOAD_FLAGS: [(&str, &str); 4] = [
    ("--to-doc", "to_doc"),
    ("--to-id", "to_id"),
    ("--disposition-reason", "reason"),
    ("--realised-by", "realised_by"),
];

/// The disposition payload flags a command was given, by serde field.
#[derive(Debug, Default)]
struct DispositionPayload(std::collections::BTreeMap<&'static str, String>);

impl DispositionPayload {
    fn takes(flag: &str) -> bool {
        DISPOSITION_PAYLOAD_FLAGS.iter().any(|(f, _)| *f == flag)
    }

    fn set(&mut self, flag: &str, value: String) {
        if let Some((_, field)) = DISPOSITION_PAYLOAD_FLAGS.iter().find(|(f, _)| *f == flag) {
            self.0.insert(field, value);
        }
    }
}

/// `--modality <form> [--within-n <n> --within-unit <unit>]` as a modality, or
/// `None` when no `--modality` was given. ONE PARSER for every verb that writes
/// the field, so two verbs cannot accept different spellings of one value.
fn modality_from_flags(
    form: Option<&str>,
    within_n: Option<&str>,
    within_unit: Option<&str>,
) -> Result<Option<mnemosyne_core::RequirementModality>> {
    let Some(form) = form else {
        if within_n.is_some() || within_unit.is_some() {
            return Err(anyhow!(
                "--within-n / --within-unit bound a modality; give --modality as well"
            ));
        }
        return Ok(None);
    };
    let form = mnemosyne_core::VerbalForm::from_tag(form).ok_or_else(|| {
        anyhow!(
            "--modality `{form}` invalid (expected {})",
            mnemosyne_core::VerbalForm::vocabulary()
        )
    })?;
    let within = match (within_n, within_unit) {
        (None, None) => None,
        (Some(n), Some(unit)) => Some(mnemosyne_core::ModalityBound {
            n: n.parse::<i64>()
                .map_err(|_| anyhow!("--within-n expects an integer (got `{n}`)"))?,
            unit: unit.into(),
        }),
        _ => return Err(anyhow!("--within-n and --within-unit are given together")),
    };
    Ok(Some(mnemosyne_core::RequirementModality { form, within }))
}

/// `--disposition <kind>` with its payload flags as a disposition, or `None`
/// when no `--disposition` was given. A payload flag without a `--disposition`
/// is refused, and so is one the kind does not take — by the type's own
/// `deny_unknown_fields`, not by a list kept here.
fn disposition_from_flags(
    kind: Option<&str>,
    payload: &DispositionPayload,
) -> Result<Option<mnemosyne_core::InventoryDisposition>> {
    let Some(kind) = kind else {
        if let Some((flag, _)) = DISPOSITION_PAYLOAD_FLAGS
            .iter()
            .find(|(_, field)| payload.0.contains_key(field))
        {
            return Err(anyhow!(
                "{flag} is a disposition payload; give --disposition as well"
            ));
        }
        return Ok(None);
    };
    let mut object = serde_json::Map::new();
    object.insert("kind".to_string(), kind.into());
    for (field, value) in &payload.0 {
        object.insert((*field).to_string(), value.as_str().into());
    }
    serde_json::from_value(serde_json::Value::Object(object))
        .map(Some)
        .map_err(|e| {
            anyhow!(
                "--disposition {kind}: {e} (payload flags: --to-doc, --to-id, \
                 --disposition-reason, --realised-by)"
            )
        })
}

/// `add-inventory-entry --id <ID> --status active|deprecated|reserved \
///   [--section §<N>] [--source <text>] [--reason <text>] \
///   [--sidecar <path>] [--json]`
pub fn cmd_add_inventory_entry(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut inventory_id: Option<String> = None;
    let mut status_str: Option<String> = None;
    let mut section_ref: Option<String> = None;
    let mut source: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut modality_form: Option<String> = None;
    let mut within_n: Option<String> = None;
    let mut within_unit: Option<String> = None;
    let mut disposition_kind: Option<String> = None;
    let mut payload = DispositionPayload::default();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--id" => {
                inventory_id = Some(iter.next().ok_or_else(|| anyhow!("--id missing"))?.clone())
            }
            "--status" => {
                status_str = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--status missing"))?
                        .clone(),
                )
            }
            "--section" => {
                section_ref = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--modality" => {
                modality_form = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--modality missing"))?
                        .clone(),
                )
            }
            "--within-n" => {
                within_n = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--within-n missing"))?
                        .clone(),
                )
            }
            "--within-unit" => {
                within_unit = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--within-unit missing"))?
                        .clone(),
                )
            }
            "--disposition" => {
                disposition_kind = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--disposition missing"))?
                        .clone(),
                )
            }
            flag if DispositionPayload::takes(flag) => {
                let value = iter
                    .next()
                    .ok_or_else(|| anyhow!("{flag} missing"))?
                    .clone();
                payload.set(flag, value);
            }
            "--source" => {
                source = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--source missing"))?
                        .clone(),
                )
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let inventory_id = inventory_id.ok_or_else(|| anyhow!("--id arg required"))?;
    let status = parse_inventory_status(
        status_str
            .as_deref()
            .ok_or_else(|| anyhow!("--status arg required (active|deprecated|reserved)"))?,
    )?;
    let section_ref_clean = section_ref.as_deref().map(strip_section_prefix);
    let modality = modality_from_flags(
        modality_form.as_deref(),
        within_n.as_deref(),
        within_unit.as_deref(),
    )?;
    let disposition = disposition_from_flags(disposition_kind.as_deref(), &payload)?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let mutate_result = add_inventory_entry(
        &mut store,
        &sidecar_path,
        &inventory_id,
        mnemosyne_atomic::NewInventoryEntry {
            status,
            section_ref: section_ref_clean.as_deref(),
            source: source.as_deref(),
            reason: reason.as_deref(),
            modality,
            disposition,
        },
    );

    // Round 276 — cascade trigger when registering an already-Deprecated
    // entry (typical when syncing from an external SSOT where the source
    // row is already retired). Reserved / Active registrations do not
    // trigger — there is nothing yet that could be a stale cite-site.
    if mutate_result.is_ok() && status == InventoryStatus::Deprecated {
        print_inventory_decay_trigger(workspace_root, &inventory_id, "added(deprecated)");
    }

    finalize_mutate(mutate_result, json)
}

/// `set-inventory-status --id <ID> --status active|deprecated|reserved \
///   [--reason <text>] [--sidecar <path>] [--json]`
///
/// `--reason` semantics: omitted = preserve existing; supplied = overwrite
/// (empty string clears).
pub fn cmd_set_inventory_status(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut inventory_id: Option<String> = None;
    let mut status_str: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--id" => {
                inventory_id = Some(iter.next().ok_or_else(|| anyhow!("--id missing"))?.clone())
            }
            "--status" => {
                status_str = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--status missing"))?
                        .clone(),
                )
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let inventory_id = inventory_id.ok_or_else(|| anyhow!("--id arg required"))?;
    let status = parse_inventory_status(
        status_str
            .as_deref()
            .ok_or_else(|| anyhow!("--status arg required (active|deprecated|reserved)"))?,
    )?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let mutate_result = set_inventory_status(
        &mut store,
        &sidecar_path,
        &inventory_id,
        status,
        reason.as_deref(),
    );

    // Round 276 — cascade trigger on Active/Reserved → Deprecated
    // transition. Deprecated → Active (reactivation) and other
    // non-Deprecated targets do not trigger; the cascade surfaces
    // *stale-cite risk*, not lifecycle audits in general.
    if mutate_result.is_ok() && status == InventoryStatus::Deprecated {
        print_inventory_decay_trigger(workspace_root, &inventory_id, "deprecated");
    }

    finalize_mutate(mutate_result, json)
}

/// `set-inventory-section-ref --id <ID> (--section §<N> | --clear) \
///   [--sidecar <path>] [--json]`
///
/// Exactly one of `--section` or `--clear` is required.
pub fn cmd_set_inventory_section_ref(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut inventory_id: Option<String> = None;
    let mut section_ref: Option<String> = None;
    let mut clear = false;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--id" => {
                inventory_id = Some(iter.next().ok_or_else(|| anyhow!("--id missing"))?.clone())
            }
            "--section" => {
                section_ref = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--section missing"))?
                        .clone(),
                )
            }
            "--clear" => clear = true,
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let inventory_id = inventory_id.ok_or_else(|| anyhow!("--id arg required"))?;
    if section_ref.is_some() == clear {
        return Err(anyhow!("exactly one of --section or --clear must be supplied").into());
    }
    let cleaned: Option<String> = section_ref.as_deref().map(strip_section_prefix);
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        set_inventory_section_ref(&mut store, &sidecar_path, &inventory_id, cleaned.as_deref()),
        json,
    )
}

/// `set-inventory-modality --id <ID> (--modality <form> [--within-n <n>
///   --within-unit <unit>] | --clear) [--sidecar <path>] [--json]`
///
/// Exactly one of `--modality` or `--clear`; the flags are read by the parser
/// `add-inventory-entry` uses.
pub fn cmd_set_inventory_modality(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut inventory_id: Option<String> = None;
    let mut modality_form: Option<String> = None;
    let mut within_n: Option<String> = None;
    let mut within_unit: Option<String> = None;
    let mut clear = false;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--id" => {
                inventory_id = Some(iter.next().ok_or_else(|| anyhow!("--id missing"))?.clone())
            }
            "--modality" => {
                modality_form = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--modality missing"))?
                        .clone(),
                )
            }
            "--within-n" => {
                within_n = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--within-n missing"))?
                        .clone(),
                )
            }
            "--within-unit" => {
                within_unit = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--within-unit missing"))?
                        .clone(),
                )
            }
            "--clear" => clear = true,
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let inventory_id = inventory_id.ok_or_else(|| anyhow!("--id arg required"))?;
    let modality = modality_from_flags(
        modality_form.as_deref(),
        within_n.as_deref(),
        within_unit.as_deref(),
    )?;
    if modality.is_some() == clear {
        return Err(anyhow!("exactly one of --modality or --clear must be supplied").into());
    }
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::set_inventory_modality(
            &mut store,
            &sidecar_path,
            &inventory_id,
            modality,
        ),
        json,
    )
}

/// `set-inventory-disposition --id <ID> (--disposition <kind> [payload flags]
///   | --clear) [--sidecar <path>] [--json]`
///
/// Exactly one of `--disposition` or `--clear`; the flags are read by the
/// parser `add-inventory-entry` uses.
pub fn cmd_set_inventory_disposition(
    workspace_root: &Path,
    args: &[String],
) -> Result<(), CliError> {
    let mut inventory_id: Option<String> = None;
    let mut disposition_kind: Option<String> = None;
    let mut payload = DispositionPayload::default();
    let mut clear = false;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--id" => {
                inventory_id = Some(iter.next().ok_or_else(|| anyhow!("--id missing"))?.clone())
            }
            "--disposition" => {
                disposition_kind = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--disposition missing"))?
                        .clone(),
                )
            }
            flag if DispositionPayload::takes(flag) => {
                let value = iter
                    .next()
                    .ok_or_else(|| anyhow!("{flag} missing"))?
                    .clone();
                payload.set(flag, value);
            }
            "--clear" => clear = true,
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let inventory_id = inventory_id.ok_or_else(|| anyhow!("--id arg required"))?;
    let disposition = disposition_from_flags(disposition_kind.as_deref(), &payload)?;
    if disposition.is_some() == clear {
        return Err(anyhow!("exactly one of --disposition or --clear must be supplied").into());
    }
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    finalize_mutate(
        mnemosyne_atomic::set_inventory_disposition(
            &mut store,
            &sidecar_path,
            &inventory_id,
            disposition,
        ),
        json,
    )
}

/// `remove-inventory-entry --id <ID> --reason <text> [--sidecar <path>] [--json]`
pub fn cmd_remove_inventory_entry(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut inventory_id: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--id" => {
                inventory_id = Some(iter.next().ok_or_else(|| anyhow!("--id missing"))?.clone())
            }
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let inventory_id = inventory_id.ok_or_else(|| anyhow!("--id arg required"))?;
    let reason = reason.ok_or_else(|| anyhow!("--reason arg required (audit safeguard)"))?;
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let mutate_result = remove_inventory_entry(&mut store, &sidecar_path, &inventory_id, &reason);

    // Round 276 — cascade trigger on every successful remove. The entry
    // ceasing to exist promotes any extant cite to InventoryMissing
    // on the next validate-code-refs run; the cascade surfaces those
    // cites mutate-time so the author can act before pre-commit gates.
    if mutate_result.is_ok() {
        print_inventory_decay_trigger(workspace_root, &inventory_id, "removed");
    }

    finalize_mutate(mutate_result, json)
}

/// Round 297 — `redact-term` CLI subcommand (RFC P1).
///
/// Wraps `mnemosyne_atomic::redact_term`. By default `--dry-run`
/// is **off** — explicit safety contract: a redaction without `--dry-run`
/// mutates publishable_* in place. The output prints both the per-hit
/// summary and the ready-to-paste `[[publishable_override_ledger]]` draft
/// blocks so authors do not hand-author SHA256 anchors.
pub fn cmd_redact_term(workspace_root: &Path, args: &[String]) -> Result<(), CliError> {
    let mut pattern: Option<String> = None;
    let mut replacement: Option<String> = None;
    let mut mode = mnemosyne_atomic::RedactMode::Literal;
    let mut case_insensitive = false;
    let mut scope = mnemosyne_atomic::RedactScope::All;
    let mut dry_run = false;
    let mut reason: Option<String> = None;
    let mut applied_in: Option<String> = None;
    let mut kind = "redaction".to_string();
    let mut sidecar: Option<String> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(a) = iter.next() {
        match a.as_str() {
            "--pattern" => {
                pattern = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--pattern missing"))?
                        .clone(),
                )
            }
            "--replacement" => {
                replacement = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--replacement missing"))?
                        .clone(),
                )
            }
            "--regex" => mode = mnemosyne_atomic::RedactMode::Regex,
            "-i" | "--case-insensitive" => case_insensitive = true,
            "--scope" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| anyhow!("--scope missing value"))?
                    .clone();
                scope = match raw.as_str() {
                    "all" => mnemosyne_atomic::RedactScope::All,
                    "decision_summary" | "publishable_decision_summary" => {
                        mnemosyne_atomic::RedactScope::DecisionSummary
                    }
                    "changes_bullets" | "publishable_changes_bullets" => {
                        mnemosyne_atomic::RedactScope::ChangesBullets
                    }
                    "verification_bullets" | "publishable_verification_bullets" => {
                        mnemosyne_atomic::RedactScope::VerificationBullets
                    }
                    "impact_refs" | "publishable_impact_refs" => {
                        mnemosyne_atomic::RedactScope::ImpactRefs
                    }
                    "carry_forward_bullets" | "publishable_carry_forward_bullets" => {
                        mnemosyne_atomic::RedactScope::CarryForwardBullets
                    }
                    other => {
                        return Err(anyhow!(
                            "unknown --scope `{}` — expected: all | decision_summary \
                             | changes_bullets | verification_bullets | impact_refs \
                             | carry_forward_bullets",
                            other
                        )
                        .into())
                    }
                };
            }
            "--dry-run" => dry_run = true,
            "--reason" => {
                reason = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--reason missing"))?
                        .clone(),
                )
            }
            "--applied-in" => {
                applied_in = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--applied-in missing"))?
                        .clone(),
                )
            }
            "--kind" => {
                kind = iter
                    .next()
                    .ok_or_else(|| anyhow!("--kind missing"))?
                    .clone()
            }
            "--sidecar" => {
                sidecar = Some(
                    iter.next()
                        .ok_or_else(|| anyhow!("--sidecar missing"))?
                        .clone(),
                )
            }
            "--json" => json = true,
            other => return Err(anyhow!("unknown flag `{}`", other).into()),
        }
    }
    let req = mnemosyne_atomic::RedactRequest {
        pattern: pattern.ok_or_else(|| anyhow!("--pattern arg required"))?,
        replacement: replacement.ok_or_else(|| anyhow!("--replacement arg required"))?,
        mode,
        case_insensitive,
        scope,
        dry_run,
        reason: reason.ok_or_else(|| anyhow!("--reason arg required"))?,
        applied_in: applied_in.ok_or_else(|| anyhow!("--applied-in arg required"))?,
        kind,
    };
    let sidecar_path = resolve_sidecar(workspace_root, cli_path(sidecar.as_deref())?.as_ref())?;
    let mut store = AtomicStore::load(&sidecar_path).map_err(|e| anyhow!("{}", e))?;
    let report = mnemosyne_atomic::redact_term(&mut store, &sidecar_path, &req)
        .map_err(|e| anyhow!("{}", e))?;
    if json {
        let payload = serde_json::json!({
        "primitive": "redact_term",
        "dry_run": report.dry_run,
        "hits": report
        .hits
        .iter()
        .map(|h| {
         serde_json::json!({
         "entry_id": h.entry_id,
         "field": h.field,
         "index": h.index,
         "original": h.original,
         "redacted": h.redacted,
         })
        })
        .collect::<Vec<_>>(),
        "ledger_drafts": report.ledger_drafts,
        });
        println!("{}", payload);
    } else {
        println!(
            "=== mnemosyne-cli redact_term ({}) ===",
            if report.dry_run { "dry-run" } else { "applied" }
        );
        println!(
            "hits: {} across {} entry(ies)",
            report.hits.len(),
            report.touched_entries().len()
        );
        for h in &report.hits {
            let loc = match h.index {
                Some(i) => format!("{}[{}]", h.field, i),
                None => h.field.to_string(),
            };
            println!(
                "  {} {}: `{}` -> `{}`",
                h.entry_id, loc, h.original, h.redacted
            );
        }
        if !report.ledger_drafts.is_empty() {
            println!();
            println!("--- [[publishable_override_ledger]] drafts (paste into mnemosyne.toml) ---");
            for draft in &report.ledger_drafts {
                println!("{}", draft);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write_toml(root: &Path, body: &str) {
        std::fs::write(root.join("mnemosyne.toml"), body).unwrap();
    }

    // Round 279 Bug #2 — atomic.sidecar_path resolution chain.

    #[test]
    fn resolve_sidecar_cli_flag_overrides_config() {
        let tmp = TempDir::new().unwrap();
        write_toml(
            tmp.path(),
            r#"
[workspace]

[atomic]
sidecar_path = "from-config.json"
"#,
        );
        // R538's rule is unchanged and now belongs to the CLI (Round 1000):
        // `cli_path` is where the working directory is read, and
        // `resolve_sidecar` is handed something already absolute.
        let override_path = cli_path(Some("from-cli.json")).unwrap();
        let resolved = resolve_sidecar(tmp.path(), override_path.as_ref()).unwrap();
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(resolved, cwd.join("from-cli.json"));
        assert_ne!(resolved, tmp.path().join("from-config.json"));
    }

    #[test]
    fn resolve_sidecar_config_used_when_cli_omitted() {
        let tmp = TempDir::new().unwrap();
        write_toml(
            tmp.path(),
            r#"
[workspace]

[atomic]
sidecar_path = "altdir/custom.atomic.json"
"#,
        );
        let resolved = resolve_sidecar(tmp.path(), None).unwrap();
        assert_eq!(resolved, tmp.path().join("altdir/custom.atomic.json"));
    }

    #[test]
    fn resolve_sidecar_built_in_default_without_config() {
        let tmp = TempDir::new().unwrap();
        let resolved = resolve_sidecar(tmp.path(), None).unwrap();
        assert_eq!(
            resolved,
            tmp.path().join("docs/.atomic/workspace.atomic.json")
        );
    }

    #[test]
    fn resolve_sidecar_absolute_path_passthrough() {
        let tmp = TempDir::new().unwrap();
        let abs = tmp.path().join("absolute/here.json");
        let over = cli_path(Some(abs.to_str().unwrap())).unwrap();
        let resolved = resolve_sidecar(tmp.path(), over.as_ref()).unwrap();
        assert_eq!(resolved, abs);
    }

    // Round 362 — a malformed `mnemosyne.toml` fails loud instead of
    // silently falling back to the built-in default path (the prior
    // `if let Ok(Some(..)) = discover_config(..)` swallowed the parse Err).
    #[test]
    fn resolve_sidecar_malformed_config_fails_loud() {
        let tmp = TempDir::new().unwrap();
        write_toml(tmp.path(), "[atomic\nsidecar_path = \"x.json\"\n");
        assert!(resolve_sidecar(tmp.path(), None).is_err());
    }

    #[test]
    fn resolve_sidecar_explicit_override_ignores_malformed_config() {
        // The explicit override short-circuits before config discovery, so a
        // malformed config must not block an explicitly-pathed resolve. R538:
        // it resolves CWD-relative.
        let tmp = TempDir::new().unwrap();
        write_toml(tmp.path(), "[atomic\nsidecar_path = \"x.json\"\n");
        let resolved = resolve_sidecar(
            tmp.path(),
            cli_path(Some("from-cli.json")).unwrap().as_ref(),
        )
        .unwrap();
        assert_eq!(
            resolved,
            std::env::current_dir().unwrap().join("from-cli.json")
        );
    }
}
