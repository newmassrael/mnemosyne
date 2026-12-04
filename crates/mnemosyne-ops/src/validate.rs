//! `validate-workspace` library op. Encapsulates the multi-step T1/T2/
//! round-trip/atomic-ledger pipeline as a single function that returns a
//! structured report. The CLI bin pretty-prints, the MCP server
//! serializes to JSON.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use mnemosyne_atomic::AtomicStore;
use mnemosyne_config::{LoadedConfig, OrphanKind};
use mnemosyne_style::{
    check_style_atomic, default_ruleset_with_config, StyleSeverity, StyleViolation,
};
use mnemosyne_validate::{validator::scan_store_prose_cross_ref_orphans, ValidationError};
use serde::Serialize;

use crate::cascade::validate_atomic_store;
use crate::{query::load_workspace, OpError, PopulationCensusReport};

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ValidateWorkspaceReport {
    pub orphan_actual: Vec<OrphanRef>,
    pub orphan_ledger: Vec<OrphanRef>,
    pub orphan_new: Vec<OrphanRef>,
    pub orphan_resolved: Vec<OrphanRef>,
    pub atomic_entries: usize,
    pub atomic_sections: usize,
    pub atomic_orphan_entry_refs: usize,
    pub atomic_orphan_section_refs: usize,
    pub atomic_new_entries: Vec<(String, String)>,
    pub atomic_resolved_entries: Vec<(String, String)>,
    pub atomic_new_sections: Vec<(String, String)>,
    pub atomic_resolved_sections: Vec<(String, String)>,
    pub style_t3_reject: usize,
    pub style_t3_warn: usize,
    pub style_t4_info: usize,
    pub style_t3_reject_messages: Vec<String>,
    pub supersede_violations: Vec<String>,
    pub publishable_divergence: usize,
    pub publishable_ledger_rows: usize,
    pub publishable_unmatched: Vec<String>,
    pub store_registry_violations: usize,
    pub scan_considered: usize,
    pub scan_scanned: usize,
    pub scan_unscanned: Vec<String>,
    pub scan_stale_exclusions: Vec<String>,
    /// Round 860 — files a configured path covers that a declared exclusion also
    /// names. ADVISORY: the config contradicts itself and the exclusion is the
    /// half that cannot win, but no existing consumer's gate weakens because of
    /// it, so naming it beats failing a workspace that has been correct for
    /// rounds.
    pub scan_excluded_but_scanned: Vec<String>,
    /// Round 854 — the files the Round 840 axis actually read, any language: the
    /// ones the gate covers and the ones an exclusion removed. Reported every
    /// run, because "0 swallowed" out of 0 excluded files read is the same clean
    /// a genuinely clean tree prints (the Round 783 non-vacuity rule), and the
    /// axis was silently Rust-only for a whole consumer's C++ tree.
    pub scan_gate_files: usize,
    pub scan_excluded_files: usize,
    /// Round 866 — what the tree's own VCS calls build output INSIDE the
    /// excluded set. The swallowed answer above is read out of that set, so a
    /// set that differs between a developer and CI makes the answer differ too.
    /// Round 864 asked this of the read set and left the excluded one open; a
    /// consumer ledger measures 9591 of 13685 here. Advisory, and reported in
    /// all three states for the Round 856 reason.
    pub scan_excluded_vcs: mnemosyne_validate::code_refs::VcsIgnoreAxis,
    /// Round 984 — how much of what the gate READ a clone would not have. The
    /// counts above are printed off the disk; this is what makes them
    /// decomposable, and it is advisory because reading an untracked source is
    /// the gate biting at the writing moment, not a defect.
    pub scan_read_record: mnemosyne_validate::code_refs::VcsRecordAxis,
    /// Round 840 — citations an exclusion removed from the gate entirely.
    pub scan_swallowed_citations: Vec<String>,
    /// Round 867 — which subtrees the tree's own VCS says belong to ANOTHER
    /// repository, and how many citations of this store that removed from both
    /// sides of the swallowed answer. `None` = no citation-gate config, so there
    /// is nothing to attribute. Advisory, and LOUD BY OBLIGATION: every sibling
    /// axis tightens and this one loosens, so a wrong verdict here un-gates real
    /// citations, and the count is what keeps that from being silent.
    pub scan_numbering_origin: Option<mnemosyne_validate::code_refs::NumberingOriginReport>,
    /// Round 979 — census rows recorded by entries this commit is ADDING that
    /// do not match the workspace's report. Empty on any tree where the answer
    /// cannot be known (see [`census_contemporaneity`]).
    pub census_stale: Vec<String>,
    /// Round 980 — what the contemporaneity check was able to look at. Reported
    /// on every run, because an empty `census_stale` is the same clean a
    /// workspace gets when the check never ran.
    pub census_reach: CensusReach,
    /// Round 983 — whether this workspace's entry ids are required to carry the
    /// number that dates every count in an entry's prose.
    pub entry_id_dating: EntryIdDating,
    /// Round 1316 — entries this commit is ADDING whose verification bullets
    /// claim a run that the entry does not file. Empty on any tree where the
    /// answer cannot be known (see [`verification_records`]).
    pub verification_unrecorded: Vec<String>,
    /// Round 1316 — what that check was able to look at. Reported on every run,
    /// because an empty `verification_unrecorded` is the same clean a workspace
    /// gets when the check never ran.
    pub verification_record_reach: VerificationRecordReach,
    /// Round 1341 — what the inventory axes hold, and what nothing here checks.
    pub inventory_axis_reach: InventoryAxisReach,
    pub failed: bool,
    pub failure_reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct OrphanRef {
    pub doc: String,
    pub from_section: String,
    pub to_target: String,
}

/// Run the full validate-workspace pipeline as a pure function. Does not
/// print; returns the structured report. `failed = true` when at least
/// one bail condition is hit (round-trip break, new orphan, resolved
/// ledger entry, T3 reject).
pub fn validate_workspace(workspace_root: &Path) -> Result<ValidateWorkspaceReport, OpError> {
    let (loaded, atomic_store) = load_workspace(workspace_root).map_err(OpError::from)?;
    validate_loaded_workspace(workspace_root, &loaded, &atomic_store)
}

/// [`validate_workspace`] over the config and store its caller already loaded
/// (with [`load_workspace`]), so a caller that reads the store for more than the
/// report — the CLI prints three more surfaces off it — reads the file once and
/// every surface is about the same bytes.
pub fn validate_loaded_workspace(
    workspace_root: &Path,
    loaded: &LoadedConfig,
    atomic_store: &AtomicStore,
) -> Result<ValidateWorkspaceReport, OpError> {
    // Store-direct cross-ref orphan scan: free-prose §N references resolved
    // against the store (the SSOT). Orphan-ledger keys carry a stable
    // "atomic-store" doc label.
    let orphan_doc_label = "atomic-store".to_string();
    let mut actual_orphan_keys: BTreeSet<(String, String, String)> = BTreeSet::new();
    for (from_section, to_target) in scan_store_prose_cross_ref_orphans(atomic_store) {
        actual_orphan_keys.insert((orphan_doc_label.clone(), from_section, to_target));
    }

    let mut known_orphan_keys: BTreeSet<(String, String, String)> = BTreeSet::new();
    for entry in &loaded.config.orphan_ledger {
        if entry.kind != OrphanKind::MarkdownRef {
            continue;
        }
        known_orphan_keys.insert((entry.doc.clone(), entry.from.clone(), entry.to.clone()));
    }
    let orphan_new: Vec<OrphanRef> = actual_orphan_keys
        .difference(&known_orphan_keys)
        .map(|(d, f, t)| OrphanRef {
            doc: d.clone(),
            from_section: f.clone(),
            to_target: t.clone(),
        })
        .collect();
    let orphan_resolved: Vec<OrphanRef> = known_orphan_keys
        .difference(&actual_orphan_keys)
        .map(|(d, f, t)| OrphanRef {
            doc: d.clone(),
            from_section: f.clone(),
            to_target: t.clone(),
        })
        .collect();
    let orphan_actual: Vec<OrphanRef> = actual_orphan_keys
        .iter()
        .map(|(d, f, t)| OrphanRef {
            doc: d.clone(),
            from_section: f.clone(),
            to_target: t.clone(),
        })
        .collect();
    let orphan_ledger_view: Vec<OrphanRef> = known_orphan_keys
        .iter()
        .map(|(d, f, t)| OrphanRef {
            doc: d.clone(),
            from_section: f.clone(),
            to_target: t.clone(),
        })
        .collect();

    // Style violations.
    let ruleset = default_ruleset_with_config(
        loaded.config.style.as_ref(),
        loaded.config.terminology.as_ref(),
    );
    // Store-direct style: iterate the atomic store (the SSOT). Violations
    // carry a stable "atomic-store" doc label.
    let style_violations: Vec<StyleViolation> =
        check_style_atomic("atomic-store", atomic_store, &ruleset);
    let terminology_violations: Vec<&StyleViolation> = style_violations
        .iter()
        .filter(|v| v.rule_id == "terminology_consistency")
        .collect();
    let t3_total = style_violations
        .iter()
        .filter(|v| v.severity == StyleSeverity::Warn)
        .count();
    let t4_count = style_violations
        .iter()
        .filter(|v| v.severity == StyleSeverity::Info)
        .count();
    let t3_reject_count = terminology_violations.len();
    let t3_warn_count = t3_total - t3_reject_count;
    let t3_reject_messages: Vec<String> = terminology_violations
        .iter()
        .map(|v| format!("{}: §{} — {}", v.doc_path, v.section_id, v.message))
        .collect();

    // Atomic store ledger.
    let id_set = atomic_store.atomic_section_id_set();
    let atomic = validate_atomic_store(atomic_store, &id_set);
    let atomic_entry_actual: BTreeSet<(String, String)> =
        atomic.orphan_entry_refs.iter().cloned().collect();
    let atomic_section_actual: BTreeSet<(String, String)> =
        atomic.orphan_section_refs.iter().cloned().collect();
    let mut atomic_entry_ledger: BTreeSet<(String, String)> = BTreeSet::new();
    let mut atomic_section_ledger: BTreeSet<(String, String)> = BTreeSet::new();
    for entry in &loaded.config.orphan_ledger {
        match entry.kind {
            OrphanKind::AtomicEntryRef => {
                atomic_entry_ledger.insert((entry.from.clone(), entry.to.clone()));
            }
            OrphanKind::AtomicSectionRef => {
                atomic_section_ledger.insert((entry.from.clone(), entry.to.clone()));
            }
            // SPELLED RATHER THAN SWEPT (R1282). This ended in `_ => {}`, which
            // is the direction that reads as compliance: a SIXTH orphan kind
            // would fall into it, contribute to neither ledger set, and the
            // difference against the actual orphans would then report it as a
            // NEW orphan — or, on the other side, as one nobody registered. The
            // three below are handled by their own readers and saying so is what
            // makes a new kind a compile error here rather than a silent one.
            OrphanKind::MarkdownRef | OrphanKind::CodeCitation | OrphanKind::InventoryCitation => {}
        }
    }
    let atomic_new_entries: Vec<(String, String)> = atomic_entry_actual
        .difference(&atomic_entry_ledger)
        .cloned()
        .collect();
    let atomic_resolved_entries: Vec<(String, String)> = atomic_entry_ledger
        .difference(&atomic_entry_actual)
        .cloned()
        .collect();
    let atomic_new_sections: Vec<(String, String)> = atomic_section_actual
        .difference(&atomic_section_ledger)
        .cloned()
        .collect();
    let atomic_resolved_sections: Vec<(String, String)> = atomic_section_ledger
        .difference(&atomic_section_actual)
        .cloned()
        .collect();

    // T1 rule 4 (atomic axis) — Superseded sections must carry the
    // structural superseded_by forward-pointer (R342). State-based
    // post-condition gate reading the atomic store as SSOT; the CLI's
    // validate-workspace runs the same check, so the MCP wire must too
    // (R318 closed the gap where ops omitted it).
    let supersede_violations: Vec<String> =
        mnemosyne_validate::atomic_section_supersede_state_reject(atomic_store)
            .into_iter()
            .map(|e| {
                let ValidationError::SupersedeMissingRef { section_id, .. } = e;
                format!(
                    "§{} decision_status=Superseded but superseded_by is unset",
                    section_id
                )
            })
            .collect();

    // R296 publishable / audit divergence ledger gate. Each entry whose
    // publishable half diverges from the audit half must have a matching
    // [[publishable_override_ledger]] row (target_id + content_hash_after).
    let ledger = &loaded.config.publishable_override_ledger;
    let divergent: Vec<(&String, &mnemosyne_atomic::AtomicChangelogEntry)> = atomic_store
        .changelog_entries
        .iter()
        .filter(|(_, e)| !e.publishable_matches_audit())
        .collect();
    let publishable_divergence = divergent.len();
    let publishable_ledger_rows = ledger.len();
    let mut publishable_unmatched: Vec<String> = Vec::new();
    for (entry_id, entry) in &divergent {
        let current_hash = entry.publishable_hash_hex();
        let matched = ledger
            .iter()
            .any(|row| row.target_id == **entry_id && row.content_hash_after == current_hash);
        if !matched {
            publishable_unmatched.push(format!(
                "diverged `{}` — publishable_hash={} (no matching ledger row)",
                entry_id, current_hash
            ));
        }
    }

    // Store-registry integrity (R677, extending R675 from the kind facet to the
    // whole registry): every entity kind, and every fact's frame / branch /
    // entities / canon coordinates / evidence, must resolve. Enforced HERE in
    // the baseline gate — not only in validate-continuity's boundary — so a
    // half-migrated or out-of-band-edited store fails the gate a map adopter
    // actually runs. The SAME detector as the boundary, so the two enforce one
    // set (the R675 half-enforced-invariant rule, now over the whole registry).
    let registry_violations = mnemosyne_atomic::store_registry_violations(atomic_store);

    // Citation-gate COVERAGE (Round 783): every Rust source is either scanned or
    // declared out. Round 777 derived the scan set inside `crates/`, which left
    // the claim about WHICH trees hold citations still a hand list — and it had
    // drifted, silently, by four build scripts and all of `tools/`.
    //
    // Round 835 — the CODE root, not the anchor. `workspace_root` here is the
    // directory a command was invoked from; scan paths are declared relative to
    // `[workspace] root`, which is what `loaded.workspace_root` holds and what
    // every other path in the tool resolves against (the rule is stated on
    // `cascade::workspace_root_from`, whose own doc names `root = "../../.."`
    // as the case). Passing the anchor made this gate reject every external
    // workspace whose ledger lives in a subdirectory — reported from the field,
    // where five enrolled workspaces all failed on paths the SAME BINARY
    // resolved correctly in `validate-code-refs` one command over.
    let code_root = &loaded.workspace_root;
    let scan = {
        let cfg = loaded
            .config
            .plugins
            .as_ref()
            .and_then(|p| p.set_equality_validator.as_ref());
        let paths = cfg.map(|c| c.paths.clone()).unwrap_or_default();
        let exclusions = cfg.map(|c| c.scan_exclusions.clone()).unwrap_or_default();
        mnemosyne_validate::code_refs::scan_coverage(code_root, &paths, &exclusions).map_err(
            |e| {
                // Say WHICH root was used and WHERE IT CAME FROM. Without this
                // the message reads as an accusation against the consumer's
                // `paths`, and the obvious repair is to start editing correct
                // entries — the field report's diagnosis took three commands
                // because nothing in the failure named a root at all.
                OpError::from(anyhow::anyhow!(
                    "scan coverage: {e}\n  scan paths are resolved against {}",
                    loaded.root_provenance()
                ))
            },
        )?
    };
    let rel = |p: &std::path::Path| p.strip_prefix(code_root).unwrap_or(p).display().to_string();
    let scan_unscanned: Vec<String> = scan.unscanned.iter().map(|p| rel(p)).collect();

    // Round 840 — an exclusion is a CLAIM ("no citation this ledger gates lives
    // here") and nothing checked it. Reported from the field: the external spec
    // consumer followed our own four-line exclusion advice, checked the trees by
    // hand first, and found 55 hand-authored citations that would have been
    // silently un-gated. Only citations found NOWHERE the gate reads count — a
    // copy inside an excluded tree loses nothing, which is what keeps their
    // honest codegen-output exclusions silent.
    //
    // Round 854 — "nowhere the gate reads" now means every language the gate
    // reads. The same consumer reported the first version answering that
    // whole-tree question from a Rust-only file set, which named seven sections
    // cited and bound in scanned C++ as excluded-only.
    //
    // Round 867 — the attribution is derived ONCE here and shared by the axis and
    // its coverage line below, so no two answers to "whose numbering is this" can
    // exist in one run.
    let code_refs_cfg = loaded
        .config
        .plugins
        .as_ref()
        .and_then(|p| p.set_equality_validator.as_ref());
    let attribution = code_refs_cfg.map(|c| {
        mnemosyne_validate::code_refs::CitationAttribution::new(
            code_root,
            c,
            mnemosyne_validate::code_refs::NumberingOriginAxis::derive(code_root),
        )
    });
    let swallowed: Vec<String> = {
        match attribution.as_ref() {
            None => Vec::new(),
            Some(attr) => mnemosyne_validate::code_refs::swallowed_citations(&scan, &id_set, attr)
                .into_iter()
                .map(|s| {
                    format!(
                        "`{}` is cited only inside an excluded tree ({}:{}, {} file(s)) — \
                     the exclusion removed it from the gate entirely",
                        s.section_id,
                        rel(&s.file),
                        s.line,
                        s.occurrences
                    )
                })
                .collect(),
        }
    };

    // Round 866 — the swallowed answer above is read OUT OF the excluded set, so
    // whether it is stable depends on whether that set is the same on a
    // developer's disk and in CI. Round 864 asked the tree's own VCS that
    // question about the read set and left this one open; the consumer priced
    // it: 9591 of one ledger's 13685 excluded files exist only where someone
    // has built. It answers 0 swallowed on every ledger today, and that is a
    // measured result rather than a property (the Round 862 rule).
    let excluded_vcs =
        mnemosyne_validate::code_refs::vcs_ignored_among(code_root, &scan.excluded_files);

    // Round 984 — the same question asked of the READ set, with the predicate
    // that matters for a COUNT: not "is this build output" but "would a clone
    // have it". The gate's file counts are printed, and Round 978 established
    // that a count read off the disk is one nobody else can reproduce.
    let scan_read_record =
        mnemosyne_validate::code_refs::vcs_absent_from_record_among(code_root, &scan.scanned_files);

    // Round 867 — this axis LOOSENS where its siblings tighten, so it counts out
    // loud. The set is BOTH sides the swallowed answer is read out of: the read
    // set decides `still_seen` and the excluded set decides what is found, so a
    // subtree derived foreign on either side moves the answer.
    let numbering_origin = attribution.as_ref().map(|attr| {
        let both: std::collections::BTreeSet<std::path::PathBuf> = scan
            .scanned_files
            .iter()
            .chain(scan.excluded_files.iter())
            .cloned()
            .collect();
        mnemosyne_validate::code_refs::numbering_origin_coverage(attr, &both)
    });

    // Failure aggregation.
    let mut failure_reasons: Vec<String> = Vec::new();
    if !scan_unscanned.is_empty() {
        failure_reasons.push(format!(
            "{} Rust source(s) neither scanned by [plugins.set_equality_validator].paths \
             nor declared in scan_exclusions — add a path or declare the exclusion",
            scan_unscanned.len()
        ));
    }
    if !scan.stale_exclusions.is_empty() {
        failure_reasons.push(format!(
            "{} scan_exclusions entry(ies) match no file — delete them",
            scan.stale_exclusions.len()
        ));
    }
    // A REJECT, like its Round 783 sibling: an exclusion that removes the only
    // copy of a citation is a gate reporting clean over coverage it gave away.
    if !swallowed.is_empty() {
        failure_reasons.push(format!(
            "{} citation(s) exist only inside an excluded tree — scan the tree or \
             bind the citation; an exclusion asserts the gate loses nothing",
            swallowed.len()
        ));
    }
    if !registry_violations.is_empty() {
        let sample = registry_violations
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        failure_reasons.push(format!(
            "store registry integrity: {} out-of-band violation(s) — {}",
            registry_violations.len(),
            sample
        ));
    }
    if !orphan_new.is_empty() {
        failure_reasons.push(format!(
            "new orphan {} cases — register in [[orphan_ledger]] or fix",
            orphan_new.len()
        ));
    }
    if !orphan_resolved.is_empty() {
        failure_reasons.push(format!(
            "{} ledger entry(ies) resolved — delete from [[orphan_ledger]]",
            orphan_resolved.len()
        ));
    }
    if t3_reject_count > 0 {
        failure_reasons.push(format!(
            "T3 deterministic violation {} cases — terminology_consistency",
            t3_reject_count
        ));
    }
    if !atomic_new_entries.is_empty() || !atomic_new_sections.is_empty() {
        failure_reasons.push(format!(
            "atomic orphan new (entries={}, sections={})",
            atomic_new_entries.len(),
            atomic_new_sections.len()
        ));
    }
    if !atomic_resolved_entries.is_empty() || !atomic_resolved_sections.is_empty() {
        failure_reasons.push(format!(
            "atomic orphan resolved (entries={}, sections={})",
            atomic_resolved_entries.len(),
            atomic_resolved_sections.len()
        ));
    }
    if !supersede_violations.is_empty() {
        failure_reasons.push(format!(
            "T1 rule 4 (atomic axis): {} Superseded section(s) without superseding cross-ref",
            supersede_violations.len()
        ));
    }
    if !publishable_unmatched.is_empty() {
        failure_reasons.push(format!(
            "publishable/audit divergence on {} entry(ies) without matching [[publishable_override_ledger]] row",
            publishable_unmatched.len()
        ));
    }
    // Round 983 — whether an entry id is even required to date the counts in
    // its own prose. Resolved through the same shared path the append gate
    // uses, and counted with production's own resolver, so this cannot say one
    // thing while the gate does another.
    let entry_id_dating = if crate::workspace_entry_id_prefix(workspace_root)?.is_empty() {
        EntryIdDating::NotDemanded
    } else {
        EntryIdDating::Demanded {
            dated: atomic_store
                .changelog_entries
                .keys()
                .filter(|id| mnemosyne_atomic::project::parse_round_number(id).is_some())
                .count(),
            total: atomic_store.changelog_entries.len(),
        }
    };

    // Round 979 — a census an UNCOMMITTED entry records must be what the
    // workspace's report says right now.
    // One reader of the committed ledger for both axes that ask about it.
    let committed = CommittedStores::default();
    let (census_reach, census_stale) =
        census_contemporaneity(workspace_root, atomic_store, &committed)?;
    if !census_stale.is_empty() {
        failure_reasons.push(format!(
            "{} uncommitted entry census row(s) disagree with the workspace's [census] report",
            census_stale.len()
        ));
    }
    // Round 1316 — an entry this commit is ADDING that claims a run in prose
    // must file that run as data.
    let (verification_record_reach, verification_unrecorded) =
        verification_records(workspace_root, atomic_store, &committed)?;
    if !verification_unrecorded.is_empty() {
        failure_reasons.push(format!(
            "{} uncommitted entry(ies) claim a verification run they do not file",
            verification_unrecorded.len()
        ));
    }
    // Round 1341 — what the inventory axes hold. Counted, never judged: the
    // adopter who asked for the arrival check is right that "unchecked" must not
    // read as a pass, and the answer at zero population is to SAY the number
    // rather than to invent a refusal nobody can satisfy.
    let inventory_axis_reach = InventoryAxisReach::of(atomic_store);
    let failed = !failure_reasons.is_empty();

    Ok(ValidateWorkspaceReport {
        census_stale,
        census_reach,
        entry_id_dating,
        verification_unrecorded,
        verification_record_reach,
        inventory_axis_reach,
        orphan_actual,
        orphan_ledger: orphan_ledger_view,
        orphan_new,
        orphan_resolved,
        atomic_entries: atomic.entries,
        atomic_sections: atomic.sections,
        atomic_orphan_entry_refs: atomic.orphan_entry_refs.len(),
        atomic_orphan_section_refs: atomic.orphan_section_refs.len(),
        atomic_new_entries,
        atomic_resolved_entries,
        atomic_new_sections,
        atomic_resolved_sections,
        style_t3_reject: t3_reject_count,
        style_t3_warn: t3_warn_count,
        style_t4_info: t4_count,
        style_t3_reject_messages: t3_reject_messages,
        supersede_violations,
        publishable_divergence,
        publishable_ledger_rows,
        publishable_unmatched,
        store_registry_violations: registry_violations.len(),
        scan_considered: scan.considered,
        scan_scanned: scan.scanned,
        scan_unscanned,
        scan_stale_exclusions: scan.stale_exclusions,
        scan_excluded_but_scanned: scan.excluded_but_scanned.iter().map(|p| rel(p)).collect(),
        scan_gate_files: scan.scanned_files.len(),
        scan_excluded_files: scan.excluded_files.len(),
        scan_excluded_vcs: excluded_vcs,
        scan_read_record,
        scan_swallowed_citations: swallowed,
        scan_numbering_origin: numbering_origin,
        failed,
        failure_reasons,
    })
}

/// WHAT THE CONTEMPORANEITY CHECK COULD SEE (Round 980).
///
/// A verdict of "no violations" is worth what the reach behind it is worth, and
/// this check has four ways of finding nothing — three of which are not the
/// same as "nothing is wrong". Round 979 shipped it reporting only violations,
/// so a workspace that had never installed the pre-commit hook, or kept no
/// census at all, read exactly like one the gate had just cleared. That silence
/// was named in Round 979's own carry as "nothing here tells them so" and is
/// this type: every way of not knowing gets a name in the output, which is the
/// Round 854 rule (a zero out of a population of zero is not a clean bill).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CensusReach {
    /// The workspace declares no `[census] report`, so no entry here can record
    /// a census and there is nothing this check could ever say.
    NotDeclared,
    /// A report is declared and no entry records a census yet.
    NothingRecorded,
    /// Which entries this commit ADDS is unknowable — outside a repository, on a
    /// branch with no `HEAD`, or with a committed store that will not parse — so
    /// no entry can be checked and none is reported as wrong.
    Undecidable { reason: String },
    /// The population the check read.
    Measured {
        /// Entries in the store that record a census at all.
        recorded: usize,
        /// Of those, the ones this commit is adding, checked against the report
        /// in the working tree.
        uncommitted: usize,
        /// Of those, the ones the TIP commit added, checked against the report as
        /// that commit left it — the arm that needs no hook and runs in CI.
        landed_at_head: usize,
        /// Older entries: what the report said when they landed is behind more
        /// history than a bounded check will walk.
        out_of_reach: usize,
        /// Census rows compared against a report.
        rows_checked: usize,
    },
}

