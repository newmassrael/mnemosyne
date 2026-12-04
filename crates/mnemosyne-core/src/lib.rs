//! Plugin substrate for Mnemosyne.
//!
//! RFC-003 FR-1 (transport abstraction) + FR-2 (validator + binding plugin
//! categories) land as a first-class crate so future plugin authors import
//! one symbol surface and the trust boundary between core and plugin is
//! enforced by Cargo edges, not naming convention.
//!
//! Two trait categories cover every foreseen extension surface:
//! - `Validator` reads the atomic store + plugin-specific input and emits
//!   zero or more *typed* findings via the associated `type Finding`
//!   (e.g. set-equality citation audit emits a `CodeRefViolation` enum;
//!   behavioral spec checkers emit their own typed payload). The
//!   companion `ErasedValidator` trait (blanket-implemented for every
//!   `Validator`) provides object-safe dispatch through `PluginRegistry`
//!   with findings serialized to `serde_json::Value` at the trait edge.
//! - `SymbolResolver` is a binding-class capability that answers
//!   `(file, line) -> Option<symbol_name>` so the validator can enforce
//!   `Implementation.symbol` at file+symbol granularity instead of file-
//!   only set-equality.
//!
//! Three transport variants are exposed in the public type surface even
//! though only `InProcess` is wired in the substrate's first round; `Mcp`
//! / `Cli` callers surface `ResolverError::NotImplemented` until a sample
//! backend lands. The variant set is stable so future transport land does
//! not change call sites.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

mod fact;
pub use fact::{
    ChangelogEntryFact, CrossRefFact, FactKey, FrozenListFact, SectionFact, SectionSkeleton,
};

mod narrative;
pub use narrative::{
    forward_confluences, is_confluence, is_known_world, succession_branch_inherits,
    world_membership, world_membership_memoized, Branch, BranchFork, ConflictAssertion,
    DisclosureMode, DisclosureOverride, DisclosurePlan, DisclosureReveal, DisclosureSurface,
    EdgeCost, EffectiveDisclosure, Entity, EntityKind, EvidenceRef, Frame, IntervalOp,
    NarrativeFact, Parameter, ParameterGate, PayoffExpectation, Predicate, PredicateObjectKind,
    TypedClaim, TypedObject, Unit, WorldMembership, MAIN_BRANCH,
};

mod section_ref;
pub use section_ref::{numeric_section_refs, strip_section_marker};

mod content_anchor;
pub use content_anchor::{
    declared_order_break, resolve_prefix, ContentAnchor, Locator, PrefixResolution,
};

mod scene;
pub use scene::Modality;

mod ids;
pub use ids::{
    BranchId, EntityId, EntityKindId, FactId, FrameId, ParameterId, PredicateId, SectionId, UnitId,
};

/// What a citation reader answers for ONE document (Round 1328).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentCitations {
    /// `(line, inventory id)` — the ids this document cites and where each
    /// one's text begins.
    pub cites: Vec<(usize, String)>,
    /// Why the document could not be read, when it could not be: the line the
    /// reader stopped on and its own words. A reader that cannot read a
    /// document it is declared for SAYS SO, because reading nothing there in
    /// silence is indistinguishable from a document that cites nothing.
    pub unreadable: Option<(usize, String)>,
}

/// WHICH TEXT OF A FILE A READER ASKS FOR (Round 1329).
///
/// A parser needs the document; a rule about code comments needs what the
/// comment filter left. Round 1328's port handed every reader the whole
/// document, which is right for a parser and wrong for the prefix axes — so the
/// reader DECLARES what it reads and the caller, which owns the comment filter,
/// hands it that. A reader is never given both and left to choose, because a
/// reader free to choose is a reader that can disagree with the gate about what
/// it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInput {
    /// The file as it sits on disk. What a parser needs.
    Document,
    /// What the workspace's comment filter left — the whole file when the knob
    /// is off, or when the extension has no comment syntax this tree knows.
    Comments,
}

/// A READER OF CITATIONS IN A DOCUMENT THIS REPOSITORY DOES NOT OWN
/// (Round 1328).
///
/// # Why this is a port
///
/// Rounds 1322, 1323 and 1324 each built a grammar for an adopter's annotation
/// inside this gate — a prefix with a character class, a pair of delimiters, an
/// XML attribute — and each was wrong until it was replaced by the grammar the
/// document's own format already had. A fourth format would repeat it. The
/// shape this repository already uses for the same problem one axis over is a
/// port: [`SymbolResolver`] is declared in config, built at load and refused
/// loudly when it cannot be built. This is that, for citations.
///
/// # What may not cross it
///
/// A reader answers WHERE THE CITATIONS ARE. It never answers whether one is
/// missing, deprecated or stale: that is the gate's judgment against the store,
/// and keeping it on this side is what Rounds 481-488 bought when they took the
/// verdict away from a model. A reader that judged would be a second opinion
/// about the ledger, which is the one thing this substrate may not have.
///
/// `raw` is the document as it sits on disk rather than the comment-stripped
/// text, because a parser needs the document; and the CALLER holds it, for the
/// reason [`SymbolResolver::resolve_symbols_at`] states one trait up — two
/// reads of one file can disagree, and then the answer is about a file the
/// citation was never in.
pub trait CitationExtractor: Send + Sync {
    /// What this reader is, as the report prints it and a refusal names it.
    fn name(&self) -> String;

    /// The file extensions it is declared for — what the report calls the
    /// documents it was supposed to reach.
    fn extensions(&self) -> Vec<String>;

    /// Whether it reads the document at `file`.
    fn reads(&self, file: &Path) -> bool;

