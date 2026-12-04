//! Round 1316 — a round's verification reaches the frozen ledger as DATA, and
//! no wire into it accepts a verdict.
//!
//! The harm this closes was measured on this repository's own ledger on
//! 2026-09-03: of 1059 entries, 380 claim a run in their verification bullets —
//! a `verify.sh`, a `check-side-workspaces`, an `exit 0`, an `rc=0` — and 0
//! record one as data. The instance that makes it more than a formality is
//! Round 1313, whose last verification bullet claims a green root suite and a
//! green side gate for "the tree this commit carries", where at the moment that
//! sentence was written the root run had been started before the file under
//! test existed and the side gate had exited 1. The ledger is append-only, so
//! the false sentence is still there; a later session repaired the world to
//! match it, which is not a gate catching anything.
//!
//! WHAT THESE TESTS ARE FOR, and why they run the real binary: a field whose
//! value a caller can type is a claim in a new place, which is the defect
//! wearing the fix. So the load-bearing property is not "the field exists" but
//! "the verdict came out of the wrapper's record and could not have come from
//! anywhere else", and that is only observable at the wire.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

// THE REPOSITORY'S OWN ROOT HAS ONE RESOLVER AND IT IS `common::repo_root`
// (Round 1340). The law below reads THIS ledger, and a second `ancestors().nth`
// here is a second answer to "where is the tree" — the shape this repository
// pays for elsewhere by name. `use crate::common` and not `mod common`: this
// file is `#[path]`-loaded into `all.rs`, which declares the harness once.
use crate::common::repo_root;

fn cli_binary() -> &'static str {
    env!("CARGO_BIN_EXE_mnemosyne-cli")
}

fn run(workspace: &Path, args: &[&str]) -> std::process::Output {
    Command::new(cli_binary())
        .args(args)
        .current_dir(workspace)
        .output()
        .expect("cli exec")
}

fn read_store(ws: &Path) -> serde_json::Value {
    serde_json::from_str(
        &fs::read_to_string(ws.join("docs/.atomic/workspace.atomic.json")).unwrap(),
    )
    .unwrap()
}

fn git(ws: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(ws)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .expect("git exec");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn commit_all(ws: &Path, message: &str) {
    git(ws, &["add", "-A"]);
    git(ws, &["commit", "--quiet", "--no-verify", "-m", message]);
}

/// A record shaped exactly as the verification wrapper writes one: the `# cmd:`
/// header, the command's own output, and the `# verify: exit=` trailer.
///
/// The two marker strings come from the reader rather than being spelled here,
/// so this fixture cannot pass while disagreeing with the thing under test. That
/// the REAL wrapper writes those same bytes is a different question, and it is
/// answered by running it:
/// `verify_wrapper_smoke::every_record_the_wrapper_writes_states_the_verdict_it_returned`.
fn record(command: &str, exit_code: i64) -> String {
    format!(
        "# verify.sh 2026-09-09T00:00:00Z\n\
         {}{command}\n\
         # fresh=1\n\
         # cwd: /somewhere\n\
         \n\
         test result: ok. 12 passed; 0 failed\n\
         {}{exit_code}\n",
        mnemosyne_ops::VERIFY_RECORD_COMMAND,
        mnemosyne_ops::VERIFY_RECORD_VERDICT,
    )
}

fn write_workspace(ws: &Path) {
    fs::create_dir_all(ws.join("docs/.atomic")).unwrap();
    fs::create_dir_all(ws.join("logs")).unwrap();
    fs::write(
        ws.join("mnemosyne.toml"),
        "[workspace]\n[schema]\nentry_id_prefix = \"Round \"\n",
    )
    .unwrap();
    let atomic = serde_json::json!({
        "schema_version": mnemosyne_atomic::CURRENT_SCHEMA_VERSION,
        "sections": {},
        "changelog_entries": {},
    });
    fs::write(
        ws.join("docs/.atomic/workspace.atomic.json"),
        serde_json::to_string_pretty(&atomic).unwrap(),
    )
    .unwrap();
}

/// Verification prose that CLAIMS a run, in the shape the gate's predicate
/// recognises — which is the shape 380 entries of the real ledger are in.
fn write_prose(ws: &Path, claiming: bool) {
    fs::write(ws.join("changes.txt"), "- changed a thing\n").unwrap();
    fs::write(
        ws.join("verify.txt"),
        if claiming {
            "- the root suite through scripts/verify.sh: exit 0\n"
        } else {
            "- read the two call sites and the header above them\n"
        },
    )
    .unwrap();
}

/// Append one entry and give back the content id its receipt names (absent when
/// the append was refused). The ledger keys an entry by an id derived from its
/// body, so `label` goes into the decision prose: two appends with different
/// labels are two entries, never one refused as already frozen.
fn append(ws: &Path, label: &str, extra: &[&str]) -> (std::process::Output, Option<String>) {
    fs::write(
        ws.join("decision.txt"),
        format!("a round that ran its suite: {label}\n"),
    )
    .unwrap();
    let mut args = vec![
        "append-changelog-entry",
        "--decision-file",
        "decision.txt",
        "--changes-file",
        "changes.txt",
        "--verification-file",
        "verify.txt",
    ];
    args.extend_from_slice(extra);
    let out = run(ws, &args);
    let id = String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("target_id: "))
        .map(|id| id.trim().to_string());
    (out, id)
}