/// WHAT THE VERIFICATION-RECORD CHECK COULD SEE (Round 1316).
///
/// Same three-part shape as [`CensusReach`], and for the same reason: an empty
/// violation list is worth what the reach behind it is worth, and there are two
/// ways of finding nothing here that are not "nothing is wrong".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VerificationRecordReach {
    /// Neither arm's ledger had adopted the record yet, so nothing is judged.
    /// See [`verification_records`] for why adoption is asked of the COMMITTED
    /// history rather than of the tree in hand.
    NotAdopted { claiming: usize, recording: usize },
    /// Which entries this commit ADDS is unknowable — outside a repository, on
    /// a branch with no `HEAD`, or with a committed store that will not parse —
    /// so no entry is checked and none is reported as wrong.
    Undecidable { reason: String },
    /// The population the check read.
    Measured {
        /// Entries whose verification bullets claim a run, over the whole
        /// ledger. Frozen history is in here and is never a violation.
        claiming: usize,
        /// Of those, the ones that file the run as data.
        recording: usize,
        /// Entries this commit is ADDING that were checked, because the store
        /// at HEAD had already adopted the record.
        uncommitted: usize,
        /// Entries the TIP commit added that were checked, because the store at
        /// HEAD~1 had already adopted it — the arm that needs no hook and runs
        /// in CI.
        landed_at_head: usize,
        /// Entries within reach whose own arm had not adopted the record when
        /// they landed. A rule cannot bind a round that ran before it existed.
        not_yet_binding: usize,
        /// Entries older than this check reaches: frozen, counted, not judged.
        out_of_reach: usize,
    },
}