    /// Which text of the file it asks for (Round 1329). A parser wants the
    /// document; a rule about code comments wants what the comment filter left.
    fn input(&self) -> TextInput {
        TextInput::Document
    }

    /// The citations in `text` — whichever text [`Self::input`] asked for — or
    /// why they could not be read.
    fn read(&self, file: &Path, text: &str) -> DocumentCitations;
}

pub trait SymbolResolver: Send + Sync {
    fn version_surface(&self) -> VersionSurface;

    /// The enclosing symbol at each of `lines`, resolved from `source` in ONE
    /// parse. Absent from the map = no symbol encloses that line.
    ///
    /// # Why the shape is (source, lines) and not (file, line)
    ///
    /// PER FILE, NOT PER CITATION. The previous shape took one line, so a file
    /// with N citations was read and parsed N times, and a consumer measured
    /// 108.9 seconds of gate time with 99.4% of it here. A line LIST lets the
    /// implementation parse once and answer all of them; the caller already
    /// groups its citations by file, because that is how it reads them.
    ///
    /// AND THE SOURCE COMES FROM THE CALLER, which is a correctness property
    /// rather than a saving. The call site extracted these citations from the
    /// file's text and holds it; a resolver that reads the path again gets its
    /// own copy, and two reads of one file can disagree — an editor saving
    /// mid-run is the ordinary case. Then the symbol answer is about a file the
    /// citation was never in, and nothing anywhere would say so.
    ///
    /// `file` remains for diagnostics and for implementations that key on the
    /// extension; it is NOT a licence to read it. An implementation that reads
    /// the path instead of `source` reintroduces both defects.
    ///
    /// # Errors
    ///
    /// [`ResolverError`] when the backend cannot parse or is not implemented.
    fn resolve_symbols_at(
        &self,
        file: &Path,
        source: &str,
        lines: &[u32],
    ) -> Result<BTreeMap<u32, String>, ResolverError>;
}

/// Validator plugin contract — typed-finding form.
///
/// Each plugin declares its own `Finding` type with the rich shape that
/// best fits its domain (citation defense → `CodeRefViolation` enum,
/// behavioral checker → its own typed payload, etc.). The associated-
/// type form gives plugin authors and concrete callers full static
/// guarantees on payload shape. Use `Validator` when the caller knows
/// the concrete plugin type; use the object-safe [`ErasedValidator`]
/// companion (blanket-implemented for every `Validator`) when dispatch
/// must go through `PluginRegistry`.
pub trait Validator: Send + Sync {
    /// Plugin-specific typed finding payload. Must be `Serialize` so the
    /// erased dispatch path can carry the value across the object-safe
    /// trait boundary; `Debug` for diagnostics; `Send` for cross-thread
    /// dispatch.
    type Finding: Serialize + Send + std::fmt::Debug;

    fn version_surface(&self) -> VersionSurface;

    fn validate(
        &self,
        context: &ValidationContext<'_>,
    ) -> Result<Vec<Self::Finding>, ValidatorError>;
}

/// Object-safe companion to [`Validator`]. Blanket-implemented for every
/// `V: Validator`, so registering a typed validator into
/// [`PluginRegistry`] is the same code path: `Box::new(my_validator)`
/// coerces to `Box<dyn ErasedValidator>` automatically.
///
/// The erased path serializes each typed finding to `serde_json::Value`
/// at the trait edge — losing static type info in exchange for object-
/// safety. Callers that need the typed shape back can hold the concrete
/// `V` directly and invoke [`Validator::validate`] instead.
pub trait ErasedValidator: Send + Sync {
    fn version_surface(&self) -> VersionSurface;

    fn validate_erased(
        &self,
        context: &ValidationContext<'_>,
    ) -> Result<Vec<serde_json::Value>, ValidatorError>;
}

impl<V> ErasedValidator for V
where
    V: Validator,
{
    fn version_surface(&self) -> VersionSurface {
        <V as Validator>::version_surface(self)
    }

    fn validate_erased(
        &self,
        context: &ValidationContext<'_>,
    ) -> Result<Vec<serde_json::Value>, ValidatorError> {
        let findings = <V as Validator>::validate(self, context)?;
        findings
            .into_iter()
            .map(|f| {
                serde_json::to_value(f).map_err(|e| {
                    ValidatorError::Internal(format!(
                        "Finding serialization failed at erased dispatch edge: {}",
                        e
                    ))
                })
            })
            .collect()
    }
}

/// Read-only view of the atomic store as seen by `Validator` plugins.
///
/// The trait lives in `mnemosyne-core` (not in any downstream crate) so
/// the trust boundary is the Cargo edge: external Validator authors
/// import only `mnemosyne-core` and consume the store via this trait —
/// no reverse edge back into the producer crate (`mnemosyne-atomic`) is
/// required.
///
/// `snapshot()` is the single read primitive: producers materialize every
/// field the current plugin contract needs upfront, callers index into
/// the returned `AtomicSnapshot`. Eager-snapshot shape (vs lazy
/// iterators) keeps the type object-safe, makes the surface
/// JSON-serializable end-to-end (R308 MCP-transport prerequisite), and
/// gives external plugin authors a single shape to reason about.
pub trait AtomicStoreView: Send + Sync {
    fn snapshot(&self) -> AtomicSnapshot;
}