/// The content id of an append that must have succeeded.
fn landed(appended: (std::process::Output, Option<String>)) -> String {
    let (out, id) = appended;
    assert!(
        out.status.success(),
        "append failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    id.expect("a successful append names the entry it wrote")
}

/// Stamp the round on every pending entry. A ledger seals in round order and a
/// pending entry has no place in that order, so a fixture that seals its ledger
/// sequences each entry before it commits.
fn sequence(ws: &Path) {
    let out = run(ws, &["sequence-changelog-entries"]);
    assert!(
        out.status.success(),
        "sequence-changelog-entries: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// THE VERDICT IN THE LEDGER IS THE RECORD'S, VERBATIM.
///
/// Asserted against the record the fixture wrote rather than against literals
/// spelled in the assertion: a hand-typed expectation would pass whenever the
/// wire and the test made the same mistake, which is the whole failure mode.
#[test]
fn record_verification_files_exactly_what_the_wrappers_record_says() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    write_workspace(ws);
    write_prose(ws, true);
    let command = "cargo test --workspace --locked --no-fail-fast";
    fs::write(ws.join("logs/root.log"), record(command, 0)).unwrap();

    let id = landed(append(
        ws,
        "adopting",
        &["--record-verification", "logs/root.log"],
    ));

    let store = read_store(ws);
    let filed = store
        .pointer(&format!("/changelog_entries/{id}/verification_runs"))
        .expect("the entry files no verification run at all");
    assert_eq!(
        *filed,
        serde_json::json!([{
            "command": command,
            "exit_code": 0,
            "log": "root.log",
        }]),
        "the ledger's run is not the record's — a reader of this entry would \
         inherit a verdict this tree never reached"
    );
}

/// A ROUND THAT RAN TWO COMMANDS FILES TWO RUNS. The checklist a round follows
/// verifies with the root suite AND the separate-workspace gate, so a flag that
/// took one would make an entry that filed half its verification look exactly
/// like an entry that had run everything.
#[test]
fn record_verification_files_every_run_a_round_hands_it() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    write_workspace(ws);
    write_prose(ws, true);
    fs::write(
        ws.join("logs/root.log"),
        record("cargo test --workspace", 0),
    )
    .unwrap();
    fs::write(
        ws.join("logs/side.log"),
        record("scripts/check-side-workspaces.sh", 1),
    )
    .unwrap();

    let id = landed(append(
        ws,
        "adopting",
        &[
            "--record-verification",
            "logs/root.log",
            "--record-verification",
            "logs/side.log",
        ],
    ));

    let store = read_store(ws);
    let filed = store
        .pointer(&format!("/changelog_entries/{id}/verification_runs"))
        .and_then(|v| v.as_array())
        .expect("the entry files no verification run at all")
        .clone();
    assert_eq!(
        filed.len(),
        2,
        "only part of the round's verification landed"
    );
    // The RED one landed as red. A field that quietly dropped or normalised a
    // non-zero status would be a field that agrees with the round's prose by
    // construction, which is the property this whole thing exists to remove.
    assert_eq!(filed[1]["exit_code"], 1, "the red run did not land as red");
}

/// A KILLED RUN AND A GREEN ONE LOOK IDENTICAL UP TO THE TRAILER.
///
/// The wrapper seals its record on the way out, so a record with no trailer is
/// one whose wrapper never reached its own end. Reading that as anything files
/// a verdict nobody reached — which is the defect, restated in the field meant
/// to close it.
#[test]
fn a_record_whose_wrapper_never_finished_is_refused() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    write_workspace(ws);
    write_prose(ws, true);
    let full = record("cargo test --workspace", 0);
    let truncated = full
        .lines()
        .filter(|l| !l.starts_with(mnemosyne_ops::VERIFY_RECORD_VERDICT))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(ws.join("logs/killed.log"), truncated).unwrap();

    let (out, _) = append(
        ws,
        "adopting",
        &["--record-verification", "logs/killed.log"],
    );
    let said =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "an unsealed record was filed as a verdict: {said}"
    );
    assert!(
        said.contains("never reached its own end"),
        "the refusal does not say what is wrong with the record: {said}"
    );
    assert!(
        !ws.join("docs/.atomic/workspace.atomic.json").exists()
            || read_store(ws)["changelog_entries"]
                .as_object()
                .is_some_and(serde_json::Map::is_empty),
        "the append was refused and the entry landed anyway"
    );
}