/// WHAT THE INVENTORY AXES HOLD, AND WHAT NOTHING HERE CHECKS (Round 1341).
///
/// THE ADOPTER ASKED FOR THIS IN THE RIGHT WORDS: *a disposition wants an
/// arrival check, and "unchecked" must not read as a pass.* The axes landed in
/// Round 1321 — `modality` says how a requirement is stated, `disposition` says
/// where it is satisfied — and `delegated { to_doc, to_id }` names a requirement
/// in ANOTHER document. A store has no cross-workspace reference, so nothing in
/// this repository resolves that name, and until now nothing SAID so either: the
/// limitation was written in a doc comment on the type and the gate printed the
/// same silence for "no delegated rows" and "delegated rows nobody checked".
///
/// SO THE REPORT CARRIES THE REACH, THE WAY THE READER AXIS DOES (Round 1326).
/// No new refusal: the population is zero in every store on this machine, and a
/// gate that reddens on the day an axis is adopted is one an adopter turns off
/// (Rounds 819 and 855 are the precedent). What is owed at zero population is a
/// number that says zero and a sentence that says which question it answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct InventoryAxisReach {
    /// Inventory entries in the store.
    pub entries: usize,
    /// Entries carrying a `modality`.
    pub with_modality: usize,
    /// Entries carrying a `disposition`, by kind.
    pub implemented: usize,
    pub delegated: usize,
    pub out_of_scope: usize,
    pub system_level: usize,
    /// `<entry id> -> <to_doc>#<to_id>` for every delegated row, so the rows
    /// nothing verifies can be chased by the person reading the report rather
    /// than only counted. Bounded by the caller when it prints.
    pub delegations: Vec<String>,
}

impl InventoryAxisReach {
    /// What this workspace's inventory axes say, counted from the store.
    #[must_use]
    pub fn of(store: &mnemosyne_atomic::AtomicStore) -> Self {
        use mnemosyne_core::InventoryDisposition as Disposition;
        let mut reach = Self {
            entries: store.inventory_entries.len(),
            with_modality: 0,
            implemented: 0,
            delegated: 0,
            out_of_scope: 0,
            system_level: 0,
            delegations: Vec::new(),
        };
        for (id, entry) in &store.inventory_entries {
            if entry.modality.is_some() {
                reach.with_modality += 1;
            }
            match &entry.disposition {
                None => {}
                Some(Disposition::Implemented {}) => reach.implemented += 1,
                Some(Disposition::OutOfScope { .. }) => reach.out_of_scope += 1,
                Some(Disposition::SystemLevel { .. }) => reach.system_level += 1,
                Some(Disposition::Delegated { to_doc, to_id }) => {
                    reach.delegated += 1;
                    reach.delegations.push(format!("{id} -> {to_doc}#{to_id}"));
                }
            }
        }
        reach
    }

    /// Entries carrying a disposition of any kind.
    #[must_use]
    pub fn with_disposition(&self) -> usize {
        self.implemented + self.delegated + self.out_of_scope + self.system_level
    }
}

/// WHETHER THE LEDGER'S COUNTS ARE DATED AT ALL (Round 983).
///
/// The ledger needs no ban on undated counts, and the reason is structural: an
/// entry is filed under its own round, so a count inside it is pinned to the
/// moment it was taken. That property is worth exactly what the entry id
/// guarantees — and it is guaranteed only where a workspace configures
/// `schema.entry_id_prefix`, because the Round 976 gate demands a number only
/// after a prefix it was given. A consumer with `entry_id_prefix = ""` has the
/// gate stand down and gets no dating at all.
///
/// Round 976 stated that in its own carry and ended with "nothing here tells
/// them so". Nothing did. This is the same defect Round 980 closed one axis
/// over, found by a program rather than by re-reading: every state is named in
/// the output, so a workspace that has the protection and one that never could
/// no longer print the same clean.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryIdDating {
    /// No `schema.entry_id_prefix`, so the Round 976 gate stands down: nothing
    /// demands a number in an entry id, and every count in this ledger's prose
    /// is therefore undated.
    NotDemanded,
    /// The gate is in force. `dated` counts entries whose id yields a round
    /// number through the projection's own resolver; anything short of `total`
    /// is frozen history from before the gate.
    Demanded { dated: usize, total: usize },
}