/// Snapshot of every atomic-store surface a `Validator` plugin reads.
///
/// Closed-form by construction — extending the surface requires growing
/// this struct, which the substrate then ratifies. Producers (the
/// canonical impl in `mnemosyne-atomic::AtomicStore`) fill every field;
/// consumers (`SetEqualityValidator` and future plugins) read the
/// indices they need.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AtomicSnapshot {
    /// Every changelog entry id with the seq it holds (Round 1349). A `Round N`
    /// citation names a seq; a legacy label is cited by its own key; a pending
    /// entry (`None`, content id) by nothing but its key.
    pub changelog_entries: BTreeMap<String, Option<u64>>,
    /// Section-id set including implied parent prefixes derived from
    /// `/` path components (mirror of `AtomicStore::atomic_section_id_set`).
    pub section_ids_with_implied_parents: BTreeSet<String>,
    pub sections: BTreeMap<String, SectionView>,
    pub inventory: BTreeMap<String, InventoryStatus>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionView {
    pub bindings: Vec<BindingRef>,
    pub decision_status: Option<DecisionStatus>,
    pub coverage_expectation: CoverageExpectation,
    pub verification_expectation: VerificationExpectation,
}

/// Trace-link claim strength on a Path B binding (code → spec section).
/// Canonical substrate enum (lives here in L0 core, mirroring
/// [`DecisionStatus`], so atomic / validate / plugins share one type with
/// no adapter). `Implements` = SysML «satisfy» (fulfills the requirement;
/// the only kind that counts as implements-coverage); `References` = SysML
/// «trace» (related to, no fulfillment claim); `Verifies` = SysML «verify»
/// (a test/evidence artifact establishes the requirement). `Verifies` counts
/// as neither implements-coverage NOR a code↔spec citation edge: its `file`
/// is a test/report artifact whose link to the section is sourced externally
/// (e.g. a conformance manifest), not from a `§<id>` citation, so it is
/// excluded from the bidirectional citation set-equality. `refines` remains
/// in the closed taxonomy but deferred (load-time migration makes a new
/// variant a single-step change).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(inline))]
#[serde(rename_all = "lowercase")]
pub enum BindingKind {
    Implements,
    References,
    Verifies,
}

crate::closed_vocabulary!(BindingKind {
    Implements => "implements",
    References => "references",
    Verifies => "verifies",
});

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingRef {
    pub file: String,
    pub symbol: Option<String>,
    pub kind: BindingKind,
}

/// Whether a section's coverage axiom applies — a THREE-state classification
/// since Round 422. A `Normative` section is a requirement that expects an
/// `implements` binding: a non-`Removed` `Normative` section with zero
/// `implements` bindings is the coverage gap (the Round 269 axiom).
/// `OutOfScopeHere` and `Informational` both EXEMPT the section, and they are
/// not interchangeable — see each variant.
///
/// Canonical substrate enum (L0 core, mirroring [`BindingKind`] /
/// [`DecisionStatus`]) so atomic / validate / render share one type with no
/// adapter. Not lifted into [`SectionSkeleton`]: coverage applicability is not
/// medium-neutral (meaningless for a non-code medium), so it lives with the
/// adapter-local binding capability, exactly as [`BindingKind`] does.
/// `Normative` is the default — it preserves the pre-classification behavior
/// (every section expects coverage), so a store with no classification gates
/// identically to before.
///
/// # The vocabulary is DERIVED, not retyped (Round 870)
///
/// [`Self::ALL`] and [`Self::vocabulary`] exist because this value set was
/// spelled out by hand in every message and help string that names it, and had
/// already drifted in five of them — three still offering `informative`, the
/// two-state tag Round 422 removed with no alias, and two describing the
/// two-state model in prose. Reported from the field by the consumer who
/// classified 173 sections and was told by the missing-argument message to use a
/// value the next message then refused. Any surface that spells the set out
/// calls [`Self::vocabulary`]; a static one is covered by the derived test that
/// parses every `--expectation` alternation back through [`Self::from_tag`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(inline))]
#[serde(rename_all = "snake_case")]
pub enum CoverageExpectation {
    #[default]
    Normative,
    /// Part of **the document this ledger mirrors** but not implemented by THIS
    /// consumer; revisitable if scope expands (design sec 6). Serialized as
    /// `out_of_scope_here`.
    ///
    /// "The document this ledger mirrors" is the wording because "part of the
    /// standard" was misread as meaning an EXTERNAL standard, by a consumer one
    /// of whose other ledgers is exactly that. The document can equally be the
    /// consumer's own design doc, and then this is the value for a **deferred or
    /// Phase-2 feature**: implementable, intended, not built here yet. Under the
    /// external-only reading, 19 such sections stayed `Normative` and produced
    /// `impl_missing` warnings no binding could ever clear — caught only because
    /// four independent classifiers disagreed with the written principle in the
    /// same place (Round 870, reported from the field).
    ///
    /// The pre-3-state `informative` tag is NOT aliased (R422 clean break): a
    /// store still carrying it fails to load LOUDLY, so a consumer migrates it
    /// (`informative` → `out_of_scope_here`) deliberately rather than relying on
    /// a silent compat shim. No silent-drop risk (unknown enum tags error).
    OutOfScopeHere,
    /// Inherently non-implementable prose / context (terminology / overview).
    ///
    /// "Inherently" is load-bearing: this is NOT "not implemented yet". A
    /// feature someone intends to build is [`Self::OutOfScopeHere`], and marking
    /// it here is a false declaration that no later binding can correct.
    Informational,
}

/// Render a closed value set the way an error message wants it — backticked,
/// comma-separated, `or` before the last. THE one formatter, so two messages
/// about the same enum cannot describe it differently (Round 870).
///
/// Public because [`closed_vocabulary!`] expands into other crates: the macro
/// is how a vocabulary gets its message, and a formatter the macro cannot reach
/// would put the second spelling back.
pub fn join_or(tags: &[&str]) -> String {
    match tags {
        [] => String::new(),
        [only] => format!("`{only}`"),
        [a, b] => format!("`{a}` or `{b}`"),
        [head @ .., last] => {
            let mut out = String::new();
            for t in head {
                out.push('`');
                out.push_str(t);
                out.push_str("`, ");
            }
            out.push_str("or `");
            out.push_str(last);
            out.push('`');
            out
        }
    }
}

