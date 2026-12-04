//! Round 1344 — the ledger's ON-DISK layout: where the frozen changelog lives, and
//! what of it is written at all.
//!
//! Two facts about the ledger were costing every adopter on every round, and both
//! were measured on the largest one (watching-zenoh, 4,389 entries, 56 MB):
//!
//! 1. **The publishable half was the audit half again.** Every entry carries both
//!    (R294), and in 4,367 of 4,389 the two were equal byte for byte — 48% of the
//!    file was a second copy of the first half. The in-memory model keeps both halves
//!    (they are independent by design: R295's setters diverge them for redaction), so
//!    nothing about reading or mutating changes. Only the encoding does: on disk a
//!    publishable field is written ONLY where it differs from its audit twin, and an
//!    absent one reads back as that twin ([`ChangelogEntryOnDisk`]). A field that
//!    differs is written even when it is empty, which is how a redaction to nothing
//!    stays a redaction.
//!
//! 2. **Every round rewrote the whole ledger.** The ledger is append-only and frozen
//!    (R19), yet it sat in the one file every mutation rewrites, so the file grew
//!    without bound (past GitHub's 50 MB advisory) and each round committed a new copy
//!    of all of it. A store may therefore SEAL its ledger ([`LedgerLayout`]): once more
//!    than `segment_entries` entries sit in the main file, the oldest `segment_entries`
//!    of them are written to a segment file of their own and leave the main file.
//!    The main file lists each segment with the sha256 of its bytes, so a segment that
//!    is missing, or edited by anything but this writer, is refused by name at load
//!    rather than read as a shorter ledger. A segment is rewritten only when an entry
//!    in it changes (a publishable redaction), so a round writes the main file and
//!    nothing else.
//!
//! What this is NOT: the store is still ONE store. `load` splices every segment back
//! into the raw document BEFORE the schema ladder and the typed parse run, so every
//! reader, every migration and every validator sees the whole ledger exactly as
//! before; sections, inventory and the cross-ref graph never leave the main file.
//! Sealing is opt-in (`set_ledger_segmentation`), because a store small enough to
//! stay one file has no reason to be two.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::{
    ledger_seq, AtomicChangelogEntry, AtomicStoreError, PopulationCensus, VerificationRun,
};

/// Where the sealed part of a store's ledger lives. Persisted in the main file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerLayout {
    /// How many entries a segment seals. The main file holds at most this many
    /// unsealed entries after a save.
    pub segment_entries: u32,
    /// The sealed segments, in the order they were sealed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<LedgerSegment>,
}

/// One sealed segment of the ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerSegment {
    /// The segment's path, relative to the directory of the main file.
    pub file: String,
    /// How many entries it holds.
    pub entries: u32,
    /// sha256 of the segment file's bytes, lower-case hex.
    pub sha256: String,
    /// The entry ids it holds: read from the segment at load, never written to the
    /// main file (the segment is the one place that says so).
    #[serde(skip)]
    pub ids: BTreeSet<String>,
}

/// A segment file: the entries it seals, at the schema generation they were
/// written at (always the main file's).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SegmentFile {
    schema_version: u32,
    changelog_entries: BTreeMap<String, Value>,
}

use mnemosyne_core::sha256_hex;

fn segment_error(file: &str, detail: impl Into<String>) -> AtomicStoreError {
    AtomicStoreError::LedgerSegment {
        file: file.to_string(),
        detail: detail.into(),
    }
}