/// THE CENSUS AN ENTRY IS ABOUT TO FREEZE MUST BE THE ONE THE TREE HOLDS NOW.
///
/// `--record-census` reads the workspace's report, so the number in an entry is
/// derived and never typed. What derivation alone cannot close is ORDER: a round
/// that appends its entry, then moves the population and re-blesses the report,
/// freezes a count that was true one step earlier. Nothing downstream can tell
/// that apart from a count that simply aged — an entry is history, and history
/// is supposed to disagree with the present.
///
/// It IS decidable at exactly one moment: while the entry is still uncommitted.
/// So the question this asks is narrow on purpose — not "does every recorded
/// census match today" (which would fail on every honest older entry) but "does
/// the census this commit is ADDING match what this tree says", which is the
/// only version of the question with a right answer.
///
/// REACH, stated rather than implied: in CI nothing is uncommitted, so the
/// entry set is empty and this passes VACUOUSLY there. It bites in the tree that
/// wrote the entry, on the `validate-workspace` the pre-commit hook already
/// runs. That is the same shape as the runbook-tracking gate, and for the same
/// reason: a defect that can only exist before a commit has to be caught before
/// the commit.
///
/// Every way of NOT KNOWING yields an empty answer rather than a violation: no
/// `[census]` table, no git, no `HEAD` (the first commit of a repository), an
/// unreadable committed store. A gate that guessed here would reject a
/// legitimate workspace for the shape of its history.
fn census_contemporaneity(
    workspace_root: &Path,
    store: &mnemosyne_atomic::AtomicStore,
    committed: &CommittedStores,
) -> Result<(CensusReach, Vec<String>), OpError> {
    if crate::workspace_census_report_path(workspace_root)?.is_none() {
        return Ok((CensusReach::NotDeclared, Vec::new()));
    }
    let recording: Vec<(&String, &Vec<mnemosyne_atomic::PopulationCensus>)> = store
        .changelog_entries
        .iter()
        .filter(|(_, e)| !e.population_census.is_empty())
        .map(|(id, e)| (id, &e.population_census))
        .collect();
    if recording.is_empty() {
        return Ok((CensusReach::NothingRecorded, Vec::new()));
    }
    let undecidable = |why: &str| {
        Ok((
            CensusReach::Undecidable {
                reason: why.to_string(),
            },
            Vec::new(),
        ))
    };
    let sidecar = crate::resolve_sidecar(workspace_root, None)?;
    let (Some(dir), Some(name)) = (sidecar.parent(), sidecar.file_name()) else {
        return undecidable("the atomic sidecar has no parent directory to ask git from");
    };
    let already: BTreeSet<String> = match committed.entries(dir, name, "HEAD") {
        Ok(ids) => ids,
        Err(why) => return undecidable(&why),
    };

    // Round 982 — the entries the TIP COMMIT added, and the report as that
    // commit left it. This is the arm that needs no pre-commit hook: a consumer
    // who never installed one still gets every round checked by CI, on the push
    // that lands it. Bounded to one commit back on purpose — asking "what did
    // the report say when THIS entry landed" for an arbitrary entry is a pickaxe
    // walk over every revision of a multi-megabyte store, and a gate that costs
    // that gets turned off.
    let previous: Option<BTreeSet<String>> = committed.entries(dir, name, "HEAD~1").ok();
    let head_report: Option<Vec<mnemosyne_atomic::PopulationCensus>> =
        git_census_report(workspace_root, "HEAD");

    let recorded = recording.len();
    let mut uncommitted = 0usize;
    let mut landed_at_head = 0usize;
    let mut out_of_reach = 0usize;
    let mut rows_checked = 0usize;
    let mut stale = Vec::new();
    let mut report: Option<Vec<mnemosyne_atomic::PopulationCensus>> = None;
    for (id, rows) in recording {
        let at_head = already.contains(id);
        let landed_here = at_head && previous.as_ref().is_some_and(|p| !p.contains(id));
        if at_head && !landed_here {
            out_of_reach += 1;
            continue;
        }
        // Resolved once, and only for a tree that has something to check — a
        // workspace with no `[census]` table cannot have recorded one either,
        // so reaching here with an unreadable report is a real defect and says
        // so rather than passing quietly.
        let axes = if landed_here {
            landed_at_head += 1;
            match &head_report {
                Some(a) => a,
                None => {
                    out_of_reach += 1;
                    landed_at_head -= 1;
                    continue;
                }
            }
        } else {
            uncommitted += 1;
            match &report {
                Some(a) => a,
                None => {
                    report = Some(crate::workspace_population_census(workspace_root)?);
                    report.as_ref().expect("just resolved")
                }
            }
        };
        for row in rows {
            rows_checked += 1;
            if !axes.contains(row) {
                stale.push(format!(
                    "{id}: `{}` recorded as {}={} {}={}, which is not what the \
                     census report it was filed against says — re-bless the \
                     report and append the entry after it, in that order",
                    row.axis, row.left_label, row.left, row.right_label, row.right
                ));
            }
        }
    }
    Ok((
        CensusReach::Measured {
            recorded,
            uncommitted,
            landed_at_head,
            out_of_reach,
            rows_checked,
        },
        stale,
    ))
}

/// The words a verification bullet uses when it CLAIMS a run happened
/// (Round 1316).
///
/// ONE DEFINITION, because this predicate is both the measurement and the gate.
/// The 380-of-1059 that opened this debt was counted with exactly these four
/// spellings, and a gate built on a second list would be a gate about a
/// different population than the one that justified building it.
///
/// It is deliberately about the SHAPE OF THE CLAIM and not about what ran: a
/// bullet naming the wrapper, or a status it prints, is a bullet asserting that
/// a command was executed and came out a particular way. Bullets that describe
/// what was measured, read or reasoned claim no run and are not asked for a
/// record. It over-reaches on a bullet that merely mentions the wrapper by name;
/// that direction is the safe one, because the repair is to file the record the
/// bullet is talking about.
///
/// AND THE VOCABULARY IS DERIVED FROM THE LEDGER RATHER THAN CHOSEN (Round
/// 1340). It was four literals — `verify.sh`, `check-side-workspaces`, `exit 0`,
/// `rc=0` — and this repository's rounds do not write their verdicts that way.
/// Measured over the store on 2026-09-15: of the 24 entries that FILE a
/// verification record, FOUR were not recognised as claiming one, and Round
/// 1316 — the round that built this gate — was among them. What they write
/// instead is a tally (`2228 passed, 0 failed`, 357 entries use `<n> failed`)
/// and the wrapper's own sealed spelling with an equals sign (`exit=0`, 33
/// entries), neither of which the four literals contain. An entry that says
/// `sealed as exit=0` and files nothing passed this gate in silence, which is
/// the exact shape the gate exists to refuse.
///
/// SO THE SPELLINGS ARE SCANNED, NOT LISTED. An exit status in any of the four
/// ways this ledger writes one, or a test tally, or the name of a gate that
/// produces either. The list that remains — the two gate NAMES — is a list
/// because those are proper nouns; a status is a shape and is read as one.
///
/// THE LAW THAT KEEPS THIS FROM DRIFTING AGAIN IS NOT HERE, and that is the
/// point: `every_entry_that_files_a_record_is_recognised_as_claiming_one` puts
/// this predicate to the real ledger's own entries, so the next round to write
/// its verdict in a new spelling and file a record turns that test red instead
/// of quietly leaving the population.
pub fn claims_a_run(verification_bullets: &[String]) -> bool {
    verification_bullets.iter().any(|b| bullet_claims_a_run(b))
}

/// The gates whose NAME in a bullet is itself the claim that one ran.
const RUN_GATES: [&str; 2] = ["verify.sh", "check-side-workspaces"];

/// Whether one bullet asserts that something was executed and came out a
/// particular way.
fn bullet_claims_a_run(bullet: &str) -> bool {
    RUN_GATES.iter().any(|gate| bullet.contains(gate))
        || names_an_exit_status(bullet)
        || names_a_test_tally(bullet)
}

/// `exit 0` · `exit=101` · `exit code 2` · `rc=0` — one thing in four spellings.
///
/// THE DIGIT IS REQUIRED, so that prose ABOUT exiting ("the gate would exit
/// rather than guess") is not read as a verdict somebody reached.
fn names_an_exit_status(bullet: &str) -> bool {
    let digit_first = |rest: &str| rest.starts_with(|c: char| c.is_ascii_digit());
    let after_exit = bullet.match_indices("exit").any(|(at, word)| {
        let rest = &bullet[at + word.len()..];
        let rest = rest.strip_prefix(" code").unwrap_or(rest);
        rest.strip_prefix(' ')
            .or_else(|| rest.strip_prefix('='))
            .is_some_and(digit_first)
    });
    after_exit
        || bullet
            .match_indices("rc=")
            .any(|(at, word)| digit_first(&bullet[at + word.len()..]))
}

/// `2228 passed, 0 failed` — the shape a round's suite result actually takes.
///
/// A COUNT IMMEDIATELY BEFORE THE WORD, so "the injections passed through the
/// port" is prose and "17 passed" is a result.
fn names_a_test_tally(bullet: &str) -> bool {
    let bytes = bullet.as_bytes();
    [" passed", " failed"].iter().any(|tail| {
        bullet
            .match_indices(tail)
            .any(|(at, _)| at > 0 && bytes[at - 1].is_ascii_digit())
    })
}

/// AN ENTRY THAT CLAIMS A RUN MUST FILE ONE (Round 1316).
///
/// The defect: a round's verification bullets say the suite was green, and
/// nothing re-derives that. Measured on this repository's ledger on 2026-09-03,
/// 380 of 1059 entries claim a run in prose and 0 record one — and Round 1313's
/// entry is the instance where the claim was false when it was written, which
/// no gate caught and which the append-only ledger cannot repair.
///
/// WHY THE QUESTION IS NARROW, exactly as [`census_contemporaneity`]'s is.
/// "Does every entry that claims a run file one" fails on all 380 honest older
/// entries, and retroactive repair is a frozen-ledger violation — so the
/// question asked here is "does the entry this commit is ADDING file one",
/// which is the only version with a right answer. Frozen history is COUNTED in
/// the reach and never judged.
///
/// WHY IT STANDS DOWN UNTIL THE LEDGER HAS ADOPTED THE RECORD. A workspace that
/// has never filed a verification run has not adopted the convention, and a gate
/// that demanded one from it would fail a consumer for someone else's rule. The
/// first entry to file one turns it on, and from then on it stays on: a ratchet
/// rather than a flag day, which is also why the reach is printed and not only
/// the violations.
///
/// AND ADOPTION IS ASKED OF THE COMMITTED HISTORY, PER ARM. This is the part
/// that is not decoration. The store in hand is the one the adopting round is
/// writing, so asking IT would turn the gate on for the very round that
/// introduced the record — and, worse, for whatever the tip commit happened to
/// contain, which is frozen and unrepairable. So each arm asks the history that
/// existed when its entries were written: an UNCOMMITTED entry is bound if the
/// store at HEAD already filed a run, and an entry the TIP COMMIT added is
/// bound if the store at HEAD~1 already did. A rule cannot bind a round that
/// ran before it existed, and the ledger is append-only, so a rule that reached
/// backwards would state a violation nobody is able to fix.
///
/// REACH, stated rather than implied: in CI nothing is uncommitted, so that arm
/// is empty there and the `landed_at_head` arm is what bites — the same
/// two-armed shape as the census check, and for the same reason.
fn verification_records(
    workspace_root: &Path,
    store: &mnemosyne_atomic::AtomicStore,
    committed: &CommittedStores,
) -> Result<(VerificationRecordReach, Vec<String>), OpError> {
    // AND AN ENTRY THAT FILED A RECORD IS IN THE POPULATION WHATEVER ITS PROSE
    // SAYS (Round 1340). Filing one IS claiming one — the record carries the
    // command and the status it sealed — so reading the claim only out of the
    // prose let the two numbers on the report line disagree: 24 entries carried
    // a record while the line said 20 filed one, because four of them wrote
    // their verdict in a spelling the predicate did not know. A reach that can
    // report fewer records than the store holds is an instrument nobody can
    // check the store with, and the floor makes that arithmetic impossible
    // rather than merely unlikely.
    let claiming: Vec<(&String, bool)> = store
        .changelog_entries
        .iter()
        .filter(|(_, e)| claims_a_run(&e.verification_bullets) || !e.verification_runs.is_empty())
        .map(|(id, e)| (id, !e.verification_runs.is_empty()))
        .collect();
    let total_claiming = claiming.len();
    let recording = claiming.iter().filter(|(_, r)| *r).count();
    let not_adopted = |claiming: usize, recording: usize| {
        Ok((
            VerificationRecordReach::NotAdopted {
                claiming,
                recording,
            },
            Vec::new(),
        ))
    };
    let undecidable = |why: &str| {
        Ok((
            VerificationRecordReach::Undecidable {
                reason: why.to_string(),
            },
            Vec::new(),
        ))
    };
    let sidecar = crate::resolve_sidecar(workspace_root, None)?;
    let (Some(dir), Some(name)) = (sidecar.parent(), sidecar.file_name()) else {
        return undecidable("the atomic sidecar has no parent directory to ask git from");
    };
    let head = match committed.view(dir, name, "HEAD") {
        Ok(head) => head,
        Err(why) => return undecidable(&why),
    };
    let previous: Option<StoreView> = committed.view(dir, name, "HEAD~1").ok();
    let binds_the_tip = previous.as_ref().is_some_and(|p| p.adopted);
    if !head.adopted && !binds_the_tip {
        return not_adopted(total_claiming, recording);
    }

    let mut uncommitted = 0usize;
    let mut landed_at_head = 0usize;
    let mut not_yet_binding = 0usize;
    let mut out_of_reach = 0usize;
    let mut missing = Vec::new();
    for (id, records) in claiming {
        let at_head = head.ids.contains(id);
        let landed_here = at_head && previous.as_ref().is_some_and(|p| !p.ids.contains(id));
        if at_head && !landed_here {
            out_of_reach += 1;
            continue;
        }
        // Each arm against the history its entries were written on top of.
        let bound = if landed_here {
            binds_the_tip
        } else {
            head.adopted
        };
        if !bound {
            not_yet_binding += 1;
            continue;
        }
        if landed_here {
            landed_at_head += 1;
        } else {
            uncommitted += 1;
        }
        if !records {
            missing.push(format!(
                "{id}: its verification bullets claim a run and it files none — \
                 re-run the verification through the wrapper and append with \
                 `--record-verification <record>`, so what this entry says about \
                 its own suite is the wrapper's answer rather than the author's"
            ));
        }
    }
    Ok((
        VerificationRecordReach::Measured {
            claiming: total_claiming,
            recording,
            uncommitted,
            landed_at_head,
            not_yet_binding,
            out_of_reach,
        },
        missing,
    ))
}

