//! Round 1349 — a ledger entry's IDENTITY and its ORDER are two facts.
//!
//! Until this round one string carried both: an entry was keyed by its round
//! (`Round <n>`), so the key said who the entry is AND where it stands. That made
//! the number a precondition of the entry's existence, and an adopter that lands
//! work through a queue (watching-zenoh) paid for it on every item: the number had
//! to be taken on the candidate tree, after the merge, by a step that read the whole
//! store — one serialisation point per landing.
//!
//! The two facts now have two homes:
//!
//! - **Identity** is the map key. A new entry's key is a CONTENT ID the append
//!   primitive derives from the entry's audit half ([`derive_entry_id`]), so it is
//!   known at author time, it lands inside the author's own commit, and two branches
//!   that each append an entry add two keys a key-by-key merge unions without a
//!   collision. Before landing, a citation uses that id.
//! - **Order** is [`AtomicChangelogEntry::seq`], the round number. The sequencer
//!   (a queue's integrator, or a repository's committer when it has none) stamps it
//!   with [`sequence_changelog_entries`], an O(landed) step that runs no validation.
//!   `Round N` citations resolve through it. It is metadata written once: the body is
//!   frozen at commit, and the seq is frozen from the moment it is written.
//!
//! Number-at-read (deriving the order from git history) was rejected: the store must
//! describe itself without git.
//!
//! # The three positions an entry can hold
//!
//! Frozen history is not rewritten, so the keys entries were filed under before this
//! round stay their keys. The v49→v50 migration ([`migrate_seq_from_legacy_keys`])
//! gives every key of the form `Round N` or `Round N <title>` the seq `N`. A key
//! that carries a sub-round suffix after its digits (`311y538`, `121h-pre`, `52.1`)
//! shares its number with siblings, so no unique seq can be its number: it
//! stays a LABEL, cited by its own key and ordered by it, exactly as before. Hence
//! [`LedgerPosition`]: sequenced, labelled, or pending (a content id not yet
//! stamped).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use crate::{
    AtomicChangelogEntry, AtomicMutateError, AtomicStore, PopulationCensus, VerificationRun,
};

/// What every content id opens with. A legacy key opens with [`LEGACY_ROUND_PREFIX`],
/// so the two can never be confused, and a hex digest that happens to start with a
/// digit can never read as a round number.
pub const CONTENT_ID_PREFIX: &str = "E-";

/// How many hex digits of the digest a content id keeps (64 bits).
const CONTENT_ID_HEX: usize = 16;

/// The prefix every key filed before Round 1349 opens with, in both stores that
/// carry a ledger. A migration cannot read `mnemosyne.toml`, so the legacy shape is
/// fixed here, as the projection's own parser fixed it before this module.
pub const LEGACY_ROUND_PREFIX: &str = "Round ";

/// Where an entry stands in the ledger's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerPosition<'a> {
    /// Stamped by the sequencer (or migrated from a `Round N` key): its round is
    /// `seq`, and `Round <seq>` cites it.
    Sequenced(u64),
    /// A key filed before Round 1349 that names a round but holds no seq — a
    /// sub-round label, digits followed by a suffix such as `y538`. Its key is its citation and its
    /// order; `round` is the number the label opens with.
    Labelled { round: u64, label: &'a str },
    /// Not yet stamped: a content id waiting for its landing.
    Pending,
}

/// The digits after [`LEGACY_ROUND_PREFIX`], and what follows them.
fn legacy_round(key: &str) -> Option<(u64, &str)> {
    let rest = key.strip_prefix(LEGACY_ROUND_PREFIX)?;
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let round = rest[..end].parse().ok()?;
    Some((round, &rest[end..]))
}

/// The seq a legacy key IS: `Round N` or `Round N <title>` (the number ends the key
/// or is followed by whitespace). A sub-round suffix after the digits (`y538`, `.1`,
/// `h-pre`) makes the key a label and yields `None`.
pub fn legacy_seq(key: &str) -> Option<u64> {
    let (round, rest) = legacy_round(key)?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some(round)
}

/// The one classifier every reader of the ledger's order goes through.
pub fn position<'a>(entry_id: &'a str, entry: &AtomicChangelogEntry) -> LedgerPosition<'a> {
    if let Some(seq) = entry.seq {
        return LedgerPosition::Sequenced(seq);
    }
    match legacy_round(entry_id) {
        Some((round, _)) => LedgerPosition::Labelled {
            round,
            label: entry_id,
        },
        None => LedgerPosition::Pending,
    }
}