/// A record naming no command is a status with nothing to attach it to.
#[test]
fn a_record_that_names_no_command_is_refused() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    write_workspace(ws);
    write_prose(ws, true);
    fs::write(
        ws.join("logs/headless.log"),
        format!("{}0\n", mnemosyne_ops::VERIFY_RECORD_VERDICT),
    )
    .unwrap();

    let (out, _) = append(
        ws,
        "adopting",
        &["--record-verification", "logs/headless.log"],
    );
    let said =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a record naming no command was filed: {said}"
    );
}

/// The field is opt-in, and an entry that did not ask for it carries no key —
/// so "this entry files no run" stays readable as itself.
#[test]
fn an_append_that_does_not_ask_files_no_run() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    write_workspace(ws);
    write_prose(ws, false);

    landed(append(ws, "adopting", &[]));
    let raw = fs::read_to_string(ws.join("docs/.atomic/workspace.atomic.json")).unwrap();
    assert!(
        !raw.contains("verification_runs"),
        "an entry that filed no run still writes the key: {raw}"
    );
}

fn validated(ws: &Path) -> (bool, String) {
    let out = run(ws, &["validate-workspace"]);
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

/// A workspace whose COMMITTED ledger has adopted the record: one entry, filed
/// with its run, already in history. That is the state in which the gate binds,
/// and every case below starts from it so that none of them turns out to be
/// testing the adoption rule by accident.
fn adopted(ws: &Path) {
    write_workspace(ws);
    write_prose(ws, true);
    fs::write(
        ws.join("logs/root.log"),
        record("cargo test --workspace", 0),
    )
    .unwrap();
    git(ws, &["init", "--quiet"]);
    commit_all(ws, "baseline");
    landed(append(
        ws,
        "adopting",
        &["--record-verification", "logs/root.log"],
    ));
    commit_all(ws, "the round that adopted the record");
}

/// THE GATE, ON THE ARM THAT NEEDS NO COMMIT: an entry this tree is ADDING that
/// claims a run in prose and files none.
///
/// The two cases run from the SAME fixture state on purpose, and the green one
/// is what makes the red one worth anything — same tree, same prose, same gate,
/// and the only difference is whether the round filed what it claims. A red with
/// no green beside it is a gate that might be rejecting the fixture.
#[test]
fn an_uncommitted_entry_that_claims_a_run_and_files_none_is_rejected() {
    let green = TempDir::new().unwrap();
    adopted(green.path());
    landed(append(
        green.path(),
        "next",
        &["--record-verification", "logs/root.log"],
    ));
    let (ok, said) = validated(green.path());
    assert!(ok, "an entry that filed its run was rejected: {said}");

    let red = TempDir::new().unwrap();
    adopted(red.path());
    let id = landed(append(red.path(), "next", &[]));
    let (ok, said) = validated(red.path());
    assert!(
        !ok,
        "an entry claiming a run it does not file was accepted: {said}"
    );
    assert!(
        said.contains(&format!("{id}:")),
        "the rejection does not name the entry: {said}"
    );
}

/// THE SPELLINGS THIS REPOSITORY'S OWN ROUNDS WRITE THEIR VERDICTS IN.
///
/// Round 1340's subject. The predicate knew four literals and the ledger writes
/// neither of the two shapes its rounds actually use: a tally, and the wrapper's
/// own sealed `exit=<n>` with an equals sign. An entry saying `2228 passed, 0
/// failed` and filing nothing walked through this gate in silence. Each case
/// here is one of those spellings, put to the wire that ships.
#[test]
fn a_verdict_written_as_a_tally_or_a_sealed_exit_is_a_claim() {
    for prose in [
        "- THE ROOT POPULATION. `cargo test --workspace`: 2228 passed, 0 failed\n",
        "- the whole suite through the wrapper, sealed as `exit=0`\n",
        "- the side gate came back `exit code 0` over both workspaces\n",
    ] {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();
        adopted(ws);
        fs::write(ws.join("verify.txt"), prose).unwrap();
        let id = landed(append(ws, "next", &[]));
        let (ok, said) = validated(ws);
        assert!(
            !ok && said.contains(&format!("{id}:")),
            "a verdict written as `{}` claimed no run: {said}",
            prose.trim()
        );
    }
}

/// AND PROSE THAT REACHES NO VERDICT STILL CLAIMS NOTHING, which is what keeps
/// the widening above from being "every entry is a claimant". The population has
/// to be able to exclude, or the gate is a tax rather than a question.
#[test]
fn prose_that_names_no_status_and_no_tally_claims_no_run() {
    for prose in [
        "- read the two call sites and the header above them\n",
        "- the gate would exit rather than guess, which is the shape wanted here\n",
        "- every injection passed through the port and none reached the judge\n",
    ] {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();
        adopted(ws);
        fs::write(ws.join("verify.txt"), prose).unwrap();
        landed(append(ws, "next", &[]));
        let (ok, said) = validated(ws);
        assert!(
            ok,
            "prose reaching no verdict was asked for a record: `{}`: {said}",
            prose.trim()
        );
    }
}

/// AN ENTRY THAT FILED A RECORD IS IN THE POPULATION, WHATEVER ITS PROSE SAYS.
///
/// The other half of Round 1340, and the one that makes a disagreement between
/// the two numbers on the report line arithmetically impossible: filing a record
/// IS claiming a run, because the record carries the command and the status it
/// sealed. Reading the claim only out of the prose let the line say `20 file
/// one` while the store held 24, and a reach that under-reports the very thing
/// it is counting is an instrument nobody can check the store with.
#[test]
fn a_filed_record_counts_as_a_claim_however_the_prose_reads() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    adopted(ws);
    fs::write(
        ws.join("verify.txt"),
        "- read the two call sites and the header above them\n",
    )
    .unwrap();
    landed(append(
        ws,
        "next",
        &["--record-verification", "logs/root.log"],
    ));
    let measured = record_line(ws);
    assert!(
        measured.contains("1 uncommitted"),
        "an entry that filed its run is outside the population that counts \
         records: {measured}"
    );
}