/// A CLOSED VALUE SET, DECLARED ONCE.
///
/// Round 870 gave three vocabularies a home — `ALL` plus a [`join_or`]-derived
/// message — after a consumer classifying 173 sections was told by one message
/// to send a tag the next message refused. SEVEN OTHERS NEVER GOT ONE. Each
/// spelled its members out again at every site that names them: `BindingKind`
/// at two MCP handlers and one CLI flag, `Verdict` at two wires, and
/// `ConfirmMethod` with `|` separators where every other message on the surface
/// uses [`join_or`] — which is the drift `join_or` exists to make impossible,
/// already present.
///
/// So the declaration is the macro and everything else falls out of it: the
/// tag, the parse, the set, and the sentence an error says. `from_tag` is
/// DERIVED FROM `ALL` rather than written beside it, which is what keeps `ALL`
/// load-bearing — a variant missing from it stops being parseable, loudly,
/// instead of quietly shortening a message nobody re-reads. The serde spelling
/// is checked against `as_str` for every member of every registered vocabulary
/// (`serde_spelling_is_the_vocabularys_own`), because a tag the wire accepts and
/// `from_tag` refuses is the same half-enforced invariant in a new place.
#[macro_export]
macro_rules! closed_vocabulary {
    ($ty:ident { $($variant:ident => $tag:literal),+ $(,)? }) => {
        impl $ty {
            /// Every value, in declaration order. THE source for any surface
            /// that spells this set out.
            pub const ALL: &'static [$ty] = &[$($ty::$variant),+];

            /// Canonical tag — the same string the serde representation uses.
            #[must_use]
            pub fn as_str(self) -> &'static str {
                match self {
                    $($ty::$variant => $tag),+
                }
            }

            /// Parse the canonical tag back to a value; `None` for anything
            /// else (fail-loud at the caller, never a silent default).
            #[must_use]
            pub fn from_tag(s: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.as_str() == s)
            }

            /// The closed set as an error message says it.
            #[must_use]
            pub fn vocabulary() -> ::std::string::String {
                let tags: ::std::vec::Vec<&str> =
                    Self::ALL.iter().map(|v| v.as_str()).collect();
                $crate::join_or(&tags)
            }

            /// THE DECLARATION CARRIES ITS OWN GUARD, so a vocabulary declared
            /// in any crate is checked by the same code rather than by a copy
            /// of this test written beside it.
            ///
            /// `from_tag` is derived from `ALL`, so a member missing from `ALL`
            /// stops parsing loudly. What the macro cannot derive is the OTHER
            /// spelling: `#[serde(rename_all)]` decides what the wire accepts,
            /// and since Round 1027 typed the MCP arguments with these enums,
            /// serde's spelling is BOTH what an agent's call is judged by and
            /// what the schema shows. A tag the wire takes and `from_tag`
            /// refuses is one value set with two definitions — the shape Round
            /// 870 found in five surfaces at once.
            #[doc(hidden)]
            pub fn assert_vocabulary_parity(name: &str) {
                assert!(!Self::ALL.is_empty(), "{name} declares no member at all");
                for value in Self::ALL {
                    let wire = ::serde_json::to_value(value)
                        .unwrap_or_else(|e| panic!("{name}: a member does not serialize: {e}"));
                    let wire = wire
                        .as_str()
                        .unwrap_or_else(|| panic!("{name}: a member serializes to {wire}, not a tag"));
                    assert_eq!(
                        wire,
                        value.as_str(),
                        "{name}: serde spells this member `{wire}` and the \
                         vocabulary spells it `{}`, so the schema shows one \
                         string and the wire accepts another",
                        value.as_str()
                    );
                    assert_eq!(
                        Self::from_tag(wire).map(|v| v.as_str()),
                        Some(value.as_str()),
                        "{name}: `{wire}` is what serde writes and `from_tag` \
                         does not read it back"
                    );
                }
                assert!(
                    Self::from_tag("mn-names-nothing").is_none(),
                    "{name}: a tag in no member's place was parsed anyway"
                );
            }
        }
    };
}

crate::closed_vocabulary!(CoverageExpectation {
    Normative => "normative",
    OutOfScopeHere => "out_of_scope_here",
    Informational => "informational",
});

/// What KIND of verification evidence a `Normative` section is expected to
/// carry — the axis orthogonal to [`CoverageExpectation`]. `Dedicated` = a
/// behavioral requirement whose evidence is a concrete test/report artifact,
/// so a `verifies` binding is expected (a `Dedicated` section with zero
/// `verifies` bindings is the `VerificationMissing` gap). `ByConstruction` =
/// a requirement with no independently-assertable per-unit oracle (e.g.
/// transcribed algorithm pseudocode exercised holistically by behavioral
/// tests), exempt from the dedicated-verify gate. This is SEPARATE from
/// `CoverageExpectation` because a `ByConstruction` section is still
/// `Normative` for the implements axiom (it has implementing code) — folding
/// the two into one field would force an exempt mislabel that silently
/// drops it from implements-coverage. Consulted only when
/// `coverage_expectation == Normative` (a section exempt on that axis is exempt
/// from both). `Dedicated` is the default: a new normative section, and
/// any section with at least one independently-assertable clause, expects
/// dedicated evidence until classified otherwise. Mirrors [`BindingKind`] /
/// [`CoverageExpectation`] (L0 core, adapter-local, no medium-neutral lift).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(inline))]
#[serde(rename_all = "snake_case")]
pub enum VerificationExpectation {
    #[default]
    Dedicated,
    ByConstruction,
}

