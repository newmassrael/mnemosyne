# The Atomic Store

## Location

Single JSON file: `docs/.atomic/workspace.atomic.json`. Configurable via
`[atomic] sidecar_path` in `mnemosyne.toml`.

## Shape

**This is an EXCERPT, not the schema.** The store also carries
`inventory_entries`, `confirmation_events`, and the whole narrative half
(`frames`, `branches`, `entities`, `predicates`, `narrative_facts`,
`disclosure_plans`). The authoritative shape is the `AtomicStore` type
(`crates/mnemosyne-atomic/src/lib.rs`) — it is the code, so it cannot drift
from itself. Do not treat the two collections below as the whole store: a
consumer read a page like this one, concluded the narrative half did not
exist, and rebuilt it outside the store.

```json
{
  "schema_version": 23,
  "sections": {
    "<section_id>": {
      "intent": "...",
      "rationale_bullets": [...],
      "inputs_bullets": [...],
      "outputs_bullets": [...],
      "caveats_bullets": [...],
      "alternatives_rejected": [...],
      "impact_scope": ["§A", "§B"],
      "examples": [...]
    }
  },
  "changelog_entries": {
    "<entry_id>": {
      "seq": 1349,
      "decision_summary": "...",
      "changes_bullets": [...],
      "verification_bullets": [...],
      "impact_refs": ["§A"],
      "carry_forward_bullets": [...]
    }
  }
}
```

A changelog entry's key and its round are two facts (Round 1349). The key is
a content id the append primitive derives from the body (`E-<16 hex>`), so it
is known when the entry is written and two branches never collide on it. The
round is `seq`, stamped once by the sequencer (`sequence-changelog-entries`)
when the entry lands; `Round <seq>` cites it. Entries filed before Round 1349
keep their `Round N` keys with `seq = N`; a sub-round label (`Round 311aa`)
keeps no seq and is cited by its own key.

## Why this shape (the CHANGELOG's genre = audit trail)

This section is about `changelog_entries` specifically — the decision ledger.
It is NOT a claim that the store is spec-only: the same store holds the
narrative fact base, which is a different genre with different rules (see
`mnemosyne://concepts/overview`). Density-is-the-essence and the frozen-ledger
prohibition below apply to the audit ledger, not to every record type.

The changelog is a **dense, append-only audit ledger**. It is not
designed for sequential human reading. Density is the essence — every
field carries semantic weight, and history is preserved by accumulation.

Consequences:

- AI reads the store via **DB queries** (tools below), not by `Read`-ing
  the JSON top to bottom.
- The "looks dense / let's clean it up" instinct is wrong here. The
  store is meant to be dense. Human-facing readability lives in the
  committed EPUB (spec content), `mnemosyne-cli query`, and external
  guide files.
- Audit trail integrity > prose tidiness. A `set_section_*` call appends
  to the store; existing entries stay frozen.

## How to read it

| Goal | Tool |
|---|---|
| Look up one section's full content | `query_section(section_id)` |
| List all section_ids in workspace | `list_sections()` |
| Find which entries cite a section | `query_section(.., include_changelog=true)` |
| Find related sections (1-hop crossref) | `query_section(.., include_related=true)` |

## How to mutate it

Always through typed primitives. Each tool corresponds to one atomic field:

| Field | Tool |
|---|---|
| Section.intent | `set_section_intent` |
| Section.rationale_bullets | `set_section_rationale` |
| Section.inputs_bullets | `set_section_inputs` |
| Section.outputs_bullets | `set_section_outputs` |
| Section.caveats_bullets (append) | `add_section_caveat` |
| Section.alternatives_rejected | `set_section_alternatives` |
| Section.impact_scope | `set_section_impact_scope` |
| Section.examples (append) | `add_section_example` |
| ChangelogEntry (new) | `append_changelog_entry` |

## Direct JSON edits

**Forbidden by default**. The atomic store contract requires mutation
to route through validated primitives so that:

- T1 prose cross-ref orphan check runs.
- T2 atomic frozen-ledger check runs.
- Every mutation appends an audit receipt; existing entries stay frozen.

If a user *explicitly* grants an override, you may edit the JSON
directly. Otherwise, refuse and call the appropriate tool.

## Validation

The atomic store is the single directly-validated artifact (post Round
400 the markdown-rendered GENERATED.md and round-trip gate were removed).
`validate_workspace` runs store-direct: T1 prose orphans, T2 frozen
ledger, T3/T4 style, atomic referential closure — wire it into the
pre-commit hook (it runs when the sidecar is staged).