/// THE DRIFT INSTRUMENT, PUT TO THE REAL LEDGER — the half of Round 1340 that
/// keeps the vocabulary derived rather than chosen.
///
/// An entry that FILES a record demonstrably ran something, so its prose is a
/// sample of how this repository writes a verdict. If the predicate cannot
/// recognise that prose, the vocabulary has drifted from the population — which
/// is exactly what had happened: four of twenty-four, Round 1316's own entry
/// among them, and nothing said so. The population grows every time a round
/// files a record, so this law gets stricter on its own.
///
/// ASKED OF THE PROSE ALONE, deliberately: `verification_records` also counts an
/// entry that filed a record whatever its prose says, and asking THAT here would
/// be a test of the floor rather than of the vocabulary — green for the very
/// reason the drift is invisible.
#[test]
fn every_entry_that_files_a_record_is_recognised_as_claiming_one() {
    let store: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(repo_root().join("docs/.atomic/workspace.atomic.json"))
            .expect("this repository's own store can be read"),
    )
    .expect("the store parses");
    let entries = store["changelog_entries"]
        .as_object()
        .expect("the store has changelog entries");
    let mut filing = 0usize;
    let mut unrecognised: Vec<&str> = Vec::new();
    for (id, entry) in entries {
        let files_one = entry["verification_runs"]
            .as_array()
            .is_some_and(|runs| !runs.is_empty());
        if !files_one {
            continue;
        }
        filing += 1;
        let bullets: Vec<String> = entry["verification_bullets"]
            .as_array()
            .map(|bs| {
                bs.iter()
                    .filter_map(|b| b.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if !mnemosyne_ops::validate::claims_a_run(&bullets) {
            unrecognised.push(id);
        }
    }
    assert!(
        filing > 0,
        "no entry of this ledger files a verification run — this law has nothing \
         to measure, which is not the same as a clean answer"
    );
    assert!(
        unrecognised.is_empty(),
        "{} of {filing} entry(ies) that FILE a verification record write their \
         verdict in a spelling `claims_a_run` does not know, so an entry writing \
         it that way and filing NOTHING would pass this gate in silence: {:?}",
        unrecognised.len(),
        unrecognised
    );
}

/// THE ARM THAT NEEDS NO HOOK. A consumer who never installed the pre-commit
/// hook still gets every round checked, on the push that lands it — the entry
/// the TIP COMMIT added, judged against the history it was written on top of.
#[test]
fn an_entry_the_tip_commit_added_without_its_run_is_caught_after_the_commit() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    adopted(ws);

    let id = landed(append(ws, "next", &[]));
    commit_all(ws, "a round that claims a run and files none");

    let (ok, said) = validated(ws);
    assert!(
        !ok,
        "the entry landed in a commit and nothing said so: {said}"
    );
    assert!(
        said.contains(&format!("{id}:")),
        "the rejection does not name the entry: {said}"
    );
}

/// The one line `validate-workspace` prints about this check, or empty.
fn record_line(ws: &Path) -> String {
    let out = run(ws, &["validate-workspace"]);
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find(|l| l.starts_with("verification records:"))
        .unwrap_or_default()
        .to_string()
}

/// EVERY WAY OF FINDING NOTHING HAS ITS OWN NAME IN THE OUTPUT.
///
/// A verdict of "no violations" is worth what the reach behind it is worth, and
/// this check has three ways of finding nothing — two of which are not "nothing
/// is wrong". Round 979 shipped the census check reporting only violations, so
/// a workspace that had never installed a hook read exactly like one the gate
/// had just cleared; that silence is what this asserts against here, before it
/// can happen a second time.
#[test]
fn each_state_of_the_check_says_which_one_it_is() {
    let mut said = Vec::new();

    // Not adopted: nothing in the committed ledger files a run.
    let bare = TempDir::new().unwrap();
    write_workspace(bare.path());
    write_prose(bare.path(), true);
    git(bare.path(), &["init", "--quiet"]);
    commit_all(bare.path(), "baseline");
    landed(append(bare.path(), "adopting", &[]));
    said.push(("not adopted", record_line(bare.path())));

    // Undecidable: no repository at all, so which entries this commit adds
    // cannot be known and nothing is judged.
    let nogit = TempDir::new().unwrap();
    write_workspace(nogit.path());
    write_prose(nogit.path(), true);
    fs::write(
        nogit.path().join("logs/root.log"),
        record("cargo test --workspace", 0),
    )
    .unwrap();
    landed(append(
        nogit.path(),
        "adopting",
        &["--record-verification", "logs/root.log"],
    ));
    said.push(("no git", record_line(nogit.path())));

    // Measured: adopted, with an entry in reach.
    let live = TempDir::new().unwrap();
    adopted(live.path());
    landed(append(
        live.path(),
        "next",
        &["--record-verification", "logs/root.log"],
    ));
    let measured = record_line(live.path());
    assert!(
        measured.contains("1 uncommitted"),
        "the measured state does not report the population it read: {measured}"
    );
    said.push(("measured", measured));

    for (what, line) in &said {
        assert!(
            !line.is_empty(),
            "`{what}`: validate-workspace says nothing about this check, so a \
             reader cannot tell a clean tree from one where it never ran"
        );
    }
    for (i, (what_a, a)) in said.iter().enumerate() {
        for (what_b, b) in said.iter().skip(i + 1) {
            assert_ne!(
                a, b,
                "`{what_a}` and `{what_b}` are different states and say the same \
                 thing, so the line does not distinguish them"
            );
        }
    }
}

/// A RULE CANNOT BIND A ROUND THAT RAN BEFORE IT EXISTED, and the ledger is
/// append-only, so a gate that reached backwards would state a violation nobody
/// is able to fix. The 380 entries this debt was measured on claim runs in prose
/// and predate the field entirely.
///
/// Two ways backwards, both closed here: the round that ADOPTS the record must
/// not be judged by the rule it is introducing, and neither must whatever the
/// tip commit happened to be carrying when it did.
#[test]
fn adoption_does_not_reach_back_to_what_was_already_written() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    write_workspace(ws);
    write_prose(ws, true);
    fs::write(
        ws.join("logs/root.log"),
        record("cargo test --workspace", 0),
    )
    .unwrap();
    git(ws, &["init", "--quiet"]);
    commit_all(ws, "baseline");

    // A round from before the record existed: claims a run, files none, and is
    // now frozen in the tip commit.
    let before = landed(append(ws, "before the record", &[]));
    commit_all(ws, "a round from before the record existed");
    let (ok, said) = validated(ws);
    assert!(
        ok,
        "a ledger that has never filed a run was failed for not filing one: {said}"
    );
    assert!(
        said.contains("has not adopted the record"),
        "the stand-down is silent, so 'nothing wrong' and 'nothing checked' print \
         the same clean: {said}"
    );

    // The adopting round, in the working tree. It files its own run — and the
    // frozen entry the tip commit carries must not become a violation for it.
    landed(append(
        ws,
        "adopting",
        &["--record-verification", "logs/root.log"],
    ));
    let (ok, said) = validated(ws);
    assert!(
        ok,
        "adopting the record made the previous round's frozen entry a violation, \
         which is a finding nobody can act on: {said}"
    );
    assert!(
        !said.contains(&format!("{before}:")),
        "the gate named a frozen entry written before the rule: {said}"
    );

    // AND THE OTHER ARM, which is the one a single-armed rule gets wrong. An
    // entry that rides along in the SAME COMMIT as the adoption was also written
    // before the record existed — HEAD~1 is what it was authored on top of, and
    // HEAD~1 had adopted nothing. A gate that asked only "does the ledger file a
    // run now" would answer yes here and turn a frozen entry into a finding.
    let rode_along = landed(append(ws, "next", &[]));
    commit_all(ws, "the adoption, and a round that rode along with it");
    let (ok, said) = validated(ws);
    assert!(
        ok,
        "an entry that landed in the adopting commit itself was judged by the \
         rule that commit introduced: {said}"
    );
    assert!(
        !said.contains(&format!("{rode_along}:")),
        "the gate named an entry written before its own arm had adopted the \
         record: {said}"
    );
}