crate::closed_vocabulary!(VerificationExpectation {
    Dedicated => "dedicated",
    ByConstruction => "by_construction",
});

/// Section.decision_status lifecycle vocabulary — substrate-canonical
/// enum. Lives in `mnemosyne-core` (not in any downstream leaf crate)
/// so every plugin author works against one type, and
/// the snapshot returned from `AtomicStoreView::snapshot` round-trips
/// without an adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(inline))]
#[serde(rename_all = "lowercase")]
pub enum DecisionStatus {
    Active,
    Superseded,
    Removed,
    /// The section poses a not-yet-decided question — it sits on the decision
    /// lifecycle but no decision is in force yet (`Open` → `Active` when
    /// resolved, or `Removed` if withdrawn; never `Superseded`, which replaces
    /// one *decision* with another). Like `Removed`, an `Open` section is EXEMPT
    /// from the coverage / verification axioms: there is no decision to back
    /// with code or tests yet. This is the structured-fact SSOT home for the
    /// open-question state — prose POINTS at an open question (`§<id>` in `Open`
    /// state) instead of RESTATING "this is still open"
    /// (claudedocs/structured-fact-ssot-design.md sec 12a). Appended last to
    /// preserve the existing `Ord` over Active/Superseded/Removed.
    Open,
}

impl DecisionStatus {
    /// Lifecycle states that carry no in-force, backable decision — `Removed`
    /// (tombstone) and `Open` (question not yet decided). Such sections are
    /// EXEMPT from the decision-backing axioms (coverage / verification /
    /// confirmation): there is nothing to back with code or tests. `Active` and
    /// `Superseded` are NOT exempt — a superseded section's historical bindings
    /// are still audited. Single source for the exemption set so the axes cannot
    /// drift apart (CLAUDE.md half-enforced-invariant guard).
    pub fn is_axiom_exempt(self) -> bool {
        // BOTH HALVES NAMED (R1283). This was `matches!`, whose catch-all cannot
        // be written out — so a FIFTH status would be silently non-exempt, and
        // the comment above is an argument about which statuses are exempt and
        // why. That argument is exactly the thing a new status has to be held
        // against, and a match is what holds it.
        match self {
            DecisionStatus::Removed | DecisionStatus::Open => true,
            DecisionStatus::Active | DecisionStatus::Superseded => false,
        }
    }
}

crate::closed_vocabulary!(DecisionStatus {
    Active => "active",
    Superseded => "superseded",
    Removed => "removed",
    Open => "open",
});

/// Inventory entry lifecycle vocabulary — substrate-canonical enum.
/// Genre distinct from `DecisionStatus`: stable external IDs (test
/// cases, requirement IDs, regulation IDs) whose lifecycle is
/// `Active` / `Deprecated` / `Reserved`. Lives in `mnemosyne-core`
/// alongside `DecisionStatus` so every plugin reads one canonical
/// status surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(inline))]
#[serde(rename_all = "snake_case")]
pub enum InventoryStatus {
    #[default]
    Active,
    Deprecated,
    Reserved,
}

crate::closed_vocabulary!(InventoryStatus {
    Active => "active",
    Deprecated => "deprecated",
    Reserved => "reserved",
});

/// Error returned when a string is not a valid [`InventoryStatus`] label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseInventoryStatusError {
    pub got: String,
}

impl std::fmt::Display for ParseInventoryStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "`{}` invalid (expected {})",
            self.got,
            InventoryStatus::vocabulary()
        )
    }
}

impl std::error::Error for ParseInventoryStatusError {}

impl std::str::FromStr for InventoryStatus {
    type Err = ParseInventoryStatusError;

    /// Parse the canonical label, DERIVED from the vocabulary rather than
    /// re-listed beside it (Round 357 named this the sole source and then wrote
    /// the members a second time three lines down).
    ///
    /// EXACTLY the canonical spelling, because the same value now arrives on the
    /// MCP wire as this enum and serde admits nothing else: a lowercasing arm
    /// here would accept `Active` from the CLI and refuse it from an agent,
    /// which is one value set with two definitions — the shape Round 1027 found
    /// on `status` and removed from both surfaces at once.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        InventoryStatus::from_tag(s).ok_or_else(|| ParseInventoryStatusError { got: s.to_string() })
    }
}

/// The verbal form a requirement is stated in — the requirement, the
/// recommendation and the permission of ISO/IEC Directives Part 2, each with its
/// negative. RFC 2119's key words fall inside it (MUST/SHALL, SHOULD, MAY).
///
/// The form decides what can satisfy the requirement. A requirement or
/// recommendation stated affirmatively is met by something PRESENT, which an
/// annotation can point at; one stated as a prohibition is met by something
/// ABSENT, which only a test can show — ask [`VerbalForm::is_prohibition`]
/// rather than matching spellings. The negatives of permission and of a
/// recommendation are here because a real specification uses them: the W3C
/// SCXML mirror this repository carries says `should not` four times.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(inline))]
#[serde(rename_all = "snake_case")]
pub enum VerbalForm {
    Shall,
    ShallNot,
    Should,
    ShouldNot,
    May,
    NeedNot,
}

crate::closed_vocabulary!(VerbalForm {
    Shall => "shall",
    ShallNot => "shall_not",
    Should => "should",
    ShouldNot => "should_not",
    May => "may",
    NeedNot => "need_not",
});

