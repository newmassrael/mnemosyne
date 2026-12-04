# `mnemosyne.toml` Schema Guide

A project adopts Mnemosyne by placing `mnemosyne.toml` at the workspace
root. Discovery walks upward from CWD looking for the file, identical
to git's pattern.

## Minimal config

```toml
[workspace]
# root override + external-spec mirror provenance only (optional)

[schema]
changelog_titles = ["Changelog"]
entry_id_prefix = "Round "

[style]
locale = "en"
```

This is the form a typical Mnemosyne-native project uses: the atomic
store sidecar (`docs/.atomic/workspace.atomic.json`) is the single
directly-validated source of truth (post Round 400 the markdown-doc
model and GENERATED.md were removed).

## Sections

### `[workspace]`

| Key | Type | Required | Meaning |
|---|---|---|---|
| `root` | path | no | override workspace root (relative to config file) |
| `spec_source` | table | no | external-spec mirror provenance (RFC-002 FR-2) |

### `[schema]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `changelog_titles` | list of strings | `["Changelog"]` | heading titles that open a `## Changelog` block |
| `entry_id_prefix` | string | `"Round "` | prefix that opens a ChangelogEntry top bullet; `{prefix}{seq}` cites a ledger entry by its round (Round 1349) |

Common prefix presets:

- `"Round "` — Mnemosyne self-application
- `"ADR-"` — Architectural Decision Records
- `"RFC-"` — RFC-style projects
- `"OQ-"` — Open Questions logs

### `[style]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `locale` | string | `"en"` | sentence-boundary handler |
| `thresholds.max_paragraph_length` | int | 1000 | T3 warn |
| `thresholds.max_sentence_length` | int | 200 | T3 warn |
| `thresholds.max_section_body_length` | int | 5000 | T4 info |
| `thresholds.boilerplate_repetition_jaccard` | float | 0.7 | T3 |

### `[terminology]`

```toml
[terminology.glossary]
"Salsa" = ["salsa"]
"bi-temporal" = ["bitemporal"]
```

Maps a canonical form to a list of non-canonical variants for the
`terminology_consistency` rule. Empty section disables the rule.

### `[atomic]` (optional)

| Key | Type | Default | Meaning |
|---|---|---|---|
| `sidecar_path` | path | `"docs/.atomic/workspace.atomic.json"` | atomic store JSON location |

The store at that path refuses a key it does not model, at every depth, and
names where it is (`json shape at \`inventory_entries.REQ-1\`: unknown field
\`acceptance_criteria\``). There is no extending an entry with a field of your own — such
a key used to load, stay invisible to every read, and vanish on the next
unrelated write at exit 0. A field the store should hold is a schema change.

### `[[orphan_ledger]]` (Round 253 + 254)

Per-workspace registration of known-stale cross-refs. Each row is a
table of arrays. `reason` is required — silent suppression is not
allowed.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `kind` | enum | `"markdown_ref"` | `markdown_ref` / `atomic_entry_ref` / `atomic_section_ref` (Round 254) |
| `doc` | string | (required) | source doc path (workspace-relative); `"<atomic-changelog>"` or `"<atomic-section>"` for atomic kinds |
| `from` | string | (required) | section_id (or entry_id for `atomic_entry_ref`) authoring the ref |
| `to` | string | (required) | section_id the ref points to (without leading `§`) |
| `reason` | string | (required) | why this orphan is acceptable; for scope-correction carry, point at the Round entry |
| `since` | string | (required) | when registered (free-form date or round id) |

**Round 253** introduced `markdown_ref` kind — markdown body cross-ref
orphans (e.g. cross-doc placeholder targets pending authoring). The
ledger composes (set-union) with the binary's `KNOWN_STALE_ORPHANS`
const for self-application.

**Round 254** added `atomic_entry_ref` and `atomic_section_ref` kinds
to cover atomic-internal orphans introduced by Round 169 dogfood-switch
ratify. Use these when a doc/section removal from `workspace.docs`
leaves prior `ChangelogEntry.impact_refs` or `Section.impact_scope`
pointing at now-missing atomic IDs. See `frozen-ledger` and
`anti-patterns` concepts for the textbook scope-correction path.

```toml
# Markdown body orphan (Round 253 default)
[[orphan_ledger]]
doc = "ARCHITECTURE.md"
from = "11/11.5"
to = "6.2.6"
reason = "Cross-doc to RFC §6.2.6, target pending authoring"
since = "2026-05-08"

# Atomic-internal ChangelogEntry impact_ref orphan (Round 254)
[[orphan_ledger]]
kind = "atomic_entry_ref"
doc = "<atomic-changelog>"
from = "Round 1"
to = "watching-zenoh"
reason = "Round 7 scope correction: README removed from workspace.docs"
since = "Round 7"

# Atomic-internal Section impact_scope orphan (Round 254)
[[orphan_ledger]]
kind = "atomic_section_ref"
doc = "<atomic-section>"
from = "some-section/sub-id"
to = "removed-target-id"
reason = "Round N scope correction; target was in removed doc"
since = "Round N"
```

Set-equality drift catch: `validate-workspace` reports `new=+M` when a
new orphan appears (must be ledgered or fixed) and `resolved=-K` when
a ledgered ref is later fixed in source (entry should be deleted from
the ledger).

