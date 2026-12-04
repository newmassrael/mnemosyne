//! Read-only query ops. Each function loads the atomic store (the SSOT) and
//! returns structured data without printing — the CLI bin formats for stdout,
//! the MCP server serializes to JSON.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{anyhow, Result};
use mnemosyne_atomic::AtomicStore;
use mnemosyne_config::{discover_config, LoadedConfig};
use mnemosyne_query::{
    build_envelope, changelog_entries_for_section, list_changelog as list_changelog_inner,
    query_term as query_term_inner, related_sections_with_atomic, section_by_id,
    ChangelogEntryView, ChangelogLedgerView, QueryEnvelope, RelatedSections, SectionView, TermHit,
    TermMode, TermQuery, TermScope,
};
use serde::Serialize;

use crate::{load_atomic_store, OpError};

#[derive(Debug, Clone, Copy)]
pub enum QuerySectionMode {
    Brief,
    WithRelated,
    Envelope,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ListSectionsReport {
    pub section_ids: Vec<String>,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct InventoryEntryView {
    pub id: String,
    pub status: &'static str,
    pub section_ref: Option<String>,
    pub source: Option<String>,
    pub reason: Option<String>,
    /// How the requirement is stated (Round 1321).
    pub modality: Option<mnemosyne_core::RequirementModality>,
    /// Where the requirement is satisfied (Round 1321).
    pub disposition: Option<mnemosyne_core::InventoryDisposition>,
}

impl InventoryEntryView {
    /// THE ONE PROJECTION of a stored entry, read by the list, the single
    /// lookup, the CLI and the MCP surface alike — so no reader can show a field
    /// another reader drops.
    fn of(id: &str, entry: &mnemosyne_atomic::InventoryEntry) -> Self {
        InventoryEntryView {
            id: id.to_string(),
            status: entry.status.as_str(),
            section_ref: entry.section_ref.as_ref().map(ToString::to_string),
            source: entry.source.clone(),
            reason: entry.reason.clone(),
            modality: entry.modality.clone(),
            disposition: entry.disposition.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum QuerySectionPayload {
    Brief(SectionView),
    WithRelated {
        section: SectionView,
        related: RelatedSections,
        changelog: Vec<ChangelogEntryView>,
    },
    Envelope(QueryEnvelope),
}

#[derive(Debug, Clone)]
pub struct QueryTermInput {
    pub pattern: String,
    pub regex: bool,
    pub case_insensitive: bool,
    pub scope: Option<String>,
    pub fields: Vec<String>,
}

/// Load the config + the atomic store (the SSOT). Lives in the lib so MCP
/// can call it without spawning the bin.
pub fn load_workspace(anchor: &Path) -> Result<(LoadedConfig, AtomicStore)> {
    let loaded = discover_config(anchor)
        .map_err(|e| anyhow!("mnemosyne.toml load failed: {}", e))?
        .ok_or_else(|| anyhow!("mnemosyne.toml not found in {}", anchor.display()))?;
    let atomic_store = load_atomic_store(anchor, None)?;
    Ok((loaded, atomic_store))
}

/// Atomic-store section ids (the canonical visible set). Returned in
/// BTreeSet order.
pub fn list_sections(workspace_root: &Path) -> Result<ListSectionsReport, OpError> {
    let (_, atomic_store) = load_workspace(workspace_root).map_err(OpError::from)?;
    let set = atomic_store.atomic_section_id_set();
    let total = set.len();
    Ok(ListSectionsReport {
        section_ids: set.into_iter().collect(),
        total,
    })
}

/// Look up a single section. `mode` controls how much neighborhood data
/// to include; the returned payload is JSON-ready.
pub fn query_section(
    workspace_root: &Path,
    section_id: &str,
    mode: QuerySectionMode,
) -> Result<QuerySectionPayload, OpError> {
    let (_, atomic_store) = load_workspace(workspace_root).map_err(OpError::from)?;
    let id = mnemosyne_core::strip_section_marker(section_id);
    match mode {
        QuerySectionMode::Brief => {
            let view = section_by_id(&atomic_store, id)
                .ok_or_else(|| OpError::Other(format!("section_id `{}` not found in store", id)))?;
            Ok(QuerySectionPayload::Brief(view))
        }
        QuerySectionMode::WithRelated => {
            let view = section_by_id(&atomic_store, id)
                .ok_or_else(|| OpError::Other(format!("section_id `{}` not found in store", id)))?;
            let related = related_sections_with_atomic(&atomic_store, id);
            let changelog = changelog_entries_for_section(&atomic_store, id);
            Ok(QuerySectionPayload::WithRelated {
                section: view,
                related,
                changelog,
            })
        }
        QuerySectionMode::Envelope => {
            let envelope = build_envelope(&atomic_store, id)
                .ok_or_else(|| OpError::Other(format!("section_id `{}` not found in store", id)))?;
            Ok(QuerySectionPayload::Envelope(envelope))
        }
    }
}

/// The changelog ledger in round-number order, oldest first (R467 exposure
/// of the R410 read model). The session-load "what are the latest rounds"
/// read — `limit` keeps only the newest n entries while the returned
/// `total` stays the full ledger count (no-silent-caps, R470).
pub fn list_changelog(
    workspace_root: &Path,
    limit: Option<usize>,
) -> Result<ChangelogLedgerView, OpError> {
    let atomic_store = load_atomic_store(workspace_root, None)?;
    Ok(list_changelog_inner(&atomic_store, limit))
}

/// Resolve ONE `Round NNN` citation to its changelog entry (Round 638, DEBT-E)
/// — the `query_inventory` twin the decision SSOT never had, and the machine
/// answer to "does this round exist?" that citation hygiene must call instead
/// of hand-matching strings.
///
/// An EXACT key wins outright: a legacy key that carries a disambiguating
/// suffix, and a pending entry's content id (Round 1349), each resolve to
/// themselves. Otherwise the citation is normalized
/// ([`mnemosyne_validate::code_refs::normalize_entry_citation`]) and matched
/// against the name every entry answers to
/// ([`mnemosyne_validate::code_refs::entry_citation_name`]): `<prefix><seq>`
/// for a sequenced entry, the normalized key for a legacy label. A seq is unique
/// (the sequencer stamps from the high water, and validate-workspace refuses a
/// duplicate), so `Round N` names one entry through it.
///
/// FAILS LOUD on ambiguity rather than picking one: `Round 311` when only
/// sub-round labels `Round 311a` and `Round 311aa` exist is not a verified
/// citation, and a silently-arbitrary entry is the class of answer this round
/// exists to kill.
pub fn query_changelog_entry(
    workspace_root: &Path,
    cited: &str,
) -> Result<ChangelogEntryView, OpError> {
    let store = load_atomic_store(workspace_root, None)?;
    let prefix = crate::workspace_entry_id_prefix(workspace_root)?;
    resolve_changelog_citation(&store, &prefix, cited)
}

/// The resolver [`query_changelog_entry`] runs, on a store already loaded.
pub fn resolve_changelog_citation(
    store: &mnemosyne_atomic::AtomicStore,
    prefix: &str,
    cited: &str,
) -> Result<ChangelogEntryView, OpError> {
    if let Some(view) = mnemosyne_query::changelog_entry(store, cited) {
        return Ok(view);
    }
    let want = mnemosyne_validate::code_refs::normalize_entry_citation(prefix, cited).ok_or_else(
        || {
            OpError::Other(format!(
                "`{}` is neither an entry id in the store nor a `{}<number>` citation — this names a round, e.g. `{}625`",
                cited, prefix, prefix
            ))
        },
    )?;
    let hits: Vec<&String> = store
        .changelog_entries
        .iter()
        .filter(|(k, e)| {
            mnemosyne_validate::code_refs::entry_citation_name(prefix, k, e.seq).as_deref()
                == Some(want.as_str())
        })
        .map(|(k, _)| k)
        .collect();
    match hits.as_slice() {
        [] => Err(OpError::Other(format!(
            "`{}` is not in the atomic store — the ledger is the decision SSOT, so an absent round is a HALLUCINATED citation: do not write it. (Rounds predating the ledger's first entry are off-main and equally unwritable; an entry not yet sequenced is cited by its content id.)",
            want
        ))),
        [only] => Ok(mnemosyne_query::changelog_entry(store, only)
            .expect("key came from this store's own map")),
        many => Err(OpError::Other(format!(
            "`{}` is AMBIGUOUS — it resolves to {} entries ({}). Cite the exact key.",
            want,
            many.len(),
            many.iter()
                .map(|k| format!("`{}`", k))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Literal/regex search across atomic Section + ChangelogEntry +
/// Inventory text fields (R292).
pub fn query_term(workspace_root: &Path, input: &QueryTermInput) -> Result<Vec<TermHit>, OpError> {
    let atomic_store = load_atomic_store(workspace_root, None)?;
    let scope = match input.scope.as_deref().unwrap_or("all") {
        "all" => TermScope::All,
        "sections" => TermScope::Sections,
        "changelog" | "changelog-entries" => TermScope::ChangelogEntries,
        "inventory" => TermScope::Inventory,
        other => {
            return Err(OpError::Other(format!(
                "scope must be one of all|sections|changelog|inventory (got `{}`)",
                other
            )))
        }
    };
    let field_filter = if input.fields.is_empty() {
        None
    } else {
        Some(input.fields.iter().cloned().collect::<BTreeSet<_>>())
    };
    let q = TermQuery {
        pattern: input.pattern.clone(),
        mode: if input.regex {
            TermMode::Regex
        } else {
            TermMode::Literal
        },
        case_insensitive: input.case_insensitive,
        scope,
        field_filter,
    };
    query_term_inner(&atomic_store, &q).map_err(|e| OpError::Other(format!("{}", e)))
}

/// All inventory entries from the atomic store (R273).
pub fn list_inventory(workspace_root: &Path) -> Result<Vec<InventoryEntryView>, OpError> {
    let store = load_atomic_store(workspace_root, None)?;
    Ok(store
        .inventory_entries
        .iter()
        .map(|(id, e)| InventoryEntryView::of(id, e))
        .collect())
}

/// Single inventory entry lookup.
pub fn query_inventory(
    workspace_root: &Path,
    inventory_id: &str,
) -> Result<InventoryEntryView, OpError> {
    let store = load_atomic_store(workspace_root, None)?;
    let entry = store.inventory(inventory_id).ok_or_else(|| {
        OpError::Other(format!(
            "inventory_id `{}` not present in atomic store",
            inventory_id
        ))
    })?;
    Ok(InventoryEntryView::of(inventory_id, entry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemosyne_atomic::AtomicChangelogEntry;

    fn entry(summary: &str, seq: Option<u64>) -> AtomicChangelogEntry {
        AtomicChangelogEntry {
            seq,
            decision_summary: Some(summary.into()),
            ..Default::default()
        }
    }

    fn resolved(store: &AtomicStore, cited: &str) -> Result<String, String> {
        resolve_changelog_citation(store, "Round ", cited)
            .map(|v| v.atomic_decision_summary.unwrap_or_default())
            .map_err(|e| e.to_string())
    }

    /// Round 1349 — one resolver over all three positions: a `Round N` names a
    /// seq whatever the key; an exact key (a content id, a legacy label) names
    /// itself; a round only labels share is ambiguous, as it was before.
    #[test]
    fn a_citation_resolves_through_the_seq_or_the_exact_key() {
        let mut store = AtomicStore::new();
        for (k, e) in [
            (
                "Round 293 — a titled key",
                entry("migrated titled", Some(293)),
            ),
            ("Round 568", entry("migrated bare", Some(568))),
            (
                "E-00000000000000aa",
                entry("stamped content id", Some(1349)),
            ),
            ("E-00000000000000bb", entry("pending content id", None)),
            ("Round 311a", entry("label a", None)),
            ("Round 311aa", entry("label aa", None)),
        ] {
            store.changelog_entries.insert(k.to_string(), e);
        }
        assert_eq!(resolved(&store, "Round 293").unwrap(), "migrated titled");
        assert_eq!(resolved(&store, "Round 568").unwrap(), "migrated bare");
        assert_eq!(
            resolved(&store, "Round 1349").unwrap(),
            "stamped content id"
        );
        assert_eq!(
            resolved(&store, "E-00000000000000aa").unwrap(),
            "stamped content id"
        );
        assert_eq!(
            resolved(&store, "E-00000000000000bb").unwrap(),
            "pending content id"
        );
        assert_eq!(resolved(&store, "Round 311aa").unwrap(), "label aa");
        assert!(resolved(&store, "Round 311")
            .unwrap_err()
            .contains("AMBIGUOUS"));
        assert!(resolved(&store, "Round 1350")
            .unwrap_err()
            .contains("HALLUCINATED"));
    }
}