/// The directory the main file's relative segment paths resolve against.
fn base_dir(main: &Path) -> PathBuf {
    main.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// Splice every sealed segment the raw main document lists into its
/// `changelog_entries`, before the ladder runs. Returns each segment's entry ids, in
/// the layout's order, for [`attach_segment_ids`].
pub(crate) fn splice_segments(
    main: &Path,
    raw: &mut Value,
    on_disk_version: u32,
) -> Result<Vec<BTreeSet<String>>, AtomicStoreError> {
    let dir = base_dir(main);
    splice_with(raw, on_disk_version, |file| {
        fs::read(dir.join(file)).map_err(|e| e.to_string())
    })
}

/// Round 1345 — splice a sealed ledger whose bytes are not the working tree's: a
/// store as a git revision committed it, read by the validators that judge what a
/// commit added. `read` is handed each segment's path relative to the main file's
/// directory and returns that file's bytes from the same source the main file came
/// from. The checks are [`splice_segments`]' own (the sha256 the main file records,
/// the schema generation, no entry held twice), because a revision's ledger is the
/// same record as the working tree's, only older: reading the main file alone sees
/// a sealed store's open tail and nothing before it.
pub fn splice_ledger_segments_from(
    raw: &mut Value,
    read: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<(), AtomicStoreError> {
    let on_disk_version = raw
        .get("schema_version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| segment_error("?", "the main file states no schema_version"))?;
    splice_with(raw, on_disk_version, read).map(|_| ())
}

/// The one splice: every segment the raw main document lists, fetched through
/// `read`, checked against its row and merged into `changelog_entries`.
fn splice_with(
    raw: &mut Value,
    on_disk_version: u32,
    mut read: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<Vec<BTreeSet<String>>, AtomicStoreError> {
    let Some(segments) = raw
        .get("ledger_layout")
        .and_then(|l| l.get("segments"))
        .and_then(Value::as_array)
        .cloned()
    else {
        return Ok(Vec::new());
    };
    let mut all_ids = Vec::with_capacity(segments.len());
    for segment in &segments {
        let file = segment
            .get("file")
            .and_then(Value::as_str)
            .ok_or_else(|| segment_error("?", "a segment row names no file"))?;
        let want = segment.get("sha256").and_then(Value::as_str).unwrap_or("");
        let bytes =
            read(file).map_err(|e| segment_error(file, format!("it cannot be read: {e}")))?;
        let got = sha256_hex(&bytes);
        if got != want {
            return Err(segment_error(
                file,
                format!(
                    "its sha256 is {got}, the main file records {want}: it was changed by \
                     something other than the store's writer, or belongs to another state"
                ),
            ));
        }
        let parsed: SegmentFile = serde_json::from_slice(&bytes)
            .map_err(|e| segment_error(file, format!("it is not a segment: {e}")))?;
        if parsed.schema_version != on_disk_version {
            return Err(segment_error(
                file,
                format!(
                    "it was written at schema {} and the main file at {on_disk_version}",
                    parsed.schema_version
                ),
            ));
        }
        let entries = raw
            .as_object_mut()
            .ok_or_else(|| segment_error(file, "the main file is not a JSON object"))?
            .entry("changelog_entries")
            .or_insert_with(|| Value::Object(Default::default()))
            .as_object_mut()
            .ok_or_else(|| segment_error(file, "changelog_entries is not an object"))?;
        let mut ids = BTreeSet::new();
        for (id, entry) in parsed.changelog_entries {
            if entries.contains_key(&id) {
                return Err(segment_error(
                    file,
                    format!("entry `{id}` is also in the main file or an earlier segment"),
                ));
            }
            ids.insert(id.clone());
            entries.insert(id, entry);
        }
        all_ids.push(ids);
    }
    Ok(all_ids)
}

/// Give the typed layout the ids [`splice_segments`] read.
pub(crate) fn attach_segment_ids(layout: &mut Option<LedgerLayout>, ids: Vec<BTreeSet<String>>) {
    if let Some(layout) = layout {
        for (segment, ids) in layout.segments.iter_mut().zip(ids) {
            segment.ids = ids;
        }
    }
}

/// Write `bytes` to `path` through a temporary file, unless the file already holds
/// exactly them (a sealed segment that did not change is not touched).
fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<(), AtomicStoreError> {
    if fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    {
        let mut out = fs::File::create(&tmp)?;
        out.write_all(bytes)?;
        out.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

fn segment_bytes(
    schema_version: u32,
    entries: BTreeMap<String, &AtomicChangelogEntry>,
) -> Result<Vec<u8>, AtomicStoreError> {
    let entries = entries
        .into_iter()
        .map(|(id, e)| serde_json::to_value(e).map(|v| (id, v)))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let mut bytes = serde_json::to_vec_pretty(&SegmentFile {
        schema_version,
        changelog_entries: entries,
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Write the sealed segments of `layout` from `entries` and seal what is due, and
/// return the entries that stay in the main file together with the layout as it now
/// stands. Called by `AtomicStore::save` on its own copy of the store.
pub(crate) fn write_segments(
    main: &Path,
    schema_version: u32,
    layout: &LedgerLayout,
    entries: &BTreeMap<String, AtomicChangelogEntry>,
) -> Result<(BTreeMap<String, AtomicChangelogEntry>, LedgerLayout), AtomicStoreError> {
    let dir = base_dir(main);
    let mut layout = layout.clone();
    let mut remaining: BTreeMap<String, AtomicChangelogEntry> = entries.clone();
    for segment in &mut layout.segments {
        let mut members = BTreeMap::new();
        for id in &segment.ids {
            let entry = entries.get(id).ok_or_else(|| {
                segment_error(
                    &segment.file,
                    format!("entry `{id}` is sealed here and the store no longer holds it"),
                )
            })?;
            members.insert(id.clone(), entry);
            remaining.remove(id);
        }
        let bytes = segment_bytes(schema_version, members)?;
        write_if_changed(&dir.join(&segment.file), &bytes)?;
        segment.sha256 = sha256_hex(&bytes);
        segment.entries = segment.ids.len() as u32;
    }
    // The order entries are sealed in is the ledger's own (Round 1349,
    // `ledger_seq::order_key`): a seq or a legacy label's round as a number, so
    // round 999 seals before round 1000. A PENDING entry is never sealed — it has no
    // place in the order yet, and a segment is sealed in order and never re-cut.
    let per = layout.segment_entries as usize;
    loop {
        let mut order: Vec<&String> = remaining
            .iter()
            .filter(|(id, e)| ledger_seq::position(id, e) != ledger_seq::LedgerPosition::Pending)
            .map(|(id, _)| id)
            .collect();
        if per == 0 || order.len() <= per {
            break;
        }
        order.sort_by_key(|id| ledger_seq::order_key(id, &remaining[id.as_str()]));
        let sealed: BTreeSet<String> = order.into_iter().take(per).cloned().collect();
        let file = format!("ledger/segment-{:04}.json", layout.segments.len() + 1);
        let members = sealed
            .iter()
            .map(|id| (id.clone(), &remaining[id]))
            .collect::<BTreeMap<_, _>>();
        let bytes = segment_bytes(schema_version, members)?;
        write_if_changed(&dir.join(&file), &bytes)?;
        for id in &sealed {
            remaining.remove(id);
        }
        layout.segments.push(LedgerSegment {
            file,
            entries: sealed.len() as u32,
            sha256: sha256_hex(&bytes),
            ids: sealed,
        });
    }
    Ok((remaining, layout))
}

/// Deserialize a field that is PRESENT into `Some`, whatever its value (`null`
/// included); an absent field takes the `default`, `None`.
fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

/// [`AtomicChangelogEntry`] as it is written: the audit half whole, the publishable
/// half only where it differs from the audit half. `None` = absent = the audit twin;
/// `Some(v)` = this value, written even when empty.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangelogEntryOnDisk {
    /// Round 1349 — written first, so a reader meets an entry's place in the ledger
    /// before its body; absent while the entry is pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decision_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    changes_bullets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    verification_bullets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    impact_refs: Vec<mnemosyne_core::SectionId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    carry_forward_bullets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    population_census: Vec<PopulationCensus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    verification_runs: Vec<VerificationRun>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    publishable_decision_summary: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    publishable_changes_bullets: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    publishable_verification_bullets: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    publishable_impact_refs: Option<Vec<mnemosyne_core::SectionId>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    publishable_carry_forward_bullets: Option<Vec<String>>,
}

/// The publishable value to write: `None` (absent) when it equals the audit twin.
fn override_of<T: PartialEq + Clone>(publishable: &T, audit: &T) -> Option<T> {
    (publishable != audit).then(|| publishable.clone())
}

impl From<AtomicChangelogEntry> for ChangelogEntryOnDisk {
    fn from(e: AtomicChangelogEntry) -> Self {
        Self {
            publishable_decision_summary: override_of(
                &e.publishable_decision_summary,
                &e.decision_summary,
            ),
            publishable_changes_bullets: override_of(
                &e.publishable_changes_bullets,
                &e.changes_bullets,
            ),
            publishable_verification_bullets: override_of(
                &e.publishable_verification_bullets,
                &e.verification_bullets,
            ),
            publishable_impact_refs: override_of(&e.publishable_impact_refs, &e.impact_refs),
            publishable_carry_forward_bullets: override_of(
                &e.publishable_carry_forward_bullets,
                &e.carry_forward_bullets,
            ),
            seq: e.seq,
            decision_summary: e.decision_summary,
            changes_bullets: e.changes_bullets,
            verification_bullets: e.verification_bullets,
            impact_refs: e.impact_refs,
            carry_forward_bullets: e.carry_forward_bullets,
            population_census: e.population_census,
            verification_runs: e.verification_runs,
        }
    }
}

impl From<ChangelogEntryOnDisk> for AtomicChangelogEntry {
    fn from(d: ChangelogEntryOnDisk) -> Self {
        Self {
            publishable_decision_summary: d
                .publishable_decision_summary
                .unwrap_or_else(|| d.decision_summary.clone()),
            publishable_changes_bullets: d
                .publishable_changes_bullets
                .unwrap_or_else(|| d.changes_bullets.clone()),
            publishable_verification_bullets: d
                .publishable_verification_bullets
                .unwrap_or_else(|| d.verification_bullets.clone()),
            publishable_impact_refs: d
                .publishable_impact_refs
                .unwrap_or_else(|| d.impact_refs.clone()),
            publishable_carry_forward_bullets: d
                .publishable_carry_forward_bullets
                .unwrap_or_else(|| d.carry_forward_bullets.clone()),
            seq: d.seq,
            decision_summary: d.decision_summary,
            changes_bullets: d.changes_bullets,
            verification_bullets: d.verification_bullets,
            impact_refs: d.impact_refs,
            carry_forward_bullets: d.carry_forward_bullets,
            population_census: d.population_census,
            verification_runs: d.verification_runs,
        }
    }
}

/// v48→v49: before v49 an ABSENT publishable field meant EMPTY (the field was skipped
/// when empty); from v49 it means "the audit twin". Write every absent one out as the
/// empty value it meant, so a publishable half redacted to nothing stays redacted
/// instead of reading back as its audit twin. The pre-v4 clone (`load`) runs after the
/// typed parse and overwrites these for stores that never had a publishable half.
pub(crate) fn migrate_publishable_absent_is_empty(raw: &mut Value) {
    let Some(entries) = raw
        .get_mut("changelog_entries")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for entry in entries.values_mut() {
        let Some(entry) = entry.as_object_mut() else {
            continue;
        };
        entry
            .entry("publishable_decision_summary")
            .or_insert(Value::Null);
        for key in [
            "publishable_changes_bullets",
            "publishable_verification_bullets",
            "publishable_impact_refs",
            "publishable_carry_forward_bullets",
        ] {
            entry.entry(key).or_insert_with(|| Value::Array(Vec::new()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AtomicStore;
    use tempfile::TempDir;

    fn entry(n: u32) -> AtomicChangelogEntry {
        let mut e = AtomicChangelogEntry {
            decision_summary: Some(format!("decision {n}")),
            changes_bullets: vec![format!("change {n}")],
            verification_bullets: vec![format!("verified {n}")],
            ..Default::default()
        };
        e.clone_audit_into_publishable();
        e
    }

    fn store_of(count: u32) -> AtomicStore {
        let mut store = AtomicStore::new();
        for n in 1..=count {
            store
                .changelog_entries
                .insert(format!("Round {n}"), entry(n));
        }
        store
    }

    #[test]
    fn a_publishable_field_is_written_only_where_it_differs_and_reads_back_whole() {
        let same = entry(1);
        let json = serde_json::to_value(&same).unwrap();
        let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
        assert!(
            keys.iter().all(|k| !k.starts_with("publishable_")),
            "an entry whose halves agree writes no publishable field: {keys:?}"
        );
        assert_eq!(
            serde_json::from_value::<AtomicChangelogEntry>(json).unwrap(),
            same
        );

        // A redaction to nothing is a difference, and it is written as the empty it is.
        let mut redacted = entry(2);
        redacted.publishable_changes_bullets.clear();
        redacted.publishable_decision_summary = None;
        let json = serde_json::to_value(&redacted).unwrap();
        assert_eq!(json["publishable_changes_bullets"], serde_json::json!([]));
        assert_eq!(json["publishable_decision_summary"], Value::Null);
        assert!(json.get("publishable_verification_bullets").is_none());
        assert_eq!(
            serde_json::from_value::<AtomicChangelogEntry>(json).unwrap(),
            redacted
        );
    }

    #[test]
    fn an_absent_publishable_field_written_before_override_encoding_stays_empty() {
        let mut raw = serde_json::json!({
            "schema_version": 48,
            "changelog_entries": {
                "Round 7": {
                    "decision_summary": "audit",
                    "changes_bullets": ["audit change"],
                    "publishable_decision_summary": "audit"
                }
            }
        });
        migrate_publishable_absent_is_empty(&mut raw);
        let e: AtomicChangelogEntry =
            serde_json::from_value(raw["changelog_entries"]["Round 7"].clone()).unwrap();
        assert_eq!(e.publishable_decision_summary.as_deref(), Some("audit"));
        assert!(
            e.publishable_changes_bullets.is_empty(),
            "a publishable half redacted to nothing before v49 stays redacted"
        );
    }

    #[test]
    fn seal_order_reads_a_round_number_as_a_number() {
        // A label's round and a seq are one number line: a content id stamped 1001
        // seals after the label that opened with 1000, a pending one after all.
        let at = |seq: Option<u64>| AtomicChangelogEntry {
            seq,
            ..Default::default()
        };
        let mut ids = vec![
            ("E-00000000000000ff", None),
            ("Round 1000", None),
            ("E-0000000000000001", Some(1001)),
            ("Round 999", Some(999)),
            ("Round 10", None),
            ("Round 311y497", None),
        ];
        ids.sort_by_key(|(id, seq)| ledger_seq::order_key(id, &at(*seq)));
        let ids: Vec<&str> = ids.into_iter().map(|(id, _)| id).collect();
        assert_eq!(
            ids,
            [
                "Round 10",
                "Round 311y497",
                "Round 999",
                "Round 1000",
                "E-0000000000000001",
                "E-00000000000000ff"
            ]
        );
    }

    #[test]
    fn a_pending_entry_is_never_sealed() {
        let dir = TempDir::new().unwrap();
        let main = dir.path().join("workspace.atomic.json");
        let mut store = store_of(5);
        for n in 0..3u32 {
            store
                .changelog_entries
                .insert(format!("E-{n:016x}"), entry(100 + n));
        }
        store.ledger_layout = Some(LedgerLayout {
            segment_entries: 2,
            segments: Vec::new(),
        });
        store.save(&main).unwrap();
        let read = AtomicStore::load(&main).unwrap();
        let sealed: BTreeSet<&String> = read
            .ledger_layout
            .as_ref()
            .unwrap()
            .segments
            .iter()
            .flat_map(|s| s.ids.iter())
            .collect();
        assert_eq!(
            sealed.len(),
            4,
            "five ordered entries in segments of two seal four"
        );
        assert!(
            sealed.iter().all(|id| !id.starts_with("E-")),
            "a pending entry has no place in the order, so no segment holds it: {sealed:?}"
        );
        assert_eq!(read.changelog_entries, store.changelog_entries);
    }

    #[test]
    fn a_sealed_ledger_is_one_store_again_when_it_is_read() {
        let dir = TempDir::new().unwrap();
        let main = dir.path().join("workspace.atomic.json");
        let mut store = store_of(5);
        store.ledger_layout = Some(LedgerLayout {
            segment_entries: 2,
            segments: Vec::new(),
        });
        store.save(&main).unwrap();

        let on_disk: Value = serde_json::from_slice(&fs::read(&main).unwrap()).unwrap();
        assert_eq!(
            on_disk["changelog_entries"].as_object().unwrap().len(),
            1,
            "five entries in segments of two leave one in the main file"
        );
        assert_eq!(
            on_disk["ledger_layout"]["segments"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(dir.path().join("ledger/segment-0001.json").is_file());
        assert!(dir.path().join("ledger/segment-0002.json").is_file());

        let read = AtomicStore::load(&main).unwrap();
        assert_eq!(read.changelog_entries, store.changelog_entries);
        let first = &read.ledger_layout.as_ref().unwrap().segments[0];
        assert_eq!(
            first.ids,
            ["Round 1", "Round 2"]
                .into_iter()
                .map(String::from)
                .collect()
        );
    }

    #[test]
    fn a_save_rewrites_only_the_segment_whose_entry_changed() {
        let dir = TempDir::new().unwrap();
        let main = dir.path().join("workspace.atomic.json");
        let mut store = store_of(5);
        store.ledger_layout = Some(LedgerLayout {
            segment_entries: 2,
            segments: Vec::new(),
        });
        store.save(&main).unwrap();
        let second = dir.path().join("ledger/segment-0002.json");
        let before = fs::metadata(&second).unwrap().modified().unwrap();

        let mut read = AtomicStore::load(&main).unwrap();
        read.changelog_entries
            .get_mut("Round 1")
            .unwrap()
            .publishable_changes_bullets
            .clear();
        read.changelog_entries
            .insert("Round 6".to_string(), entry(6));
        read.save(&main).unwrap();

        assert_eq!(
            fs::metadata(&second).unwrap().modified().unwrap(),
            before,
            "a segment nothing changed in is not written"
        );
        let again = AtomicStore::load(&main).unwrap();
        assert_eq!(again.changelog_entries, read.changelog_entries);
        assert!(again.changelog_entries["Round 1"]
            .publishable_changes_bullets
            .is_empty());
    }

    #[test]
    fn a_segment_that_is_missing_or_changed_is_refused_by_name() {
        let dir = TempDir::new().unwrap();
        let main = dir.path().join("workspace.atomic.json");
        let mut store = store_of(3);
        store.ledger_layout = Some(LedgerLayout {
            segment_entries: 2,
            segments: Vec::new(),
        });
        store.save(&main).unwrap();
        let segment = dir.path().join("ledger/segment-0001.json");

        let mut bytes = fs::read(&segment).unwrap();
        bytes.extend_from_slice(b" ");
        fs::write(&segment, &bytes).unwrap();
        let err = AtomicStore::load(&main).unwrap_err();
        assert!(
            matches!(&err, AtomicStoreError::LedgerSegment { file, .. } if file == "ledger/segment-0001.json"),
            "{err}"
        );

        fs::remove_file(&segment).unwrap();
        let err = AtomicStore::load(&main).unwrap_err();
        assert!(
            matches!(err, AtomicStoreError::LedgerSegment { .. }),
            "{err}"
        );
    }

    #[test]
    fn a_store_with_no_layout_keeps_its_ledger_in_one_file() {
        let dir = TempDir::new().unwrap();
        let main = dir.path().join("workspace.atomic.json");
        let store = store_of(3);
        store.save(&main).unwrap();
        assert!(!dir.path().join("ledger").exists());
        assert_eq!(AtomicStore::load(&main).unwrap().changelog_entries.len(), 3);
    }
}