/// The round an entry is filed under: its seq, or the number its legacy label opens
/// with. `None` for a pending entry, which is filed under no round yet. This is what
/// dates every count inside an entry (Round 983) and what the projection, the
/// cascade and the commit↔ledger gate read as "the round".
pub fn filed_round(entry_id: &str, entry: &AtomicChangelogEntry) -> Option<u64> {
    match position(entry_id, entry) {
        LedgerPosition::Sequenced(seq) => Some(seq),
        LedgerPosition::Labelled { round, .. } => Some(round),
        LedgerPosition::Pending => None,
    }
}

/// Total-order key over the ledger: `(round, sub-round column, sub-round tail, id)`.
///
/// A sequenced entry sorts at `(seq, 0, "")`. A label sorts at its round, then its
/// lowercase-alpha run read as a bijective base-26 column (`""`=0, `a`=1, `z`=26,
/// `aa`=27, so `311z` < `311aa` < `311lq`, the order they were created in — Round
/// 474's rule, moved here from `mnemosyne-query`), then whatever follows. A pending
/// entry sorts after everything, by its id. The id closes every tie, so the order
/// is total.
pub fn order_key(entry_id: &str, entry: &AtomicChangelogEntry) -> (u64, u64, String, String) {
    match position(entry_id, entry) {
        LedgerPosition::Sequenced(seq) => (seq, 0, String::new(), entry_id.to_string()),
        LedgerPosition::Labelled { round, label } => {
            let (_, after) = legacy_round(label).expect("a label parses as a legacy round");
            let alpha_end = after
                .find(|c: char| !c.is_ascii_lowercase())
                .unwrap_or(after.len());
            let column = after[..alpha_end]
                .bytes()
                .fold(0u64, |col, b| col * 26 + u64::from(b - b'a' + 1));
            (
                round,
                column,
                after[alpha_end..].to_string(),
                entry_id.to_string(),
            )
        }
        LedgerPosition::Pending => (u64::MAX, u64::MAX, String::new(), entry_id.to_string()),
    }
}

/// The highest round the ledger has filed anything under (0 for an empty ledger).
/// Labels count too, so a seq is never stamped below a label's number.
pub fn high_water(store: &AtomicStore) -> u64 {
    store
        .changelog_entries
        .iter()
        .filter_map(|(id, e)| filed_round(id, e))
        .max()
        .unwrap_or(0)
}

/// The audit half an entry's content id is derived from: every field frozen at
/// commit, and nothing else — not the publishable half (R295 setters diverge it
/// later), and not the seq (written at landing).
#[derive(Serialize)]
struct AuditBody<'a> {
    decision_summary: &'a Option<String>,
    changes_bullets: &'a [String],
    verification_bullets: &'a [String],
    impact_refs: &'a [mnemosyne_core::SectionId],
    carry_forward_bullets: &'a [String],
    population_census: &'a [PopulationCensus],
    verification_runs: &'a [VerificationRun],
}

/// A new entry's key: [`CONTENT_ID_PREFIX`] and the first 64 bits of the sha256 of
/// its audit half. Derived, never supplied — the R417 rule for confirmation events,
/// for the same reason: two wires cannot mint inconsistent keys, an id cannot be
/// chosen to collide, and appending the same body twice is one entry refused once.
pub fn derive_entry_id(entry: &AtomicChangelogEntry) -> String {
    let body = AuditBody {
        decision_summary: &entry.decision_summary,
        changes_bullets: &entry.changes_bullets,
        verification_bullets: &entry.verification_bullets,
        impact_refs: &entry.impact_refs,
        carry_forward_bullets: &entry.carry_forward_bullets,
        population_census: &entry.population_census,
        verification_runs: &entry.verification_runs,
    };
    let bytes = serde_json::to_vec(&body).expect("an audit body always serializes");
    let digest = mnemosyne_core::sha256_hex(&bytes);
    format!("{CONTENT_ID_PREFIX}{}", &digest[..CONTENT_ID_HEX])
}

