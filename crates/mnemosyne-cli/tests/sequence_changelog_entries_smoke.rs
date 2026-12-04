//! The sequencer's command line (Round 1349): an append takes no id, and
//! `sequence-changelog-entries` stamps each pending entry's round once, in the
//! order it is given, from the ledger's high water up. It refuses what it cannot
//! stamp and writes nothing when there is nothing to stamp.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn cli_binary() -> &'static str {
    env!("CARGO_BIN_EXE_mnemosyne-cli")
}

fn run(ws: &Path, args: &[&str]) -> Output {
    Command::new(cli_binary())
        .args(args)
        .current_dir(ws)
        .output()
        .expect("run mnemosyne-cli")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A workspace whose ledger holds one legacy sub-round label, `Round 3a`: a
/// key filed before content ids, with no seq. Its number counts toward the high
/// water, so the first stamp is round 4.
fn workspace() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    fs::create_dir_all(ws.join("docs/.atomic")).unwrap();
    fs::write(
        ws.join("mnemosyne.toml"),
        "[workspace]
",
    )
    .unwrap();
    let store = serde_json::json!({
        "schema_version": mnemosyne_atomic::CURRENT_SCHEMA_VERSION,
        "sections": {},
        "changelog_entries": {
            "Round 3a": {
                "decision_summary": "a sub-round label",
                "changes_bullets": ["a change"],
                "verification_bullets": ["a check"]
            }
        },
    });
    fs::write(
        ws.join("docs/.atomic/workspace.atomic.json"),
        serde_json::to_string_pretty(&store).unwrap(),
    )
    .unwrap();
    fs::write(ws.join("changes.txt"), "- a change\n").unwrap();
    fs::write(ws.join("verify.txt"), "- a check\n").unwrap();
    tmp
}

/// Appends an entry whose decision is `decision` and returns its content id.
fn append(ws: &Path, decision: &str) -> String {
    let file = format!("decision-{}.txt", decision.replace(' ', "-"));
    fs::write(ws.join(&file), format!("{decision}\n")).unwrap();
    let out = run(
        ws,
        &[
            "append-changelog-entry",
            "--decision-file",
            &file,
            "--changes-file",
            "changes.txt",
            "--verification-file",
            "verify.txt",
        ],
    );
    assert!(out.status.success(), "append failed: {}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let id = stdout
        .lines()
        .find_map(|l| l.strip_prefix("target_id: "))
        .unwrap_or_else(|| panic!("the receipt names no target_id: {stdout}"))
        .trim()
        .to_string();
    assert!(
        id.starts_with("E-"),
        "an appended entry is keyed by a content id: {id}"
    );
    id
}

fn seq_of(ws: &Path, id: &str) -> Option<u64> {
    let store: serde_json::Value =
        serde_json::from_slice(&fs::read(ws.join("docs/.atomic/workspace.atomic.json")).unwrap())
            .unwrap();
    store["changelog_entries"][id]["seq"].as_u64()
}

#[test]
fn an_append_refuses_a_caller_supplied_id() {
    let tmp = workspace();
    let ws = tmp.path();
    fs::write(ws.join("decision.txt"), "a decision\n").unwrap();
    let out = run(
        ws,
        &[
            "append-changelog-entry",
            "--entry-id",
            "Round 9",
            "--decision-file",
            "decision.txt",
            "--changes-file",
            "changes.txt",
            "--verification-file",
            "verify.txt",
        ],
    );
    assert!(!out.status.success(), "an id the caller chose was accepted");
    assert!(
        text(&out.stderr).contains("--entry-id was retired"),
        "{}",
        text(&out.stderr)
    );
    assert!(
        !text(&fs::read(ws.join("docs/.atomic/workspace.atomic.json")).unwrap())
            .contains("Round 9"),
        "a refused append wrote the store"
    );
}

#[test]
fn named_entries_are_stamped_in_order_once_and_never_again() {
    let tmp = workspace();
    let ws = tmp.path();
    let first = append(ws, "the first decision");
    let second = append(ws, "the second decision");
    assert_eq!(seq_of(ws, &first), None, "an appended entry is pending");

    // Named out of key order on purpose: the order given is the order stamped.
    let out = run(
        ws,
        &[
            "sequence-changelog-entries",
            "--entry",
            &second,
            "--entry",
            &first,
        ],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains(&format!("{second} -> Round 4")), "{said}");
    assert!(said.contains(&format!("{first} -> Round 5")), "{said}");
    assert_eq!(seq_of(ws, &second), Some(4));
    assert_eq!(seq_of(ws, &first), Some(5));

    // A re-run names what it found and rewrites nothing.
    let before = fs::read(ws.join("docs/.atomic/workspace.atomic.json")).unwrap();
    let out = run(
        ws,
        &["sequence-changelog-entries", "--entry", &first, "--json"],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let receipt: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(receipt["stamped"], serde_json::json!([]));
    assert_eq!(
        receipt["already"],
        serde_json::json!([{"entry_id": first, "seq": 5}])
    );
    assert_eq!(receipt["written"], serde_json::json!(false));
    let out = run(ws, &["sequence-changelog-entries"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("nothing pending; store not written"),
        "{}",
        text(&out.stdout)
    );
    assert_eq!(
        fs::read(ws.join("docs/.atomic/workspace.atomic.json")).unwrap(),
        before,
        "a run with nothing to stamp wrote the store"
    );
}

#[test]
fn the_sequencer_refuses_a_label_and_an_unknown_id() {
    let tmp = workspace();
    let ws = tmp.path();
    let pending = append(ws, "a pending decision");
    for (named, expected) in [
        ("Round 3a", "legacy label"),
        ("E-0000000000000000", "not in the atomic store"),
    ] {
        let out = run(ws, &["sequence-changelog-entries", "--entry", named]);
        assert!(!out.status.success(), "{named} was stamped");
        assert!(
            text(&out.stderr).contains(expected),
            "{named}: {}",
            text(&out.stderr)
        );
    }
    assert_eq!(
        seq_of(ws, &pending),
        None,
        "a refused run stamped something"
    );
}