/// A committed store as one revision left it: which entries it held, and
/// whether any of them had adopted the verification record (Round 1316).
struct StoreView {
    ids: BTreeSet<String>,
    adopted: bool,
}

/// THE COMMITTED LEDGER, READ ONCE PER RUN.
///
/// Two axes ask what `HEAD` and `HEAD~1` committed: census contemporaneity
/// (which entries each revision held) and verification records (the same, and
/// whether any had adopted the record). Each asked git for every file of every
/// revision afresh — on a sealed ledger of nine segments that was nineteen
/// `git show`s per run, eight of them for segments byte-identical at both
/// revisions, and six seconds of a 69-second validate. So a revision is spliced
/// and parsed once whichever axis asks first, and a file is fetched by its git
/// object id, which makes a blob two revisions share one inflation. The id is
/// git's own content address, so nothing here decides that two files are the
/// same: the segment's sha256 is still checked against the main file that lists
/// it, every time it is spliced.
#[derive(Default)]
struct CommittedStores {
    /// `(sidecar directory, sidecar name, revision)` -> the store it committed,
    /// or why it has none.
    revisions: RefCell<BTreeMap<(PathBuf, OsString, String), CommittedStore>>,
    /// Git object id -> the blob's bytes.
    blobs: RefCell<BTreeMap<String, Vec<u8>>>,
}

/// A revision's committed store, or why it has none.
type CommittedStore = Result<Rc<serde_json::Value>, String>;

impl CommittedStores {
    /// One file as `rev` committed it, by its path relative to `dir`.
    fn file(&self, dir: &Path, rev: &str, relative: &str) -> Result<Vec<u8>, String> {
        let missing = || {
            format!(
                "git has no committed `{relative}` at {rev} (outside a repository, or before \
                 the first commit)"
            )
        };
        let out = mnemosyne_core::git_in(dir)
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{rev}:./{relative}"),
            ])
            .output()
            .map_err(|_| "git is not runnable here".to_string())?;
        if !out.status.success() {
            return Err(missing());
        }
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if let Some(bytes) = self.blobs.borrow().get(&id) {
            return Ok(bytes.clone());
        }
        let out = mnemosyne_core::git_in(dir)
            .args(["cat-file", "blob", &id])
            .output()
            .map_err(|_| "git is not runnable here".to_string())?;
        if !out.status.success() {
            return Err(missing());
        }
        self.blobs.borrow_mut().insert(id, out.stdout.clone());
        Ok(out.stdout)
    }

    /// Round 1345 — the store `rev` committed, as the ONE ledger it is: the main
    /// file, with every segment it had sealed spliced in from the same revision.
    ///
    /// The three readers of a committed store (which entries a revision held,
    /// whether it had adopted the verification record, which entries the tip
    /// commit added) each read the main file alone, and a sealed store's main
    /// file holds only its open tail. Every sealed entry then read as not
    /// committed, so a frozen entry that claims a run in prose and files none
    /// (the 380 the record was measured on) would be judged as if this commit
    /// were adding it, and a ledger whose only recorded runs had been sealed
    /// would read as one that never adopted the record. A segment that cannot be
    /// read, or that disagrees with the sha256 the main file records, is not
    /// knowing, never a shorter ledger.
    fn store(&self, dir: &Path, name: &OsStr, rev: &str) -> CommittedStore {
        let key = (dir.to_path_buf(), name.to_os_string(), rev.to_string());
        if let Some(known) = self.revisions.borrow().get(&key) {
            return known.clone();
        }
        let read = || -> CommittedStore {
            let main = self.file(dir, rev, &name.to_string_lossy())?;
            let mut store: serde_json::Value = serde_json::from_slice(&main)
                .map_err(|_| format!("the store committed at {rev} does not parse as JSON"))?;
            mnemosyne_atomic::splice_ledger_segments_from(&mut store, |file| {
                self.file(dir, rev, file)
            })
            .map_err(|e| format!("the ledger committed at {rev} cannot be read whole: {e}"))?;
            Ok(Rc::new(store))
        };
        let store = read();
        self.revisions.borrow_mut().insert(key, store.clone());
        store
    }

    /// [`StoreView`] for `rev`, or why that revision has no readable store.
    fn view(&self, dir: &Path, name: &OsStr, rev: &str) -> Result<StoreView, String> {
        let store = self.store(dir, name, rev)?;
        let entries = store.get("changelog_entries").and_then(|v| v.as_object());
        Ok(StoreView {
            ids: entries
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default(),
            // Read off the SERIALIZED shape rather than by deserializing the whole
            // store: this runs on every validate, the file is megabytes, and the
            // question is only whether the key is present and non-empty anywhere.
            adopted: entries.is_some_and(|o| {
                o.values().any(|e| {
                    e.get("verification_runs")
                        .and_then(|v| v.as_array())
                        .is_some_and(|a| !a.is_empty())
                })
            }),
        })
    }

    /// The changelog entry ids a committed store holds at `rev`, or why that
    /// revision has no readable store (Round 982).
    fn entries(&self, dir: &Path, name: &OsStr, rev: &str) -> Result<BTreeSet<String>, String> {
        Ok(self
            .store(dir, name, rev)?
            .get("changelog_entries")
            .and_then(|v| v.as_object())
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default())
    }
}

/// The census report as `rev` left it, or `None` when that revision has none
/// (Round 982) — a workspace that declared `[census]` later, a shallow clone, a
/// report tracked under a different path back then.
fn git_census_report(
    workspace_root: &Path,
    rev: &str,
) -> Option<Vec<mnemosyne_atomic::PopulationCensus>> {
    let path = crate::workspace_census_report_path(workspace_root).ok()??;
    let (dir, name) = (path.parent()?, path.file_name()?);
    let out = mnemosyne_core::git_in(dir)
        .args(["show", &format!("{rev}:./{}", name.to_string_lossy())])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let report: PopulationCensusReport = serde_json::from_slice(&out.stdout).ok()?;
    Some(report.axes)
}