/// v49→v50: every legacy key that IS a round (`Round N`, `Round N <title>`) gets
/// `seq = N`. A number two such keys both claim gets no seq on either, so neither
/// cites as the other; both stay labels, which is what they were. Nothing else in an
/// entry is touched.
pub(crate) fn migrate_seq_from_legacy_keys(raw: &mut Value) {
    let Some(entries) = raw
        .get_mut("changelog_entries")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let mut claims: BTreeMap<u64, usize> = BTreeMap::new();
    for key in entries.keys() {
        if let Some(seq) = legacy_seq(key) {
            *claims.entry(seq).or_default() += 1;
        }
    }
    for (key, entry) in entries.iter_mut() {
        let Some(seq) = legacy_seq(key) else { continue };
        if claims.get(&seq) != Some(&1) {
            continue;
        }
        if let Some(entry) = entry.as_object_mut() {
            entry.entry("seq").or_insert(Value::from(seq));
        }
    }
}

/// One entry and the seq it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SequencedEntry {
    pub entry_id: String,
    pub seq: u64,
}

/// What [`sequence_changelog_entries`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SequenceReceipt {
    pub sidecar_path: String,
    /// Stamped by this call, in the order the seqs were given.
    pub stamped: Vec<SequencedEntry>,
    /// Named by the caller and already sequenced: left exactly as they were.
    pub already: Vec<SequencedEntry>,
    /// Whether the store was written. A call that stamps nothing writes nothing.
    pub written: bool,
}

/// THE SEQUENCER'S STEP: stamp `seq` on pending entries, in order, from the ledger's
/// high water up.
///
/// `named` empty stamps every pending entry, in key order. Named entries are stamped
/// in the order given; a named entry already sequenced is reported in `already` and
/// left as it is, so the call is IDEMPOTENT — a sequencer that runs it twice on one
/// tree, or again after a retry, changes nothing the second time. There is no way to
/// ask for a particular number and no way to restamp: a seq, once written, is never
/// written again by anything.
///
/// Refused: a named id the store does not hold (`NotFound`), an id named twice, and a
/// legacy label — its key is its citation, and a seq would give
/// one entry two names.
///
/// Cost: one pass for the high water and one per stamped entry. It runs no
/// validation — the merged tree's own gate is where the store is judged. It writes
/// the main file, and a segment file only when the stamp gives a sealed store more
/// ordered entries than its main file holds: a pending entry is never sealed, so
/// stamping one can make the oldest ordered entries due for a segment.
pub fn sequence_changelog_entries(
    store: &mut AtomicStore,
    sidecar_path: &Path,
    named: &[String],
) -> Result<SequenceReceipt, AtomicMutateError> {
    let mut receipt = SequenceReceipt {
        sidecar_path: sidecar_path.display().to_string(),
        ..SequenceReceipt::default()
    };
    let targets: Vec<String> = if named.is_empty() {
        store
            .changelog_entries
            .iter()
            .filter(|(id, e)| position(id, e) == LedgerPosition::Pending)
            .map(|(id, _)| id.clone())
            .collect()
    } else {
        let mut seen = BTreeSet::new();
        let mut targets = Vec::new();
        for id in named {
            if !seen.insert(id.as_str()) {
                return Err(AtomicMutateError::Validation(format!(
                    "entry `{id}` is named twice; a sequencer names each landed entry once"
                )));
            }
            let entry = store.changelog_entries.get(id).ok_or_else(|| {
                AtomicMutateError::NotFound(format!(
                    "entry `{id}` is not in the atomic store; only an appended entry can be sequenced"
                ))
            })?;
            match position(id, entry) {
                LedgerPosition::Sequenced(seq) => receipt.already.push(SequencedEntry {
                    entry_id: id.clone(),
                    seq,
                }),
                LedgerPosition::Labelled { .. } => {
                    return Err(AtomicMutateError::Validation(format!(
                        "entry `{id}` is a legacy label: its key is its citation and its order, \
                         and a seq would give it a second name (Round 1349)"
                    )))
                }
                LedgerPosition::Pending => targets.push(id.clone()),
            }
        }
        targets
    };
    if targets.is_empty() {
        return Ok(receipt);
    }
    let mut next = high_water(store) + 1;
    for id in targets {
        let entry = store
            .changelog_entries
            .get_mut(&id)
            .expect("a target came from this store's own map");
        debug_assert!(entry.seq.is_none(), "only a pending entry is a target");
        entry.seq = Some(next);
        receipt.stamped.push(SequencedEntry {
            entry_id: id,
            seq: next,
        });
        next += 1;
    }
    store.save(sidecar_path)?;
    receipt.written = true;
    Ok(receipt)
}