impl VerbalForm {
    /// Whether the form forbids something (`shall_not`, `should_not`) — met by
    /// an absence. `need_not` is not one: it permits leaving something out.
    #[must_use]
    pub fn is_prohibition(self) -> bool {
        // Every form is spelled out, so a form added later is a compile error
        // here instead of silently not being a prohibition.
        match self {
            VerbalForm::ShallNot | VerbalForm::ShouldNot => true,
            VerbalForm::Shall | VerbalForm::Should | VerbalForm::May | VerbalForm::NeedNot => false,
        }
    }
}

/// A measured bound on a requirement — `shall respond within 2000 ms`.
///
/// The amount is an exact positive integer and the unit a key of the store's
/// `units` registry: the shape `TypedObject::Quantity` and `EdgeCost` already
/// use, so a unit typo fails loud the same way and no unit is enumerated here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ModalityBound {
    /// The amount; must be positive.
    pub n: i64,
    /// A key of the store's `units` registry.
    pub unit: UnitId,
}

/// How an inventory entry's requirement is stated: its verbal form and, when
/// it has one, the bound it must be met within.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RequirementModality {
    /// The verbal form.
    pub form: VerbalForm,
    /// The bound, when the requirement is stated with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<ModalityBound>,
}

/// WHERE an inventory entry's requirement is satisfied — an axis separate from
/// [`InventoryStatus`], which is lifecycle.
///
/// Scoping a requirement out is not deprecating it: `deprecated` rejects every
/// citation at cite time, while an out-of-scope requirement is still a
/// requirement of the document it came from. `Implemented` is a struct variant
/// with no fields rather than a unit variant, because an internally tagged
/// unit variant reads past any other key and this one must refuse them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InventoryDisposition {
    /// Satisfied by this workspace's own artifacts.
    Implemented {},
    /// Satisfied by requirement `to_id` of another document, `to_doc`. Neither
    /// resolves here: a store has no cross-workspace reference.
    Delegated { to_doc: String, to_id: String },
    /// Outside what this toolchain answers for, and why.
    OutOfScope { reason: String },
    /// Met by a deployment or system property rather than a behaviour here.
    SystemLevel { realised_by: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionSurface {
    pub plugin_name: String,
    pub plugin_version: String,
    pub schema_min: u32,
    pub schema_max: u32,
}

pub struct ValidationContext<'a> {
    pub workspace_root: &'a Path,
    pub atomic_sidecar: &'a Path,
    pub store: &'a dyn AtomicStoreView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Reject,
    Warn,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginCategory {
    Validator,
    Binding,
}

/// Transport variant. Surfaces every plan-of-record backend mode from
/// the RFC-003 transport-abstraction section; only `InProcess` returns
/// concrete answers in the substrate's first round. The others reach
/// the active call site but return `ResolverError::NotImplemented`
/// until sample backends land.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub enum Transport {
    InProcess {
        backend: String,
    },
    Mcp {
        command: Vec<String>,
    },
    Cli {
        command: Vec<String>,
        output_parser: Option<String>,
    },
}

#[derive(Debug, Error)]
pub enum ResolverError {
    #[error("transport not implemented yet (scaffolding only — sample backend deferred)")]
    NotImplemented,
    #[error("plugin not registered: {0}")]
    Unregistered(String),
    #[error("resolver internal failure: {0}")]
    Internal(String),
}

#[derive(Debug, Error)]
pub enum ValidatorError {
    #[error("validator internal failure: {0}")]
    Internal(String),
}

/// Explicit-init registry. Backend crates expose a `register(&mut
/// PluginRegistry)` entry point; the top-level binary (mnemosyne-cli /
/// mnemosyne-mcp) opts in by depending on the backend crate and calling
/// `register`. No global state, no inventory crate, no dlopen — the trust
/// boundary is the Cargo edge.
#[derive(Default)]
pub struct PluginRegistry {
    symbol_resolvers: HashMap<String, Box<dyn SymbolResolver>>,
    validators: HashMap<String, Box<dyn ErasedValidator>>,
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_symbol_resolver(
        &mut self,
        key: impl Into<String>,
        resolver: Box<dyn SymbolResolver>,
    ) {
        self.symbol_resolvers.insert(key.into(), resolver);
    }

    /// Register a `Validator` plugin. The boxed value is held as a
    /// `Box<dyn ErasedValidator>`; coercion from `Box<V>` where
    /// `V: Validator` is automatic via the blanket
    /// `impl<V: Validator> ErasedValidator for V`.
    pub fn register_validator(
        &mut self,
        key: impl Into<String>,
        validator: Box<dyn ErasedValidator>,
    ) {
        self.validators.insert(key.into(), validator);
    }

    pub fn symbol_resolver(&self, key: &str) -> Option<&dyn SymbolResolver> {
        self.symbol_resolvers.get(key).map(|b| b.as_ref())
    }

    pub fn validator(&self, key: &str) -> Option<&dyn ErasedValidator> {
        self.validators.get(key).map(|b| b.as_ref())
    }

    pub fn symbol_resolver_keys(&self) -> impl Iterator<Item = &str> {
        self.symbol_resolvers.keys().map(|s| s.as_str())
    }

    pub fn validator_keys(&self) -> impl Iterator<Item = &str> {
        self.validators.keys().map(|s| s.as_str())
    }
}

/// MCP-transport `SymbolResolver` placeholder. R306 surfaces the variant
/// in the type / config / registry path so `[plugins.symbol_resolver.<lang>]
/// transport = "mcp"` configs parse and reach the call site; the actual
/// MCP client wire (handshake, `resolve_symbol_at` tool call, JSON-RPC
/// streaming) is deferred to R307+ once a sample MCP backend is
/// confirmed (candidate: Python LSP wrapper, or mnemosyne-mcp itself
/// exposing a SymbolResolver tool for self-referential dogfood).
pub struct McpResolver {
    pub command: Vec<String>,
}