## Conventions for new projects

If you're standing up a new Mnemosyne project, these defaults work:

```toml
[workspace]
# root override only (optional)

[schema]
changelog_titles = ["Changelog"]
entry_id_prefix = "Round "

[style]
locale = "en"
```

Build content by calling `set_section_*` and `append_changelog_entry`
tools — never by hand-editing the atomic store JSON.

`append_changelog_entry` takes two optional arguments that turn a round's
claims about itself into data rather than prose, and neither accepts a
number or a verdict — both read one out of a file:

- `record_census` (boolean, Round 979) — files what the workspace's
  `[census] report` says right now, so a later round inherits data
  instead of this entry's sentences.
- `verification_records` (list of paths, Round 1316) — files the command
  and the sealed exit status out of each verification wrapper record, so
  "the suite was green" is the wrapper's answer and not the author's. A
  record must open with a `# cmd:` header and close with a
  `# verify: exit=<n>` trailer; one missing the trailer is refused,
  because a killed run and a green one look identical up to that line.
  Once a ledger's committed history files one, `validate_workspace`
  fails an entry whose verification prose claims a run it does not file.

## Heading convention

The parser recognizes two numbered forms for top-level sections:

- `## 1. Title` (numeric prefix + dot)
- `## §1 Title` (section symbol + numeric)

Both produce `section_id = "1"`. Pick one and stay consistent within a
doc. Existing docs that use `## §1` form parse correctly without
config changes.

## The other sections

The tables above are what a *spec-half* project needs on day one. They are
not the whole schema — `WorkspaceConfig` also carries these, and a gate
(`docs_match_reality_smoke`) now fails if this page stops naming any of them:

| Table | What it opts into |
|---|---|
| `[atomic]` | `sidecar_path` — where the store lives, when not the default |
| `[continuity]` | **the narrative gate's config**: `canon_order_path`, `rules_path` (+`rules_sha256`), `severity`, `interval_severity`. Without this, `validate-continuity` has no canon order and declared interval rules never gate |
| `[census]` | **where your recorded-population report lives**: `report`. A round that states a census of its own corpora appends with `--record-census`, and the counts are read from this file rather than typed — the flag is a boolean, and there is no wire anywhere through which a number can be supplied. Without this, `--record-census` has nothing to read and says so |
| `[plugins]` | the code-citation defense (`[plugins.set_equality_validator]`) |
| `[spec_drift]` | external-spec revision drift (RFC-001 UC-1) |
| `[content_drift]` | EPUB-as-content-SSOT integrity (R404) |
| `[commit_ledger]` | commit↔ledger drift scanning |
| `[verifies_catalog]` | the deterministic verification catalog |
| `[[orphan_ledger]]` | the known-stale allow-list (array of tables) |
| `[[publishable_override_ledger]]` | recorded audit/publishable divergences |
| `[terminology]` | `[terminology.glossary]` term normalization |
| `[tool]` | **`pin` — which Mnemosyne revision may act on this workspace.** Cargo pins your library dependencies and pins nothing about a binary you invoke by name, so without this your gates run with whatever tool is resolvable. Set it and every Mnemosyne binary carrying a different revision switches to the pinned build when it is already installed at `$MN_ROOT/<pin>/bin/` (default `~/.local/mn`), and refuses when it is not — so one declaration is enough and no per-repo wrapper is needed. Using an installed revision is not procuring one: nothing is ever downloaded, and an absent build is refused with the install line. **Upgrade before declaring**: a binary older than this section denies the unknown field and dies at TOML parse, saying nothing about revisions — including the very binary you pinned, if the revision you named predates `[tool]`. The floor is the NEWEST key in your file, not `[tool]` (R840, field-tested): an older binary dies on whichever key it does not know first, so a pin guards only against revisions newer than the newest key beside it — the `--version` assertion guards the other direction. That floor is STANDING, not an adoption step (R861, field-tested): a consumer who adopted correctly went red when a concurrent session put an older binary back on PATH, so resolve the tool by something that names one revision (submodule, lockfile rev, per-rev path) rather than by a name on PATH. `MNEMOSYNE_PIN_SKIP=1` does NOT rescue that case — it is read after the config is parsed, so it is below the same floor. The build sitting under a pin is verified by `--version` BEFORE the hand-off (R861), since the path only claims a revision. **That floor stopped moving in R863**: the pin is now read from a generic TOML table BEFORE validation, so a binary at or after R863 hands over regardless of keys it does not know — but a binary OLDER than R863 is still stopped by any unknown key, an unpinned workspace still dies at the parse error (nothing to delegate to), and an unknown key is still fatal once the pinned build has it |

Full field-level reference: `docs/SCHEMA_GUIDE.md` in the repo. This page is
the orientation, not the copy — where the two disagree, the guide and the
type win.

## Validation

After authoring `mnemosyne.toml`, run the gate for the half you are in:
`validate_workspace` for the spec half, **`validate_continuity` for the
narrative half** (they are different gates over one store; the first never
looks at facts). The first run reports your baseline (existing orphans, style
warnings). From that baseline, mutations are evaluated incrementally — only
*new* violations cause failures.