/// The ledger's positions, and every way the seqs can be wrong.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct LedgerSequenceReport {
    pub total: usize,
    /// Entries holding a seq.
    pub sequenced: usize,
    /// Legacy sub-round labels, dated by their own key.
    pub labelled: usize,
    /// Entries no sequencer has stamped yet. Not a violation: an entry is pending
    /// from its append until its landing, and on a tree that has not landed yet that
    /// is every entry it added.
    pub pending: Vec<String>,
    /// A seq two or more entries hold: `Round N` would name them all.
    pub duplicate_seq: BTreeMap<u64, Vec<String>>,
    /// A seq of 0. Stamping starts at 1, so a 0 was written by something else.
    pub zero_seq: Vec<String>,
    /// A key that names a round (`Round N…`) holding a seq that is not `N`: the key
    /// and the seq would cite the entry as two different rounds.
    pub seq_disagrees_with_key: Vec<String>,
}

impl LedgerSequenceReport {
    /// Every violation, one line each. Empty on a sound ledger.
    pub fn violations(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (seq, ids) in &self.duplicate_seq {
            out.push(format!(
                "seq {seq} is held by {} entries ({})",
                ids.len(),
                ids.join(", ")
            ));
        }
        for id in &self.zero_seq {
            out.push(format!("entry `{id}` holds seq 0"));
        }
        for id in &self.seq_disagrees_with_key {
            out.push(format!(
                "entry `{id}` names one round in its key and holds another as its seq"
            ));
        }
        out
    }
}

/// Classify every entry and find every seq violation.
pub fn ledger_sequence_report(store: &AtomicStore) -> LedgerSequenceReport {
    let mut report = LedgerSequenceReport {
        total: store.changelog_entries.len(),
        ..LedgerSequenceReport::default()
    };
    let mut holders: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    for (id, entry) in &store.changelog_entries {
        match position(id, entry) {
            LedgerPosition::Sequenced(seq) => {
                report.sequenced += 1;
                holders.entry(seq).or_default().push(id.clone());
                if seq == 0 {
                    report.zero_seq.push(id.clone());
                }
                if legacy_round(id).is_some_and(|(round, _)| round != seq) {
                    report.seq_disagrees_with_key.push(id.clone());
                }
            }
            LedgerPosition::Labelled { .. } => report.labelled += 1,
            LedgerPosition::Pending => report.pending.push(id.clone()),
        }
    }
    report.duplicate_seq = holders
        .into_iter()
        .filter(|(_, ids)| ids.len() > 1)
        .collect();
    report
}