impl SymbolResolver for McpResolver {
    fn version_surface(&self) -> VersionSurface {
        VersionSurface {
            plugin_name: "mnemosyne-core::McpResolver".into(),
            plugin_version: env!("CARGO_PKG_VERSION").into(),
            schema_min: 4,
            schema_max: 4,
        }
    }

    fn resolve_symbols_at(
        &self,
        _file: &Path,
        _source: &str,
        _lines: &[u32],
    ) -> Result<BTreeMap<u32, String>, ResolverError> {
        Err(ResolverError::NotImplemented)
    }
}

/// CLI-transport `SymbolResolver` placeholder. R306 surfaces the variant
/// so `transport = "cli"` configs parse and reach the call site; actual
/// shell-out (gopls / clangd / pyright stdio with structured output
/// parser) deferred to R307+ once a sample CLI backend is confirmed
/// (candidate: gopls, pending system installation).
pub struct CliResolver {
    pub command: Vec<String>,
    pub output_parser: Option<String>,
}

impl SymbolResolver for CliResolver {
    fn version_surface(&self) -> VersionSurface {
        VersionSurface {
            plugin_name: "mnemosyne-core::CliResolver".into(),
            plugin_version: env!("CARGO_PKG_VERSION").into(),
            schema_min: 4,
            schema_max: 4,
        }
    }

    fn resolve_symbols_at(
        &self,
        _file: &Path,
        _source: &str,
        _lines: &[u32],
    ) -> Result<BTreeMap<u32, String>, ResolverError> {
        Err(ResolverError::NotImplemented)
    }
}