/// The sealed segment files a workspace's committed ledger has, by name.
fn sealed_segments(ws: &Path) -> Vec<String> {
    let dir = ws.join("docs/.atomic/ledger");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// A SEALED LEDGER IS STILL THE WHOLE LEDGER AT EVERY REVISION THE CHECK READS.
///
/// Round 1345's subject. The check asks git which entries HEAD and HEAD~1 held,
/// and it read each revision's main file alone; once a store seals its ledger
/// (Round 1344) the main file holds only the open tail. Both directions of that
/// misreading are put to the wire here, from one workspace sealed at two entries:
///
/// 1. a frozen entry written before the record existed, now in a segment, must
///    stay out of reach rather than be judged as if this commit were adding it;
/// 2. a ledger whose only recorded runs are sealed has still adopted the record,
///    so an entry the tip commit adds without its run is caught.
#[test]
fn a_sealed_ledger_is_read_whole_at_every_revision() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    write_workspace(ws);
    write_prose(ws, true);
    fs::write(
        ws.join("logs/root.log"),
        record("cargo test --workspace", 0),
    )
    .unwrap();
    git(ws, &["init", "--quiet"]);
    commit_all(ws, "baseline");

    // A round from before the record, then the adopting round and one after it.
    // Each is sequenced before it commits: only an entry with a round seals.
    landed(append(ws, "before the record", &[]));
    sequence(ws);
    commit_all(ws, "a round from before the record existed");
    for label in ["adopting", "next"] {
        landed(append(
            ws,
            label,
            &["--record-verification", "logs/root.log"],
        ));
        sequence(ws);
        commit_all(ws, label);
    }
    let out = run(
        ws,
        &[
            "set-ledger-segmentation",
            "--entries",
            "2",
            "--reason",
            "seal the fixture's ledger",
        ],
    );
    assert!(
        out.status.success(),
        "set-ledger-segmentation: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    commit_all(ws, "seal the ledger");
    assert_eq!(
        sealed_segments(ws).len(),
        1,
        "the fixture did not seal, so nothing below reads a segment"
    );

    // Direction 1: the sealed pre-record entry is frozen history, not an addition.
    let (ok, said) = validated(ws);
    assert!(
        ok,
        "sealing the ledger made a frozen entry a violation: {said}"
    );
    let line = record_line(ws);
    assert!(
        line.contains("0 uncommitted") && line.contains("3 older than this check walks"),
        "the sealed entries were not read as committed: {line}"
    );

    // Direction 2: seal the recorded rounds too, so the open tail files no run.
    write_prose(ws, false);
    for label in ["later one", "later two"] {
        landed(append(ws, label, &[]));
        sequence(ws);
    }
    commit_all(ws, "two rounds that claim no run");
    assert_eq!(
        sealed_segments(ws).len(),
        2,
        "the recorded rounds were not sealed, so direction 2 proves nothing"
    );
    let (ok, said) = validated(ws);
    assert!(ok, "rounds that claim no run were rejected: {said}");

    write_prose(ws, true);
    let id = landed(append(ws, "claims a run", &[]));
    sequence(ws);
    commit_all(ws, "a round that claims a run and files none");
    let (ok, said) = validated(ws);
    assert!(
        !ok,
        "the record was adopted in a sealed segment and the tip commit's entry \
         that files no run passed: {said}"
    );
    assert!(
        said.contains(&format!("{id}:")),
        "the rejection does not name the entry: {said}"
    );
}

/// THE CHECK READS THE SAME COMMITTED STORE INSIDE A GIT HOOK AS AT A SHELL.
///
/// Round 1346's subject. A hook in a linked worktree runs with `GIT_DIR`
/// exported, from the top of the work tree; the check asks git from the store's
/// own directory, and with `GIT_DIR` inherited git took that directory as the top
/// of the work tree, found no store at HEAD and printed UNDECIDABLE on every
/// commit the pre-commit hook judged. Both spellings are put to the wire: the
/// absolute one a linked worktree's hook gets and a relative `.git` as a caller
/// may set it. The shell run without the variable is the control: the same tree,
/// the same line.
#[test]
fn the_check_reads_the_committed_store_under_a_hooks_git_dir() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    adopted(ws);
    landed(append(
        ws,
        "next",
        &["--record-verification", "logs/root.log"],
    ));

    let control = record_line(ws);
    assert!(
        control.contains("1 uncommitted"),
        "the control does not measure the entry, so the hook runs below prove \
         nothing: {control}"
    );
    let absolute = ws.join(".git");
    for git_dir in [absolute.as_os_str(), std::ffi::OsStr::new(".git")] {
        let out = Command::new(cli_binary())
            .arg("validate-workspace")
            .current_dir(ws)
            .env("GIT_DIR", git_dir)
            .output()
            .expect("cli exec");
        let line = String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|l| l.starts_with("verification records:"))
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            line, control,
            "with GIT_DIR={git_dir:?} the check read another committed store than \
             the shell does"
        );
    }
}