/// Round 1349 — whether `after` is `before` with a stamp and nothing else.
///
/// Both are the RAW documents with every sealed segment spliced in
/// ([`crate::splice_ledger_segments_from`]), so an entry that moved between the
/// main file and a segment is the same entry, and the segment list itself
/// (`ledger_layout.segments`) is the one field allowed to differ. Everything else
/// must be equal value for value. The only change admitted on top of that:
/// entries that were PENDING in `before` (no seq, not a legacy label) hold a seq
/// in `after`, and those seqs run consecutively from `before`'s [`high_water`]
/// up — exactly what [`sequence_changelog_entries`] writes. A seq that changed or
/// vanished, a label that gained one, a gap, an added or removed entry, or a
/// changed body or field is not a stamp, and neither is no change at all.
///
/// This is how a committer that stamps a tree another step already validated
/// (a landing queue's integrator) proves it added nothing to judge, in O(store)
/// and without the tier rules. `Ok` holds the stamped entries in seq order;
/// `Err` names the first difference that is not a stamp.
pub fn check_sequence_stamp(before: &Value, after: &Value) -> Result<Vec<SequencedEntry>, String> {
    const ENTRIES: &str = "changelog_entries";
    const LAYOUT: &str = "ledger_layout";
    let (Some(b), Some(a)) = (before.as_object(), after.as_object()) else {
        return Err("a side is not a JSON object".into());
    };
    let top: BTreeSet<&String> = b.keys().chain(a.keys()).collect();
    for key in top {
        if key == ENTRIES || key == LAYOUT {
            continue;
        }
        if b.get(key) != a.get(key) {
            return Err(format!("`{key}` differs"));
        }
    }
    let without_segments = |doc: &serde_json::Map<String, Value>| {
        let mut layout = doc.get(LAYOUT).cloned();
        if let Some(Value::Object(l)) = layout.as_mut() {
            l.remove("segments");
        }
        layout
    };
    if without_segments(b) != without_segments(a) {
        return Err(format!("`{LAYOUT}` differs beyond its segment list"));
    }
    fn entries<'d>(
        doc: &'d serde_json::Map<String, Value>,
        empty: &'d serde_json::Map<String, Value>,
        side: &str,
    ) -> Result<&'d serde_json::Map<String, Value>, String> {
        match doc.get("changelog_entries") {
            None => Ok(empty),
            Some(Value::Object(o)) => Ok(o),
            Some(_) => Err(format!("`changelog_entries` {side} is not an object")),
        }
    }
    let empty = serde_json::Map::new();
    let (b, a) = (entries(b, &empty, "before")?, entries(a, &empty, "after")?);
    if let Some(id) = a.keys().find(|id| !b.contains_key(*id)) {
        return Err(format!("entry `{id}` was added"));
    }
    if let Some(id) = b.keys().find(|id| !a.contains_key(*id)) {
        return Err(format!("entry `{id}` was removed"));
    }
    let seq_of = |id: &str, e: &Value| -> Result<Option<u64>, String> {
        match e.get("seq") {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .map(Some)
                .ok_or_else(|| format!("entry `{id}` holds a seq that is not a round: {v}")),
        }
    };
    let without_seq = |e: &Value| {
        let mut e = e.clone();
        if let Value::Object(o) = &mut e {
            o.remove("seq");
        }
        e
    };
    let mut high = 0;
    let mut stamped = Vec::new();
    for (id, was) in b {
        let now = &a[id];
        if without_seq(was) != without_seq(now) {
            return Err(format!("entry `{id}` changed beyond its seq"));
        }
        let (old, new) = (seq_of(id, was)?, seq_of(id, now)?);
        let label = legacy_round(id).map(|(round, _)| round);
        high = high.max(old.or(label).unwrap_or(0));
        match (old, new) {
            (Some(o), Some(n)) if o == n => {}
            (Some(o), Some(n)) => {
                return Err(format!("entry `{id}`'s seq changed from {o} to {n}"));
            }
            (Some(o), None) => return Err(format!("entry `{id}` lost its seq {o}")),
            (None, None) => {}
            (None, Some(n)) if label.is_some() => {
                return Err(format!(
                    "the label `{id}` gained the seq {n}; a label is never sequenced"
                ));
            }
            (None, Some(n)) => stamped.push(SequencedEntry {
                entry_id: id.clone(),
                seq: n,
            }),
        }
    }
    if stamped.is_empty() {
        return Err("nothing was stamped: the two stores are equal".into());
    }
    stamped.sort_by_key(|e| e.seq);
    let want: Vec<u64> = (high + 1..).take(stamped.len()).collect();
    let got: Vec<u64> = stamped.iter().map(|e| e.seq).collect();
    if got != want {
        return Err(format!(
            "the stamped seqs are {got:?}; a stamp runs consecutively from the high water {high} \
             up, so they would be {want:?}"
        ));
    }
    Ok(stamped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AtomicMutateError, AtomicStore};
    use serde_json::json;
    use tempfile::TempDir;

    fn body(summary: &str) -> AtomicChangelogEntry {
        let mut e = AtomicChangelogEntry {
            decision_summary: Some(summary.to_string()),
            changes_bullets: vec!["a change".into()],
            verification_bullets: vec!["a check".into()],
            ..Default::default()
        };
        e.clone_audit_into_publishable();
        e
    }

    fn at(seq: Option<u64>) -> AtomicChangelogEntry {
        AtomicChangelogEntry { seq, ..body("x") }
    }

    /// THE DERIVATION IS A CONTRACT. An author cites a pending entry by this id
    /// from the moment it is appended, in a commit nothing will rewrite; a
    /// change to the formula would make every such citation name nothing. The
    /// value is pinned, and the MCP sweeps hold the same one.
    #[test]
    fn the_content_id_is_pinned_and_ignores_what_is_not_the_body() {
        let e = body("the decision names Waits");
        assert_eq!(derive_entry_id(&e), "E-428bf70e12c340e5");
        let mut redacted = e.clone();
        redacted.publishable_decision_summary = Some("redacted".into());
        redacted.seq = Some(42);
        assert_eq!(
            derive_entry_id(&redacted),
            derive_entry_id(&e),
            "neither the publishable half nor the seq is part of an entry's identity"
        );
        assert_ne!(derive_entry_id(&body("another")), derive_entry_id(&e));
    }

    #[test]
    fn a_legacy_key_is_a_round_only_when_its_number_ends_it_or_a_title_follows() {
        assert_eq!(legacy_seq("Round 81"), Some(81));
        assert_eq!(legacy_seq("Round 329 — Convergence B"), Some(329));
        for label in [
            "Round 311y538",
            "Round 52.1",
            "Round 121h-pre",
            "Round 311aa",
        ] {
            assert_eq!(legacy_seq(label), None, "{label} is a sub-round label");
        }
        assert_eq!(legacy_seq("E-00000000000000aa"), None);
        assert_eq!(legacy_seq("Round abc"), None);
    }

    /// v49 -> v50: the seq is the key's number, nothing else in an entry moves,
    /// and a number two keys claim is given to neither.
    #[test]
    fn the_migration_writes_only_a_seq_and_only_where_one_key_claims_it() {
        let entry = json!({"decision_summary": "d", "changes_bullets": ["c"]});
        let mut raw = json!({"changelog_entries": {
            "Round 5": entry,
            "Round 6 — a title": entry,
            "Round 6a": entry,
            "Round 7": entry,
            "Round 7 — the same number again": entry,
        }});
        let before = raw.clone();
        migrate_seq_from_legacy_keys(&mut raw);
        let seq = |k: &str| raw["changelog_entries"][k].get("seq").cloned();
        assert_eq!(seq("Round 5"), Some(json!(5)));
        assert_eq!(seq("Round 6 — a title"), Some(json!(6)));
        assert_eq!(seq("Round 6a"), None, "a label keeps no seq");
        assert_eq!(
            seq("Round 7"),
            None,
            "a claimed-twice number goes to neither"
        );
        assert_eq!(seq("Round 7 — the same number again"), None);
        for (k, v) in raw["changelog_entries"].as_object().unwrap() {
            let mut body = v.clone();
            body.as_object_mut().unwrap().remove("seq");
            assert_eq!(body, before["changelog_entries"][k], "{k}: the body moved");
        }
    }

    /// A store written at v49 loads at v50 with the seqs its keys give, and is
    /// written back with them.
    #[test]
    fn a_schema_49_store_loads_sequenced_and_saves_the_seq() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("workspace.atomic.json");
        std::fs::write(
            &path,
            json!({
                "schema_version": 49,
                "changelog_entries": {
                    "Round 10": {"decision_summary": "ten"},
                    "Round 10a": {"decision_summary": "a label"},
                }
            })
            .to_string(),
        )
        .unwrap();
        let store = AtomicStore::load(&path).unwrap();
        assert_eq!(store.changelog_entries["Round 10"].seq, Some(10));
        assert_eq!(store.changelog_entries["Round 10a"].seq, None);
        assert_eq!(
            position("Round 10a", &store.changelog_entries["Round 10a"]),
            LedgerPosition::Labelled {
                round: 10,
                label: "Round 10a"
            }
        );
        store.save(&path).unwrap();
        let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            written["schema_version"],
            json!(crate::CURRENT_SCHEMA_VERSION)
        );
        assert_eq!(written["changelog_entries"]["Round 10"]["seq"], json!(10));
        assert!(written["changelog_entries"]["Round 10a"]
            .get("seq")
            .is_none());
    }

    #[test]
    fn the_sequencer_stamps_from_the_high_water_and_is_idempotent() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("workspace.atomic.json");
        let mut store = AtomicStore::new();
        store
            .changelog_entries
            .insert("Round 7".into(), at(Some(7)));
        // A label's number counts toward the high water: no seq is stamped
        // below a round the ledger already names.
        store.changelog_entries.insert("Round 9b".into(), at(None));
        store
            .changelog_entries
            .insert("E-00000000000000bb".into(), body("b"));
        store
            .changelog_entries
            .insert("E-00000000000000aa".into(), body("a"));

        let first = sequence_changelog_entries(&mut store, &path, &[]).unwrap();
        assert!(first.written);
        assert_eq!(
            first.stamped,
            vec![
                SequencedEntry {
                    entry_id: "E-00000000000000aa".into(),
                    seq: 10
                },
                SequencedEntry {
                    entry_id: "E-00000000000000bb".into(),
                    seq: 11
                },
            ],
            "every pending entry, in key order, from the high water up"
        );
        let reloaded = AtomicStore::load(&path).unwrap();
        assert_eq!(
            reloaded.changelog_entries["E-00000000000000bb"].seq,
            Some(11)
        );

        let again = sequence_changelog_entries(&mut store, &path, &[]).unwrap();
        assert!(again.stamped.is_empty() && !again.written, "{again:?}");
        let named =
            sequence_changelog_entries(&mut store, &path, &["E-00000000000000aa".into()]).unwrap();
        assert!(named.stamped.is_empty() && !named.written);
        assert_eq!(
            named.already,
            vec![SequencedEntry {
                entry_id: "E-00000000000000aa".into(),
                seq: 10
            }],
            "a re-run names the seq it found and rewrites nothing"
        );
    }

    #[test]
    fn named_entries_are_stamped_in_the_order_given() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("workspace.atomic.json");
        let mut store = AtomicStore::new();
        store
            .changelog_entries
            .insert("E-00000000000000aa".into(), body("a"));
        store
            .changelog_entries
            .insert("E-00000000000000bb".into(), body("b"));
        store
            .changelog_entries
            .insert("E-00000000000000cc".into(), body("c"));
        let r = sequence_changelog_entries(
            &mut store,
            &path,
            &["E-00000000000000cc".into(), "E-00000000000000aa".into()],
        )
        .unwrap();
        let got: Vec<(&str, u64)> = r
            .stamped
            .iter()
            .map(|e| (e.entry_id.as_str(), e.seq))
            .collect();
        assert_eq!(got, [("E-00000000000000cc", 1), ("E-00000000000000aa", 2)]);
        assert_eq!(
            store.changelog_entries["E-00000000000000bb"].seq, None,
            "an entry nobody named stays pending"
        );
    }

    #[test]
    fn the_sequencer_refuses_what_it_cannot_stamp_and_writes_nothing() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("workspace.atomic.json");
        let mut store = AtomicStore::new();
        store.changelog_entries.insert("Round 3a".into(), at(None));
        store
            .changelog_entries
            .insert("E-00000000000000aa".into(), body("a"));
        let refused = |r: Result<SequenceReceipt, AtomicMutateError>| match r {
            Err(e) => e,
            Ok(r) => panic!("accepted: {r:?}"),
        };
        assert!(matches!(
            refused(sequence_changelog_entries(
                &mut store,
                &path,
                &["E-missing".into()]
            )),
            AtomicMutateError::NotFound(_)
        ));
        assert!(matches!(
            refused(sequence_changelog_entries(&mut store, &path, &["Round 3a".into()])),
            AtomicMutateError::Validation(m) if m.contains("legacy label")
        ));
        assert!(matches!(
            refused(sequence_changelog_entries(
                &mut store,
                &path,
                &["E-00000000000000aa".into(), "E-00000000000000aa".into()]
            )),
            AtomicMutateError::Validation(m) if m.contains("named twice")
        ));
        assert!(!path.exists(), "a refused call writes nothing");
        assert_eq!(store.changelog_entries["E-00000000000000aa"].seq, None);
    }

    /// Round 474's base-26 rule, moved here with the ordering: `311z` (column
    /// 26) was created before `311aa` (27), which was created before `311lq`.
    #[test]
    fn the_order_reads_a_sub_round_suffix_as_a_base26_column() {
        let k = |id: &str| order_key(id, &at(None));
        assert!(k("Round 311z") < k("Round 311aa"));
        assert!(k("Round 311aa") < k("Round 311lq"));
        assert!(k("Round 311") < k("Round 311a"));
        assert!(k("Round 311a1") < k("Round 311aa"));
        assert!(k("Round 311az-pre") < k("Round 311ba"));
        assert!(
            k("Round 999zz") < k("E-0000000000000000"),
            "pending sorts last"
        );
        assert!(
            order_key("E-00000000000000ff", &at(Some(312))) > k("Round 311lq"),
            "a seq and a label's round are one number line"
        );
    }

    #[test]
    fn the_report_names_every_seq_violation() {
        let mut store = AtomicStore::new();
        store
            .changelog_entries
            .insert("Round 4".into(), at(Some(4)));
        store
            .changelog_entries
            .insert("E-00000000000000aa".into(), at(Some(4)));
        store
            .changelog_entries
            .insert("E-00000000000000bb".into(), at(Some(0)));
        store
            .changelog_entries
            .insert("Round 8".into(), at(Some(9)));
        store
            .changelog_entries
            .insert("E-00000000000000cc".into(), at(None));
        let report = ledger_sequence_report(&store);
        assert_eq!(report.sequenced, 4);
        assert_eq!(report.pending, vec!["E-00000000000000cc".to_string()]);
        assert_eq!(report.zero_seq, vec!["E-00000000000000bb".to_string()]);
        assert_eq!(report.seq_disagrees_with_key, vec!["Round 8".to_string()]);
        assert_eq!(
            report.duplicate_seq.get(&4).map(Vec::len),
            Some(2),
            "{:?}",
            report.duplicate_seq
        );
        assert_eq!(report.violations().len(), 3);
    }

    /// Two stores as `check_sequence_stamp` reads them: spliced raw documents.
    fn stamp_pair() -> (Value, Value) {
        let before = json!({
            "schema_version": 50,
            "sections": {"s": {"title": "kept"}},
            "ledger_layout": {"segment_entries": 2, "segments": []},
            "changelog_entries": {
                "Round 2": {"seq": 2, "decision_summary": "two"},
                "Round 3a": {"decision_summary": "a label"},
                "E-0000000000000001": {"decision_summary": "pending one"},
                "E-0000000000000002": {"decision_summary": "pending two"},
            }
        });
        let mut after = before.clone();
        after["changelog_entries"]["E-0000000000000002"]["seq"] = json!(4);
        after["changelog_entries"]["E-0000000000000001"]["seq"] = json!(5);
        after["ledger_layout"]["segments"] = json!([{"file": "ledger/segment-0001.json"}]);
        (before, after)
    }

    #[test]
    fn a_stamp_from_the_high_water_up_is_a_stamp_wherever_the_entries_sit() {
        let (before, after) = stamp_pair();
        let stamped = check_sequence_stamp(&before, &after).expect("a stamp");
        let got: Vec<(&str, u64)> = stamped
            .iter()
            .map(|e| (e.entry_id.as_str(), e.seq))
            .collect();
        assert_eq!(
            got,
            [("E-0000000000000002", 4), ("E-0000000000000001", 5)],
            "the label's number is the high water, and the named order is kept"
        );
    }

    #[test]
    fn anything_but_a_stamp_is_named() {
        let refused = |change: &dyn Fn(&mut Value), says: &str| {
            let (before, mut after) = stamp_pair();
            change(&mut after);
            let why = check_sequence_stamp(&before, &after).expect_err(says);
            assert!(why.contains(says), "{says:?} not in {why:?}");
        };
        refused(
            &|a| a["sections"]["s"]["title"] = json!("moved"),
            "`sections` differs",
        );
        refused(
            &|a| a["ledger_layout"]["segment_entries"] = json!(3),
            "beyond its segment list",
        );
        refused(
            &|a| a["changelog_entries"]["E-0000000000000001"]["decision_summary"] = json!("x"),
            "changed beyond its seq",
        );
        refused(
            &|a| a["changelog_entries"]["Round 2"]["seq"] = json!(9),
            "seq changed from 2 to 9",
        );
        refused(
            &|a| {
                a["changelog_entries"]["Round 2"]
                    .as_object_mut()
                    .unwrap()
                    .remove("seq");
            },
            "lost its seq 2",
        );
        refused(
            &|a| a["changelog_entries"]["Round 3a"]["seq"] = json!(6),
            "a label is never sequenced",
        );
        refused(
            &|a| a["changelog_entries"]["E-0000000000000001"]["seq"] = json!(6),
            "consecutively from the high water 3",
        );
        refused(
            &|a| a["changelog_entries"]["E-00000000000000ff"] = json!({"seq": 6}),
            "was added",
        );
        refused(
            &|a| {
                a["changelog_entries"]
                    .as_object_mut()
                    .unwrap()
                    .remove("Round 2");
            },
            "was removed",
        );
        let (before, _) = stamp_pair();
        let why = check_sequence_stamp(&before, &before).expect_err("no change");
        assert!(why.contains("nothing was stamped"), "{why}");
    }
}