impl ValidateWorkspaceReport {
    /// Render the report as the same plain-text summary the CLI bin
    /// previously emitted (line-for-line compat). Used by both `mnemosyne-
    /// cli validate-workspace` and the MCP server's `validate_workspace`
    /// tool so the human-readable output stays stable.
    pub fn render_plain(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let _ = writeln!(out, "=== mnemosyne-cli validate-workspace ===");
        let _ = writeln!(
            out,
            "T1 orphan total={} (ledger={}, new=+{}, resolved=-{})",
            self.orphan_actual.len(),
            self.orphan_ledger.len(),
            self.orphan_new.len(),
            self.orphan_resolved.len(),
        );
        for o in &self.orphan_actual {
            let _ = writeln!(
                out,
                "  orphan {}: §{} -> §{}",
                o.doc, o.from_section, o.to_target
            );
        }
        if !self.orphan_new.is_empty() {
            let _ = writeln!(out, "new orphans (ledger registration or fix enforced):");
            for o in &self.orphan_new {
                let _ = writeln!(
                    out,
                    "  + {}: §{} -> §{}",
                    o.doc, o.from_section, o.to_target
                );
            }
        }
        if !self.orphan_resolved.is_empty() {
            let _ = writeln!(out, "resolved ledger entries (delete from ledger):");
            for o in &self.orphan_resolved {
                let _ = writeln!(
                    out,
                    "  - {}: §{} -> §{}",
                    o.doc, o.from_section, o.to_target
                );
            }
        }
        let _ = writeln!(
            out,
            "style violations: T3 reject={} / T3 warn={} / T4 info={} (Round 138 tier mobility ratify)",
            self.style_t3_reject, self.style_t3_warn, self.style_t4_info
        );
        for m in &self.style_t3_reject_messages {
            let _ = writeln!(out, "  - {}", m);
        }
        let _ = writeln!(
            out,
            "atomic ledger: entries={} / sections={} / orphan_refs={}+{}",
            self.atomic_entries,
            self.atomic_sections,
            self.atomic_orphan_entry_refs,
            self.atomic_orphan_section_refs,
        );
        for v in &self.supersede_violations {
            let _ = writeln!(out, "  T1 rule 4 (atomic axis): {}", v);
        }
        let _ = writeln!(
            out,
            "store registry integrity: {} out-of-band violation(s) (Round 677)",
            self.store_registry_violations
        );
        // The considered count is the non-vacuity figure: "0 unscanned" out of 0
        // sources is what a broken walk reports, so both numbers are printed.
        let _ = writeln!(
            out,
            "citation-gate coverage: {} rust source(s), {} scanned, {} unscanned, {} stale exclusion(s) (Round 783)",
            self.scan_considered,
            self.scan_scanned,
            self.scan_unscanned.len(),
            self.scan_stale_exclusions.len(),
        );
        for p in &self.scan_unscanned {
            let _ = writeln!(out, "  unscanned: {}", p);
        }
        for e in &self.scan_stale_exclusions {
            let _ = writeln!(out, "  stale exclusion: {}", e);
        }
        // Round 860 — say it once with the count and the repair, then name a few.
        // A consumer reaching for `scan_exclusions` to stop the gate reading a
        // subtree gets config that matches files and changes nothing; the field
        // report that found this had to diff the counts to notice.
        if !self.scan_excluded_but_scanned.is_empty() {
            let _ = writeln!(
                out,
                "  advisory: {} file(s) are BOTH covered by [plugins.set_equality_validator].paths \
                 and named by scan_exclusions — an exclusion declares coverage intent and does \
                 not narrow what the gate reads; narrow `paths` instead (Round 860)",
                self.scan_excluded_but_scanned.len()
            );
            for p in self.scan_excluded_but_scanned.iter().take(3) {
                let _ = writeln!(out, "    both scanned and excluded: {}", p);
            }
        }
        // Same non-vacuity discipline as the line above, one axis over: the
        // file counts say whether the axis read anything at all, and in ANY
        // language. Round 854 — it read only Rust, and a consumer whose
        // citations live in C++ got a whole-tree verdict from an empty set.
        let _ = writeln!(
            out,
            "exclusion integrity: {} citation(s) swallowed by an exclusion (Round 840); \
             read {} gate file(s), {} excluded file(s), any language (Round 854)",
            self.scan_swallowed_citations.len(),
            self.scan_gate_files,
            self.scan_excluded_files,
        );
        // Round 984 — printed under the coverage counts it decomposes, in both
        // states: "none absent" and "nobody asked" are different facts, and a
        // reader comparing this run against CI needs to know which they have.
        match &self.scan_read_record {
            mnemosyne_validate::code_refs::VcsRecordAxis::Measured {
                considered,
                absent,
                absent_extensions,
            } => {
                let _ = writeln!(
                    out,
                    "  record axis (advisory, Round 984): {} of {} read file(s) are \
                     absent from the record {} — a clone counts {}",
                    absent.len(),
                    considered,
                    mnemosyne_validate::code_refs::summarize_extensions(absent_extensions, 5),
                    considered - absent.len()
                );
            }
            mnemosyne_validate::code_refs::VcsRecordAxis::NotDetermined { reason } => {
                let _ = writeln!(
                    out,
                    "  record axis (advisory, Round 984): not determined — {reason}; \
                     the file counts above are this machine's"
                );
            }
        }
        // Round 866 — printed in all three states directly under the count it
        // qualifies, because the reader deciding whether to trust "0 swallowed"
        // is reading that line right now.
        match &self.scan_excluded_vcs {
            mnemosyne_validate::code_refs::VcsIgnoreAxis::Measured {
                considered,
                ignored,
                ignored_extensions,
            } => {
                let _ = writeln!(
                    out,
                    "  vcs axis (advisory, Round 866): {} of {} excluded file(s) are build \
                     output by this tree's own VCS {}{}",
                    ignored.len(),
                    considered,
                    mnemosyne_validate::code_refs::summarize_extensions(ignored_extensions, 5),
                    if ignored.is_empty() {
                        ""
                    } else {
                        " — the swallowed count above is developer-shaped"
                    }
                );
            }
            mnemosyne_validate::code_refs::VcsIgnoreAxis::NotDetermined { reason } => {
                let _ = writeln!(
                    out,
                    "  vcs axis (advisory, Round 866): not determined — {reason}"
                );
            }
        }
        // Round 867 — printed beside the count for the same reason, and printed
        // even at zero: this is the one axis in the family that makes citations
        // DISAPPEAR, so a run that skipped some must say how many and from where.
        if let Some(origin) = &self.scan_numbering_origin {
            match &origin.axis {
                mnemosyne_validate::code_refs::NumberingOriginAxis::Measured {
                    foreign_subtrees,
                } => {
                    let _ = writeln!(
                        out,
                        "  numbering origin (advisory, Round 867): {} foreign subtree(s) by this \
                         tree's own VCS — {} §-token(s) in {} of {} file(s) are NOT read as this \
                         store's {}",
                        foreign_subtrees.len(),
                        origin.citations_skipped,
                        origin.files_foreign,
                        origin.files_considered,
                        mnemosyne_validate::code_refs::summarize_extensions(
                            &origin.skipped_per_subtree,
                            5
                        ),
                    );
                }
                mnemosyne_validate::code_refs::NumberingOriginAxis::NotDetermined { reason } => {
                    let _ = writeln!(
                        out,
                        "  numbering origin (advisory, Round 867): not determined — {reason}; \
                         every citation stays this store's"
                    );
                }
            }
        }
        for e in &self.scan_swallowed_citations {
            let _ = writeln!(out, "  swallowed: {}", e);
        }
        let _ = writeln!(
            out,
            "publishable / audit divergence: entries={} ledger_rows={}",
            self.publishable_divergence, self.publishable_ledger_rows
        );
        for u in &self.publishable_unmatched {
            let _ = writeln!(out, "  {}", u);
        }
        let _ = writeln!(
            out,
            "census contemporaneity: {} (Round 982; reaches what this commit is \
             adding and what the tip commit added, and says so when it reaches \
             neither)",
            match &self.census_reach {
                CensusReach::NotDeclared =>
                    "off — this workspace declares no [census] report".to_string(),
                CensusReach::NothingRecorded => "no entry records a census yet".to_string(),
                CensusReach::Undecidable { reason } =>
                    format!("UNDECIDABLE — {reason}, so no entry was checked"),
                CensusReach::Measured {
                    recorded,
                    uncommitted,
                    landed_at_head,
                    out_of_reach,
                    rows_checked,
                } => format!(
                    "{recorded} entry(ies) record one, {uncommitted} uncommitted, \
                     {landed_at_head} landed at HEAD, {out_of_reach} older than \
                     this check walks, {rows_checked} row(s) checked against a report"
                ),
            }
        );
        for s in &self.census_stale {
            let _ = writeln!(out, "  {}", s);
        }
        let _ = writeln!(
            out,
            "ledger dating: {} (Round 983; a count inside an entry is pinned by \
             the round it is filed under, and only a configured \
             schema.entry_id_prefix demands that number)",
            match &self.entry_id_dating {
                EntryIdDating::NotDemanded =>
                    "OFF — this workspace configures no schema.entry_id_prefix, so no \
                     entry id has to carry a round number and every count in the \
                     ledger's prose is undated"
                        .to_string(),
                EntryIdDating::Demanded { dated, total } =>
                    format!("{dated} of {total} entry(ies) are dated by their own key"),
            }
        );
        let _ = writeln!(
            out,
            "verification records: {} (Round 1316; an entry that claims a run in \
             prose files it as data, checked on what this commit is adding and \
             what the tip commit added — frozen history is counted, never judged)",
            match &self.verification_record_reach {
                VerificationRecordReach::NotAdopted {
                    claiming,
                    recording,
                } => format!(
                    "off — the committed ledger files no verification run yet, so \
                     it has not adopted the record and nothing is judged \
                     ({claiming} entry(ies) claim a run, {recording} file one)"
                ),
                VerificationRecordReach::Undecidable { reason } =>
                    format!("UNDECIDABLE — {reason}, so no entry was checked"),
                VerificationRecordReach::Measured {
                    claiming,
                    recording,
                    uncommitted,
                    landed_at_head,
                    not_yet_binding,
                    out_of_reach,
                } => format!(
                    "{claiming} entry(ies) claim a run, {recording} file one, \
                     {uncommitted} uncommitted, {landed_at_head} landed at HEAD, \
                     {not_yet_binding} written before their arm had adopted it, \
                     {out_of_reach} older than this check walks"
                ),
            }
        );
        for u in &self.verification_unrecorded {
            let _ = writeln!(out, "  {}", u);
        }
        // Round 1341 — the inventory axes report what they hold AND what nothing
        // here asks. A count alone would let "0 delegated rows" and "delegated
        // rows nobody resolved" print the same line.
        let inventory = &self.inventory_axis_reach;
        let _ = writeln!(
            out,
            "inventory axes: {} entry(ies), {} carry a modality, {} a disposition \
             (implemented {} · delegated {} · out_of_scope {} · system_level {}) \
             (Round 1341)",
            inventory.entries,
            inventory.with_modality,
            inventory.with_disposition(),
            inventory.implemented,
            inventory.delegated,
            inventory.out_of_scope,
            inventory.system_level,
        );
        let _ = writeln!(
            out,
            "  arrival: {} — `to_doc`/`to_id` name a requirement in another \
             document and a store has no cross-workspace reference, so a \
             delegated row is RECORDED, NOT VERIFIED",
            if inventory.delegated == 0 {
                "no row delegates, so there is nothing to check yet".to_string()
            } else {
                format!(
                    "{} delegated row(s), 0 checked by anything here",
                    inventory.delegated
                )
            }
        );
        for delegation in inventory.delegations.iter().take(10) {
            let _ = writeln!(out, "    unchecked: {delegation}");
        }
        if inventory.delegations.len() > 10 {
            let _ = writeln!(out, "    and {} more", inventory.delegations.len() - 10);
        }
        if self.failed {
            let _ = writeln!(out, "FAILED:");
            for r in &self.failure_reasons {
                let _ = writeln!(out, "  - {}", r);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A workspace whose ledger lives BELOW the code it documents — the shape
    /// every external adopter has and this repo does not.
    ///
    /// Returns `(tempdir, toml_dir)`. The tree is:
    /// ```text
    /// <repo>/crates/alpha/src/lib.rs      <- the code the scan must find
    /// <repo>/docs/spec/mnemosyne.toml     <- [workspace] root = "../.."
    /// ```
    fn nested_ledger_workspace() -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let repo = tmp.path();
        let src = repo.join("crates/alpha/src");
        fs::create_dir_all(&src).expect("src");
        fs::write(src.join("lib.rs"), "// Round 835\npub fn f() {}\n").expect("lib.rs");
        // MIXED LANGUAGE by construction (Round 854). Every scan path in this
        // repo holds Rust only, which is why a Rust-only file universe was
        // invisible here and had to be reported from a C++ consumer's field.
        // Cites nothing: its job is to be a file the gate reads and a
        // Rust-shaped view of the workspace does not.
        fs::write(
            src.join("impl.cpp"),
            "// no citation here\nint g() { return 0; }\n",
        )
        .expect("impl.cpp");
        let toml_dir = repo.join("docs/spec");
        fs::create_dir_all(toml_dir.join(".atomic")).expect("toml dir");
        fs::write(
            toml_dir.join("mnemosyne.toml"),
            "[workspace]\nroot = \"../..\"\n\n\
             [atomic]\nsidecar_path = \"docs/spec/.atomic/store.json\"\n\n\
             [plugins.set_equality_validator]\npaths = [\"crates/*/src/\"]\n",
        )
        .expect("write config");
        fs::write(
            toml_dir.join(".atomic/store.json"),
            format!(
                "{{\"schema_version\":{},\"sections\":{{}}}}",
                mnemosyne_atomic::CURRENT_SCHEMA_VERSION
            ),
        )
        .expect("write store");
        (tmp, toml_dir)
    }

    /// Round 835 — the baseline gate resolves scan paths against `[workspace]
    /// root`, like every other path in the tool.
    ///
    /// Reported from the field, not found here: five enrolled workspaces of an
    /// external consumer were all rejected by `validate-workspace` on scan
    /// paths that `validate-code-refs` — the SAME binary, one command over —
    /// resolved correctly. This repo never saw it because its own config
    /// declares no `[workspace] root`, so the anchor and the code root are the
    /// same directory and the bug is invisible by construction. That is why the
    /// fixture below is a NESTED ledger: the defect only exists where the two
    /// differ, so a fixture where they agree would pass either way.
    #[test]
    fn scan_coverage_resolves_against_the_declared_root_not_the_anchor() {
        let (_tmp, toml_dir) = nested_ledger_workspace();
        let report = validate_workspace(&toml_dir).expect(
            "validate-workspace must resolve scan paths against [workspace] root; \
             a scan-coverage error here is the field-reported defect",
        );
        // NON-VACUITY: the axis actually saw the file. Without this the test
        // would also pass against a gate that scanned nothing and said nothing,
        // which is the failure mode the Round 783 check exists to prevent.
        assert_eq!(
            report.scan_considered, 1,
            "the scan found no Rust source under the declared root — the axis is \
             empty, so its silence proves nothing"
        );
        assert_eq!(report.scan_scanned, 1, "the file was found but not scanned");
        assert!(
            report.scan_unscanned.is_empty(),
            "unscanned: {:?}",
            report.scan_unscanned
        );
    }

    /// A workspace that HAS the dating guarantee and one that never could must
    /// not print the same clean (Round 983).
    ///
    /// The counts are read from a fixture whose store deliberately holds one
    /// entry the gate would reject today — frozen history from before it — so
    /// `dated` is not the same number as `total` and a rendering that printed
    /// the entry count twice would pass.
    #[test]
    fn ledger_dating_is_reported_in_both_states() {
        fn workspace(prefix: &str) -> tempfile::TempDir {
            let tmp = tempfile::TempDir::new().expect("tempdir");
            let ws = tmp.path();
            fs::create_dir_all(ws.join("docs/.atomic")).expect("atomic dir");
            fs::write(
                ws.join("mnemosyne.toml"),
                format!("[workspace]\n[schema]\nentry_id_prefix = \"{prefix}\"\n"),
            )
            .expect("config");
            fs::write(
                ws.join("docs/.atomic/workspace.atomic.json"),
                serde_json::json!({
                    "schema_version": mnemosyne_atomic::CURRENT_SCHEMA_VERSION,
                    "sections": {},
                    "changelog_entries": {
                        "Round 900": {"decision_summary": "dated"},
                        "Round misc": {"decision_summary": "frozen history, undated"},
                    },
                })
                .to_string(),
            )
            .expect("store");
            tmp
        }

        let demanded = workspace("Round ");
        let report = validate_workspace(demanded.path()).expect("validate");
        assert_eq!(
            report.entry_id_dating,
            EntryIdDating::Demanded { dated: 1, total: 2 },
            "the count must come from the projection's resolver, not from the \
             entry count: an id with no number is not dated"
        );
        let demanded_line = report
            .render_plain()
            .lines()
            .find(|l| l.starts_with("ledger dating:"))
            .expect("the report says nothing about dating")
            .to_string();

        let off = workspace("");
        let report = validate_workspace(off.path()).expect("validate");
        assert_eq!(report.entry_id_dating, EntryIdDating::NotDemanded);
        let off_line = report
            .render_plain()
            .lines()
            .find(|l| l.starts_with("ledger dating:"))
            .expect("the report says nothing about dating")
            .to_string();

        assert_ne!(
            demanded_line, off_line,
            "a workspace with the dating guarantee and one that never could say \
             the same thing, which is the silence Round 976 left"
        );
        assert!(
            off_line.contains("OFF"),
            "the off state does not name itself: {off_line}"
        );
    }

    /// THE PRINTED FILE COUNTS SAY HOW MUCH OF THEMSELVES A CLONE WOULD HAVE
    /// (Round 984).
    ///
    /// The fixture makes one of the two read files UNTRACKED, because a tree
    /// where everything is tracked reports zero absent and would pass against an
    /// axis that answered zero unconditionally — which is the shape of the
    /// defect, not the shape of a clean tree.
    #[test]
    fn the_read_set_says_how_much_of_it_the_record_holds() {
        let (tmp, toml_dir) = nested_ledger_workspace();
        let repo = tmp.path();
        let out = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(repo)
            .output()
            .expect("git must be runnable to test the record axis");
        assert!(out.status.success());
        // The fixture's own sources, one committed and one never added.
        let out = std::process::Command::new("git")
            .args(["add", "crates/alpha/src/lib.rs"])
            .current_dir(repo)
            .output()
            .expect("git add");
        assert!(out.status.success());
        // AN UNTRACKED FILE THE WALK SKIPS, inside the directory the query
        // covers. Without it this test also passes against a query that never
        // intersects its answer with the caller's set — measured: deleting the
        // intersection left every test green until this file existed. `target`
        // is skipped by the walk and is not ignored in this fixture, so git
        // reports it and the axis must not.
        fs::create_dir_all(repo.join("crates/alpha/src/target")).expect("target dir");
        fs::write(repo.join("crates/alpha/src/target/junk.rs"), "// built\n").expect("junk");

        let report = validate_workspace(&toml_dir).expect("validate-workspace");
        let mnemosyne_validate::code_refs::VcsRecordAxis::Measured {
            considered, absent, ..
        } = &report.scan_read_record
        else {
            panic!(
                "a git workspace must be measurable: {:?}",
                report.scan_read_record
            );
        };
        assert_eq!(
            *considered, 2,
            "the axis must be asked about the set the gate READ, not some other set"
        );
        assert_eq!(
            absent.len(),
            1,
            "the untracked source is not reported as absent from the record, so              the printed count cannot be decomposed: {absent:?}"
        );
        assert!(absent[0].ends_with("impl.cpp"), "wrong file: {absent:?}");

        let line = report
            .render_plain()
            .lines()
            .find(|l| l.contains("record axis"))
            .expect("the report says nothing about the record axis")
            .to_string();
        assert!(
            line.contains("1 of 2") && line.contains("a clone counts 1"),
            "the line does not decompose the count it qualifies: {line}"
        );
    }

    /// Round 866 — `validate-workspace` asks the VCS about the EXCLUDED set.
    ///
    /// The wiring is the thing under test, not the axis: passing
    /// `scanned_files` here instead of `excluded_files` compiles, prints a
    /// plausible line, and answers the wrong question. This workspace cannot
    /// catch that on its own — our excluded set holds zero build output, so both
    /// wirings print zero — which is why the fixture makes the two sets differ in
    /// SIZE as well as in content.
    #[test]
    fn the_excluded_set_axis_reports_the_excluded_set_not_the_read_set() {
        let (tmp, toml_dir) = nested_ledger_workspace();
        let repo = tmp.path();
        let out = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(repo)
            .output()
            .expect("git must be runnable to test the VCS axis");
        assert!(out.status.success());
        fs::write(repo.join(".gitignore"), "*.gen\n").expect("gitignore");
        let tests = repo.join("crates/alpha/tests");
        fs::create_dir_all(&tests).expect("tests dir");
        // Three files, so the excluded set (3) can never be mistaken for the
        // read set (2) by its count alone.
        fs::write(tests.join("a.rs"), "// Round 835\n").expect("a.rs");
        fs::write(tests.join("b.rs"), "// Round 835\n").expect("b.rs");
        fs::write(tests.join("out.gen"), "// Round 835\n").expect("out.gen");
        fs::write(
            toml_dir.join("mnemosyne.toml"),
            "[workspace]\nroot = \"../..\"\n\n\
             [atomic]\nsidecar_path = \"docs/spec/.atomic/store.json\"\n\n\
             [plugins.set_equality_validator]\npaths = [\"crates/*/src/\"]\n\
             scan_exclusions = [\"crates/*/tests/\"]\n",
        )
        .expect("write config");

        let report = validate_workspace(&toml_dir).expect("validate-workspace");
        assert_eq!(
            (report.scan_gate_files, report.scan_excluded_files),
            (2, 3),
            "the fixture must make the two sets differ in size, or the wiring is \
             untested"
        );
        let mnemosyne_validate::code_refs::VcsIgnoreAxis::Measured {
            considered,
            ignored,
            ..
        } = &report.scan_excluded_vcs
        else {
            panic!(
                "a git workspace must be measurable: {:?}",
                report.scan_excluded_vcs
            );
        };
        assert_eq!(
            (*considered, ignored.as_slice()),
            (3, [repo.join("crates/alpha/tests/out.gen")].as_slice()),
            "the axis must report the EXCLUDED set — the set the swallowed \
             verdict above it is read out of"
        );
    }

    /// Round 835 — the baseline gate and the citation gate agree on the root.
    ///
    /// This is the comparison the consumer had to make BY HAND to diagnose the
    /// defect: run the two subcommands and notice they disagree about the same
    /// configured paths. Encoding it means any future divergence in how the two
    /// resolve a root fails here, rather than in someone else's CI.
    #[test]
    fn the_baseline_gate_and_the_citation_gate_scan_the_same_files() {
        let (_tmp, toml_dir) = nested_ledger_workspace();
        let loaded = mnemosyne_config::discover_config(&toml_dir)
            .expect("discover")
            .expect("config present");
        let paths = loaded
            .config
            .plugins
            .as_ref()
            .and_then(|p| p.set_equality_validator.as_ref())
            .map(|c| c.paths.clone())
            .expect("the fixture configures scan paths");

        // What the CITATION gate walks, through its own resolved root.
        let citation_files =
            mnemosyne_validate::code_refs::walk_paths(&loaded.workspace_root, &paths)
                .expect("citation-gate walk");
        // What the BASELINE gate counts.
        let report = validate_workspace(&toml_dir).expect("baseline gate");

        assert!(
            !citation_files.is_empty(),
            "the citation gate walked nothing — the comparison below would be \
             between two zeroes"
        );
        // Round 854 — the comparison is against the count of files the baseline
        // gate READS, not its Rust-source count. Those two were the same number
        // for as long as the fixture was all-Rust, so this assertion held
        // vacuously while the coverage struct filtered the citation gate's own
        // universe down to `.rs`. The line below is what makes it load-bearing.
        assert!(
            citation_files
                .iter()
                .any(|p| p.extension().is_some_and(|e| e != "rs")),
            "the walk found no non-Rust file — the equality below cannot tell a \
             language-agnostic universe from a Rust-only one: {citation_files:?}"
        );
        assert_eq!(
            report.scan_gate_files,
            citation_files.len(),
            "the two gates disagree about which files the SAME configured paths \
             cover — the exact symptom the field report diagnosed by running \
             both commands"
        );
    }

    /// Round 840 — an exclusion that removes the ONLY copy of a citation is a
    /// gate giving away coverage while reporting clean.
    ///
    /// Reported from the field. The external spec consumer followed our own
    /// four-line exclusion advice, checked the trees by hand BEFORE declaring
    /// them, and found 55 hand-authored citations the exclusions would have
    /// silently un-gated. The advice produced exit 0 and would have cost real
    /// coverage; nothing in the tool could tell the difference.
    ///
    /// Both directions are asserted in one test on ONE fixture, because the
    /// distinction is the whole design: a citation ALSO present in a scanned
    /// file loses nothing when a copy is excluded (their honest codegen-output
    /// case, which must stay silent), and a citation present only in an excluded
    /// tree is gone (their wire case, which must be loud). A detector that fired
    /// on either alone would be useless in the opposite direction.
    #[test]
    fn an_exclusion_that_swallows_the_only_copy_of_a_citation_fails() {
        let (tmp, toml_dir) = nested_ledger_workspace();
        let repo = tmp.path();
        // The store must actually HOLD the cited sections: the detector is
        // scoped to this ledger's own section space, so a citation of some other
        // ledger's namespace is not this one's coverage to lose. Found by
        // running the unscoped first version against a real consumer, where it
        // named fifteen foreign citations on a correctly configured workspace.
        fs::write(
            toml_dir.join(".atomic/store.json"),
            format!(
                "{{\"schema_version\":{},\"sections\":{{\"1.1\":{{}},\"9.9\":{{}}}}}}",
                mnemosyne_atomic::CURRENT_SCHEMA_VERSION
            ),
        )
        .expect("store with the cited sections");
        let excluded = repo.join("crates/generated/src");
        fs::create_dir_all(&excluded).expect("excluded dir");
        // Cited in a SCANNED file too — excluding this copy loses nothing.
        fs::write(
            repo.join("crates/alpha/src/lib.rs"),
            "// Round 835\n// see §1.1\npub fn f() {}\n",
        )
        .expect("scanned source");
        // The `4.4` citation in the fixture below is cited ONLY here and this
        // store does not hold it — a foreign
        // ledger's citation, which this workspace never gated and cannot lose.
        // It stays in the fixture for every phase below, so the scoping filter
        // is load-bearing rather than incidentally satisfied.
        fs::write(
            excluded.join("out.rs"),
            "// generated — see §1.1 and §4.4\npub fn g() {}\n",
        )
        .expect("excluded copy");
        let config = |exclusions: &str| {
            format!(
                "[workspace]\nroot = \"../..\"\n\n\
                 [atomic]\nsidecar_path = \"docs/spec/.atomic/store.json\"\n\n\
                 [plugins.set_equality_validator]\npaths = [\"crates/alpha/src/\"]\n\
                 scan_exclusions = [{exclusions}]\n"
            )
        };
        fs::write(
            toml_dir.join("mnemosyne.toml"),
            config("\"crates/generated/\""),
        )
        .expect("config");

        // A DUPLICATED citation is silent — this is the honest-exclusion case,
        // and asserting it first means the failure below cannot be satisfied by
        // a detector that simply flags every excluded tree.
        let report = validate_workspace(&toml_dir).expect("a duplicated citation is no loss");
        assert!(
            report.scan_swallowed_citations.is_empty(),
            "an excluded copy of a citation the gate still reads is not a loss: {:?}",
            report.scan_swallowed_citations
        );

        // A citation-shaped token in CODE is not a citation. The detector
        // inherits `comment_only` from the gate, and one that saw more than the
        // gate reads would report losses that were never coverage — the Round
        // 820 finding, where counting full text turned one real case into ten.
        fs::write(
            excluded.join("out.rs"),
            "// generated — see §1.1 and §4.4\npub fn g() -> &'static str { \"§7.7\" }\n",
        )
        .expect("excluded source with a code-position token");
        let report = validate_workspace(&toml_dir).expect("report still builds");
        assert!(
            report.scan_swallowed_citations.is_empty(),
            "a citation-shaped token in CODE is not a citation the gate reads: {:?}",
            report.scan_swallowed_citations
        );

        // Now the SAME excluded file is the only place `9.9` is cited.
        fs::write(
            excluded.join("out.rs"),
            "// generated — see §1.1 and §4.4 and §9.9\npub fn g() {}\n",
        )
        .expect("excluded source with a unique citation");
        let report = validate_workspace(&toml_dir).expect("report still builds");
        assert_eq!(
            report.scan_swallowed_citations.len(),
            1,
            "expected exactly the unique citation, got {:?}",
            report.scan_swallowed_citations
        );
        let msg = &report.scan_swallowed_citations[0];
        assert!(
            msg.contains("9.9"),
            "the message must name the citation: {msg}"
        );
        assert!(
            msg.contains("out.rs"),
            "the message must name a file to start from: {msg}"
        );
        assert!(
            report.failed,
            "a swallowed citation must FAIL the gate, like its Round 783 sibling"
        );
    }

    /// Round 854 — the reachability axis reads every language the gate reads.
    ///
    /// Reported from the field, and it is the Round 840 detector answering a
    /// question about the whole tree from a Rust-only universe. `scan_coverage`
    /// filtered its scanned AND excluded sets to `.rs`, so for a consumer whose
    /// citations live in C++ the "still seen" side was empty: seven sections
    /// cited and bound in scanned C++ were reported as reachable only from an
    /// excluded tree. The cost was real — the consumer dropped the citation from
    /// its codegen templates to get the gate green.
    ///
    /// Both error directions come from that ONE filter, and both are asserted
    /// here because a fix verified in one direction is half a fix:
    ///
    /// - FALSE POSITIVE — cited in scanned C++ and in an excluded Rust copy:
    ///   the gate still reads it, so nothing was lost and the axis must be
    ///   silent. Before the fix this was the loud case.
    /// - FALSE NEGATIVE — cited ONLY in an excluded C++ file: this is the exact
    ///   coverage loss Round 840 exists to catch, and before the fix the axis
    ///   could not see the file at all. This one is worse: a swallowed citation
    ///   reads as clean.
    ///
    /// This repo's own fixtures could not have found it — every scan path here
    /// holds Rust only, so the filter is invisible by construction. Hence a
    /// MIXED-LANGUAGE fixture: the `.cpp` files are the test.
    #[test]
    fn the_reachability_axis_reads_every_language_the_gate_reads() {
        let (tmp, toml_dir) = nested_ledger_workspace();
        let repo = tmp.path();
        // The detector is scoped to this ledger's own section space, so the
        // store must hold every id the fixture cites.
        fs::write(
            toml_dir.join(".atomic/store.json"),
            format!(
                "{{\"schema_version\":{},\"sections\":\
                 {{\"1.1\":{{}},\"2.2\":{{}},\"8.8\":{{}}}}}}",
                mnemosyne_atomic::CURRENT_SCHEMA_VERSION
            ),
        )
        .expect("store with the cited sections");
        let excluded = repo.join("crates/generated/src");
        fs::create_dir_all(&excluded).expect("excluded dir");
        // SCANNED Rust — the control: `1.1` is cited here and in the excluded
        // tree, and stayed silent before this round too. Its silence separates
        // "the fix works" from "the detector went quiet".
        fs::write(
            repo.join("crates/alpha/src/lib.rs"),
            "// Round 835\n// see §1.1\npub fn f() {}\n",
        )
        .expect("scanned rust source");
        // SCANNED C++ — the false positive. The gate reads this file; the
        // reachability axis did not.
        fs::write(
            repo.join("crates/alpha/src/impl.cpp"),
            "// see §2.2\nint g() { return 0; }\n",
        )
        .expect("scanned cpp source");
        // EXCLUDED Rust — an honest copy of two citations the gate still reads.
        fs::write(
            excluded.join("out.rs"),
            "// generated — see §1.1 and §2.2\npub fn g() {}\n",
        )
        .expect("excluded rust copy");
        // EXCLUDED C++ — the false negative. `8.8` is cited nowhere else.
        fs::write(
            excluded.join("gen.cpp"),
            "// generated — see §8.8\nint h() { return 0; }\n",
        )
        .expect("excluded cpp source");
        fs::write(
            toml_dir.join("mnemosyne.toml"),
            "[workspace]\nroot = \"../..\"\n\n\
             [atomic]\nsidecar_path = \"docs/spec/.atomic/store.json\"\n\n\
             [plugins.set_equality_validator]\npaths = [\"crates/alpha/src/\"]\n\
             scan_exclusions = [\"crates/generated/\"]\n",
        )
        .expect("config");

        let report = validate_workspace(&toml_dir).expect("report builds");
        // NON-VACUITY on the axis itself: it read the C++ files. Without these
        // two counts the assertions below would also pass against an axis that
        // read one Rust file on each side and said the right thing by luck.
        assert_eq!(
            report.scan_gate_files, 2,
            "the axis must read both scanned files (lib.rs + impl.cpp), not the \
             Rust one only"
        );
        assert_eq!(
            report.scan_excluded_files, 2,
            "the axis must read both excluded files (out.rs + gen.cpp)"
        );
        let swallowed = &report.scan_swallowed_citations;
        assert_eq!(
            swallowed.len(),
            1,
            "expected exactly the citation that is cited nowhere the gate reads, \
             got {swallowed:?}"
        );
        assert!(
            swallowed[0].contains("8.8"),
            "the only swallowed citation is the one cited solely in an excluded \
             C++ file: {swallowed:?}"
        );
        assert!(
            !swallowed.iter().any(|s| s.contains("2.2")),
            "`2.2` is cited in a SCANNED C++ file — the gate reads it, so the \
             excluded copy costs nothing: {swallowed:?}"
        );
    }

    /// Round 854 — an exclusion that removes only non-Rust files is not stale.
    ///
    /// The same `.rs` filter, third symptom: `stale_exclusions` reported an
    /// exclusion as matching nothing whenever it matched nothing in RUST, and a
    /// stale exclusion is a REJECT. So a C++ consumer excluding a C++ tree was
    /// told to delete the declaration that was doing the work.
    #[test]
    fn an_exclusion_matching_only_non_rust_files_is_not_stale() {
        let (tmp, toml_dir) = nested_ledger_workspace();
        let repo = tmp.path();
        let cppgen = repo.join("crates/cppgen");
        fs::create_dir_all(&cppgen).expect("cppgen dir");
        fs::write(
            cppgen.join("x.cpp"),
            "// generated\nint x() { return 0; }\n",
        )
        .expect("cpp file");
        fs::write(
            toml_dir.join("mnemosyne.toml"),
            "[workspace]\nroot = \"../..\"\n\n\
             [atomic]\nsidecar_path = \"docs/spec/.atomic/store.json\"\n\n\
             [plugins.set_equality_validator]\npaths = [\"crates/alpha/src/\"]\n\
             scan_exclusions = [\"crates/cppgen/\"]\n",
        )
        .expect("config");

        let report = validate_workspace(&toml_dir).expect("report builds");
        assert!(
            report.scan_stale_exclusions.is_empty(),
            "the exclusion matches a real tree — it is stale only under a \
             Rust-only view of the workspace: {:?}",
            report.scan_stale_exclusions
        );
        assert!(
            !report.failed,
            "a live exclusion must not fail the gate: {:?}",
            report.failure_reasons
        );
    }

    /// Round 835 — the failure names the root AND where it came from.
    ///
    /// Read cold, `configured scan paths resolve to nothing under <dir>` accuses
    /// the reader's `paths`, and the obvious repair is to edit correct entries.
    /// The clause under test is what makes the message self-diagnosing.
    #[test]
    fn a_scan_coverage_failure_names_the_root_and_its_provenance() {
        let (_tmp, toml_dir) = nested_ledger_workspace();
        // A path that exists under the ANCHOR but not under the declared root,
        // so the failure is reached with the fix in place.
        fs::write(
            toml_dir.join("mnemosyne.toml"),
            "[workspace]\nroot = \"../..\"\n\n\
             [atomic]\nsidecar_path = \"docs/spec/.atomic/store.json\"\n\n\
             [plugins.set_equality_validator]\npaths = [\"no/such/tree/\"]\n",
        )
        .expect("rewrite config");
        let err = validate_workspace(&toml_dir).expect_err("an empty scan set must fail");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("[workspace] root = \"../..\""),
            "the failure must name the declaration that chose the root: {msg}"
        );
        assert!(
            msg.contains("mnemosyne.toml"),
            "the failure must name the file that declared it: {msg}"
        );
    }
}