/// Lowercase-hex sha256 digest — THE one content-hash encoding (Round
/// 460 consolidation: six hand-rolled copies across four crates included
/// the cross-crate claim-pin invariant, stamped by the typing-candidates
/// report and re-checked by the proposals import — two implementations
/// of one invariant is the half-enforced-invariant class, R305). Every
/// sha256 pin in the system (claim pins, authority-artifact pins,
/// content-drift hashes, quote pins) routes here.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Round 1346 — `git`, asked about the repository that holds `dir`, from `dir`.
///
/// THE ONE WAY this workspace's programs ask git about a tree. Each caller names the
/// directory whose repository it means (the atomic store's, the workspace root) and
/// runs git there, so git finds the repository by looking up from `dir`. That only
/// holds when nothing above us has already told git where the repository is: a git
/// hook in a linked worktree runs with `GIT_DIR` exported (measured; a plain
/// clone's does not), and with `GIT_DIR` set and no work tree git takes the CURRENT DIRECTORY as the top of
/// the work tree. A question asked from `docs/.atomic` then resolves `./name`
/// against the repository root, finds nothing at HEAD, and the validator reported
/// "no committed store at HEAD" on every commit made through the pre-commit hook,
/// while the same command typed at a shell answered.
///
/// So the two variables that LOCATE a repository are not inherited: `dir` is the
/// location. `GIT_INDEX_FILE` is left as it is: inside a hook it names the index
/// the commit is being made from (`.git/index` for a plain commit, an absolute
/// temporary one for `commit -a` and `commit -- <paths>`), and git resolves a
/// relative one against the top of the work tree it found, not against the
/// directory it was started in (measured from a subdirectory: the same index).
pub fn git_in(dir: &Path) -> std::process::Command {
    let mut git = std::process::Command::new("git");
    git.current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
    git
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The encoding is load-bearing for every stored pin: 64 lowercase
    /// hex chars, deterministic.
    #[test]
    fn sha256_hex_stable_64_lowercase_chars() {
        let h = sha256_hex(b"test");
        assert_eq!(h.len(), 64);
        assert_eq!(h, sha256_hex(b"test"));
        assert_ne!(h, sha256_hex(b"other"));
        assert!(h
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn decision_status_open_label_and_axiom_exemption() {
        // R578 — Open completes the decision lifecycle and joins Removed as an
        // axiom-exempt state (no in-force decision to back with code/tests).
        assert_eq!(DecisionStatus::Open.as_str(), "open");
        assert!(DecisionStatus::Open.is_axiom_exempt());
        assert!(DecisionStatus::Removed.is_axiom_exempt());
        assert!(!DecisionStatus::Active.is_axiom_exempt());
        assert!(!DecisionStatus::Superseded.is_axiom_exempt());
    }

    struct AlwaysNoneResolver;

    impl SymbolResolver for AlwaysNoneResolver {
        fn version_surface(&self) -> VersionSurface {
            VersionSurface {
                plugin_name: "always-none".into(),
                plugin_version: "0.0.0".into(),
                schema_min: 4,
                schema_max: 4,
            }
        }
        fn resolve_symbols_at(
            &self,
            _file: &Path,
            _source: &str,
            _lines: &[u32],
        ) -> Result<BTreeMap<u32, String>, ResolverError> {
            Ok(BTreeMap::new())
        }
    }

    #[test]
    fn registry_round_trip() {
        let mut reg = PluginRegistry::new();
        reg.register_symbol_resolver("rust", Box::new(AlwaysNoneResolver));
        let r = reg.symbol_resolver("rust").expect("registered");
        let out = r
            .resolve_symbols_at(Path::new("/dev/null"), "", &[1])
            .expect("ok");
        assert!(out.is_empty());
        assert!(reg.symbol_resolver("unregistered").is_none());
    }

    #[test]
    fn transport_variants_parse() {
        let toml_in_process = r#"transport = "in-process"
backend = "tree-sitter-rust""#;
        let parsed: Transport = toml::from_str(toml_in_process).unwrap();
        assert!(
            matches!(parsed, Transport::InProcess { ref backend } if backend == "tree-sitter-rust")
        );

        let toml_mcp = r#"transport = "mcp"
command = ["python", "-m", "resolver"]"#;
        let parsed: Transport = toml::from_str(toml_mcp).unwrap();
        assert!(
            matches!(parsed, Transport::Mcp { ref command } if command == &vec!["python".to_string(), "-m".to_string(), "resolver".to_string()])
        );

        let toml_cli = r#"transport = "cli"
command = ["gopls"]
output_parser = "gopls_v0_15""#;
        let parsed: Transport = toml::from_str(toml_cli).unwrap();
        assert!(matches!(parsed, Transport::Cli { .. }));
    }

    #[test]
    fn inventory_status_as_str_from_str_round_trip() {
        use std::str::FromStr;
        // THE SET IS THE DECLARATION'S, so a member added to the vocabulary is
        // round-tripped by this test without it being edited.
        for s in InventoryStatus::ALL {
            assert_eq!(InventoryStatus::from_str(s.as_str()), Ok(*s));
        }
        // EXACTLY the canonical spelling. The lenient arm this replaced accepted
        // `DEPRECATED` from the CLI while the MCP wire — which takes this enum
        // through serde — refuses it, which is one value set with two
        // definitions.
        assert_eq!(
            InventoryStatus::from_str("DEPRECATED"),
            Err(ParseInventoryStatusError {
                got: "DEPRECATED".to_string()
            })
        );
        // as_str matches the serde snake_case representation.
        assert_eq!(InventoryStatus::Active.as_str(), "active");
    }

    #[test]
    fn binding_kind_as_str_from_tag_round_trip() {
        // Pins the as_str <-> from_tag round-trip the projection layer relies
        // on (it lowers kind to a tag for Salsa, then reconstructs via
        // from_tag().expect(...)). A typo in either arm would break this test
        // instead of silently mis-rendering a binding's kind.
        for k in [BindingKind::Implements, BindingKind::References] {
            assert_eq!(BindingKind::from_tag(k.as_str()), Some(k));
        }
        // Tags equal the serde lowercase representation.
        assert_eq!(BindingKind::Implements.as_str(), "implements");
        assert_eq!(BindingKind::References.as_str(), "references");
        // Unknown / wrong-case tags do not parse (no silent default).
        assert_eq!(BindingKind::from_tag("IMPLEMENTS"), None);
        assert_eq!(BindingKind::from_tag("satisfies"), None);
        assert_eq!(BindingKind::from_tag(""), None);
    }

    #[test]
    fn inventory_status_from_str_rejects_unknown() {
        use std::str::FromStr;
        let err = InventoryStatus::from_str("retired").unwrap_err();
        assert_eq!(err.got, "retired");
        // THE REFUSAL SPEAKS THE VOCABULARY'S OWN WORDS. It used to spell the
        // members with `|` separators of its own, which is the exact shape Round
        // 1027 found on `ConfirmMethod` — a set written a second time, and the
        // one a matcher keyed on the usual phrasing walked straight past.
        assert_eq!(
            err.to_string(),
            format!(
                "`retired` invalid (expected {})",
                InventoryStatus::vocabulary()
            )
        );
    }
    /// Round 870 — the derived vocabulary names EVERY value, or a message can
    /// omit one silently.
    ///
    /// The runtime messages now interpolate [`CoverageExpectation::vocabulary`]
    /// instead of a literal, which removes the drift the field reported — but it
    /// moves the risk into one function, where a formatter bug would drop a value
    /// from every message at once. So each variant's tag is asserted present,
    /// derived from `ALL` rather than listed here, and the joiner's shapes are
    /// pinned at one, two and three elements (the `or` placement is where such a
    /// function goes wrong).
    #[test]
    fn the_derived_vocabulary_names_every_value() {
        let coverage = CoverageExpectation::vocabulary();
        for v in CoverageExpectation::ALL {
            assert!(
                coverage.contains(v.as_str()),
                "`{}` is missing from the coverage vocabulary `{coverage}`",
                v.as_str()
            );
        }
        let verification = VerificationExpectation::vocabulary();
        for v in VerificationExpectation::ALL {
            assert!(
                verification.contains(v.as_str()),
                "`{}` is missing from the verification vocabulary `{verification}`",
                v.as_str()
            );
        }
        // Shape, so a message reads as English at every arity.
        assert_eq!(join_or(&["a"]), "`a`");
        assert_eq!(join_or(&["a", "b"]), "`a` or `b`");
        assert_eq!(join_or(&["a", "b", "c"]), "`a`, `b`, or `c`");
    }

    /// Every closed vocabulary THIS CRATE declares, checked by the guard the
    /// declaration itself carries. The sibling in `mnemosyne-atomic` names the
    /// three declared there; there is no third home.
    #[test]
    fn serde_spelling_is_the_vocabularys_own() {
        BindingKind::assert_vocabulary_parity("BindingKind");
        CoverageExpectation::assert_vocabulary_parity("CoverageExpectation");
        VerificationExpectation::assert_vocabulary_parity("VerificationExpectation");
        DecisionStatus::assert_vocabulary_parity("DecisionStatus");
        DisclosureMode::assert_vocabulary_parity("DisclosureMode");
        InventoryStatus::assert_vocabulary_parity("InventoryStatus");
        VerbalForm::assert_vocabulary_parity("VerbalForm");
        PayoffExpectation::assert_vocabulary_parity("PayoffExpectation");
        PredicateObjectKind::assert_vocabulary_parity("PredicateObjectKind");
    }
}
