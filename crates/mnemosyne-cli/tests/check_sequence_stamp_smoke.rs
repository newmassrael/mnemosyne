//! `check-sequence-stamp` (Round 1349): a committer that stamps a tree another
//! step already validated proves, against git, that the stamp is ALL it added. The
//! store in the index is compared with the store a revision committed; the exit
//! code is the verdict (0 a stamp, 1 not a stamp, 2 cannot tell).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn cli_binary() -> &'static str {
    env!("CARGO_BIN_EXE_mnemosyne-cli")
}

/// Git, run in `ws` and nowhere else: an outer repository's hook environment
/// (`GIT_DIR`, `GIT_INDEX_FILE`) must not leak into the fixture.
fn isolated(command: &mut Command, ws: &Path) {
    command
        .current_dir(ws)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
}

fn run(ws: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(cli_binary());
    command.args(args);
    isolated(&mut command, ws);
    command.output().expect("run mnemosyne-cli")
}

fn git(ws: &Path, args: &[&str]) {
    let mut command = Command::new("git");
    command.args([
        "-c",
        "user.name=fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
    ]);
    command.args(args);
    isolated(&mut command, ws);
    let out = command.output().expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", text(&out.stderr));
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

const STORE: &str = "docs/.atomic/workspace.atomic.json";

/// A committed workspace whose ledger holds the label `Round 3a` (so the high
/// water is 3) and two pending entries; returns their content ids.
fn committed_workspace() -> (TempDir, String, String) {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    fs::create_dir_all(ws.join("docs/.atomic")).unwrap();
    fs::write(ws.join("mnemosyne.toml"), "[workspace]\n").unwrap();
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
        ws.join(STORE),
        serde_json::to_string_pretty(&store).unwrap(),
    )
    .unwrap();
    fs::write(ws.join("changes.txt"), "- a change\n").unwrap();
    fs::write(ws.join("verify.txt"), "- a check\n").unwrap();
    let first = append(ws, "the first decision");
    let second = append(ws, "the second decision");
    git(ws, &["init", "-q"]);
    git(ws, &["add", "-A"]);
    git(ws, &["commit", "-q", "-m", "the landed tree"]);
    (tmp, first, second)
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
    stdout
        .lines()
        .find_map(|l| l.strip_prefix("target_id: "))
        .unwrap_or_else(|| panic!("the receipt names no target_id: {stdout}"))
        .trim()
        .to_string()
}

#[test]
fn a_staged_stamp_is_proved_against_the_commit_it_stamps() {
    let (tmp, first, second) = committed_workspace();
    let ws = tmp.path();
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

    // Not staged yet: the index still holds the commit's store, so nothing was
    // stamped there.
    let out = run(ws, &["check-sequence-stamp", "--against", "HEAD"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(
        text(&out.stdout).contains("nothing was stamped"),
        "{}",
        text(&out.stdout)
    );

    git(ws, &["add", STORE]);
    let out = run(ws, &["check-sequence-stamp", "--against", "HEAD"]);
    let said = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{said}{}", text(&out.stderr));
    assert!(said.contains("a stamp of 2 entries"), "{said}");
    assert!(said.contains(&format!("{second} -> Round 4")), "{said}");
    assert!(said.contains(&format!("{first} -> Round 5")), "{said}");

    let out = run(ws, &["check-sequence-stamp", "--against", "HEAD", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let verdict: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(verdict["verdict"], "stamp");
    assert_eq!(
        verdict["stamped"],
        serde_json::json!([
            {"entry_id": second, "seq": 4},
            {"entry_id": first, "seq": 5},
        ])
    );
}

#[test]
fn more_than_a_stamp_is_named_and_an_unreadable_side_cannot_tell() {
    let (tmp, first, _) = committed_workspace();
    let ws = tmp.path();
    let out = run(ws, &["sequence-changelog-entries", "--entry", &first]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let added = append(ws, "a decision the stamp did not make");
    git(ws, &["add", STORE]);
    let out = run(ws, &["check-sequence-stamp", "--against", "HEAD"]);
    let said = text(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{said}{}", text(&out.stderr));
    assert!(
        said.contains(&format!("entry `{added}` was added")),
        "{said}"
    );

    for args in [
        &["check-sequence-stamp", "--against", "no-such-revision"][..],
        &["check-sequence-stamp"][..],
    ] {
        let out = run(ws, args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        assert!(
            text(&out.stderr).contains("cannot tell"),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
}
