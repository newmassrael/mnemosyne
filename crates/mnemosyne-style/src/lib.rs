//! Style rule layer (T3/T4 — MD-quality validator) — spec ratify carry,
//! production wire (the *Style rule layer (T3/T4 — MD-quality)* spec now
//! lives in the atomic store changelog post MD-DELETION-RATIFY; Stage 1
//! dogfood depth carry).
//!
//! Layer responsibility: prose property check on parsed design_doc workspace.
//! Parallel to T1/T2 (typed-fact inference) layer in — different validation
//! dimension (prose readability vs typed-fact consistency).
//!
//! Reject power: none. T3 = warn surface (override possible), T4 = info surface
//! (author-checkpoint flag only). signal-4 carry — LLM-eval / cosine
//! similarity / classifier output is forbidden in this layer; only deterministic
//! check kinds (char_count / jaccard / regex / lookup) are admissible.
//!
//! Rule catalog (closed-form, ratify):
//!
//! T3 (warn):
//! - `max_paragraph_length` (default 1000 char) — single paragraph char count
//! - `max_sentence_length` (default 200 char) — single sentence char count
//! - `terminology_consistency` — workspace glossary lookup
//! - `cross_doc_reference_explicit` — cross-doc reference syntax
//!
//! T4 (info):
//! - `boilerplate_repetition_jaccard` (default 0.7) — ChangelogEntry sub_bullets pairwise jaccard
//! - `max_section_body_length` (default 5000 char) — section body char count
//! - `bullet_list_preference` — enumeration pattern detection in run-on paragraphs

use mnemosyne_atomic::AtomicStore;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleTier {
    T3,
    T4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleSeverity {
    Warn,
    Info,
}

impl StyleSeverity {
    pub fn from_tier(t: StyleTier) -> Self {
        match t {
            StyleTier::T3 => StyleSeverity::Warn,
            StyleTier::T4 => StyleSeverity::Info,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StyleThreshold {
    /// Character count cap (length-style rules).
    CharCount(usize),
    /// Jaccard similarity cap (boilerplate detection).
    Jaccard(f64),
    /// Workspace glossary — canonical → variant_set (variant etc. paragraph on warn).
    GlossaryLookup(BTreeMap<String, BTreeSet<String>>),
    /// Cross-doc reference required-form regex tag (placeholder — match against
    /// known doc names without `#§` syntax).
    CrossDocReferenceExplicit,
    /// Enumeration pattern detector (`(i)`/`(ii)`/`1.`/`first/second` etc.).
    EnumerationPattern,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleScope {
    SectionBody,
    ChangelogSubBullets,
    FullDoc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StyleRule {
    pub rule_id: String,
    pub tier: StyleTier,
    pub threshold: StyleThreshold,
    pub scope: StyleScope,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StyleViolation {
    pub rule_id: String,
    pub doc_path: String,
    pub section_id: String,
    pub line_anchor: Option<usize>,
    pub severity: StyleSeverity,
    pub message: String,
    pub suggested_fix: Option<String>,
}

/// Workspace terminology glossary (measurement-driven inventory,
/// conservative carry, config-driven entry point).
///
/// The first inventory listed five entries; the review
/// drops three (`design_doc`/`design doc`, `cascade_query`/`cascade query`,
/// `Forge`/`forge`) because the variants name **different things** rather
/// than misspellings. The Mnemosyne preset retains the unambiguous pair.
///
/// external users override via
/// `mnemosyne.toml::[terminology.glossary]`. This factory returns the
/// Mnemosyne self-application preset; [`glossary_from_config`] takes a
/// `TerminologySection` and produces a parser-shape map.
pub fn workspace_glossary() -> BTreeMap<String, BTreeSet<String>> {
    let mut g = BTreeMap::new();
    let mut put = |canonical: &str, variants: &[&str]| {
        let set: BTreeSet<String> = variants.iter().map(|s| (*s).to_string()).collect();
        g.insert(canonical.to_string(), set);
    };
    put("Salsa", &["salsa"]);
    put("bi-temporal", &["bitemporal"]);
    g
}

/// convert a `TerminologySection` into the parser's glossary
/// shape. Empty config → empty glossary (terminology rule disabled).
pub fn glossary_from_config(
    config: &mnemosyne_config::TerminologySection,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut g = BTreeMap::new();
    for (canonical, variants) in &config.glossary {
        let set: BTreeSet<String> = variants.iter().cloned().collect();
        g.insert(canonical.clone(), set);
    }
    g
}

/// config-driven ruleset factory. Per-rule char count thresholds
/// override compile-time defaults via `style.thresholds`; glossary populates
/// from `[terminology.glossary]`. Empty glossary disables the
/// `terminology_consistency` rule's reject power without removing the rule.
pub fn default_ruleset_with_config(
    style: Option<&mnemosyne_config::StyleSection>,
    terminology: Option<&mnemosyne_config::TerminologySection>,
) -> Vec<StyleRule> {
    let glossary = match terminology {
        Some(t) if !t.glossary.is_empty() => glossary_from_config(t),
        _ => workspace_glossary(),
    };
    let mut rules = default_ruleset_with_glossary(glossary);
    if let Some(s) = style {
        for rule in rules.iter_mut() {
            if let Some(&override_threshold) = s.thresholds.get(&rule.rule_id) {
                if let StyleThreshold::CharCount(_) = rule.threshold {
                    rule.threshold = StyleThreshold::CharCount(override_threshold as usize);
                }
            }
        }
    }
    rules
}

/// build the default ruleset with a custom glossary. The
/// glossary argument replaces the Mnemosyne preset (Salsa / bi-temporal);
/// pass an empty BTreeMap to disable terminology checks.
fn default_ruleset_with_glossary(glossary: BTreeMap<String, BTreeSet<String>>) -> Vec<StyleRule> {
    let mut rules = default_ruleset();
    for rule in rules.iter_mut() {
        if rule.rule_id == "terminology_consistency" {
            rule.threshold = StyleThreshold::GlossaryLookup(glossary.clone());
        }
    }
    rules
}

/// Default ruleset — closed-form catalog (detector tightening
/// + threshold tuning carry: max_sentence_length 200 → 300 char, em-dash
/// subclause in effective length, strong-carry section skip).
/// `terminology_consistency` glossary populated at measurement round.
pub fn default_ruleset() -> Vec<StyleRule> {
    vec![
 StyleRule {
 rule_id: "max_paragraph_length".into(),
 tier: StyleTier::T3,
 threshold: StyleThreshold::CharCount(1000),
 scope: StyleScope::SectionBody,
 rationale: "paragraph single char threshold in run-on prose detect (Round 128 ratify).".into(),
 },
 StyleRule {
 rule_id: "max_sentence_length".into(),
 tier: StyleTier::T3,
 threshold: StyleThreshold::CharCount(300),
 scope: StyleScope::SectionBody,
 rationale: "sentence effective length cap, em-dash splits clauses (Round 140 ratify — bumped 200 -> 300 to fit technical-prose syllable density; em-dash multi-clause subclause detection).".into(),
 },
 StyleRule {
 rule_id: "terminology_consistency".into(),
 tier: StyleTier::T3,
 threshold: StyleThreshold::GlossaryLookup(workspace_glossary()),
 scope: StyleScope::FullDoc,
 rationale: "workspace glossary in consistent notation (Round 130 inventory carry).".into(),
 },
 StyleRule {
 rule_id: "cross_doc_reference_explicit".into(),
 tier: StyleTier::T3,
 threshold: StyleThreshold::CrossDocReferenceExplicit,
 scope: StyleScope::SectionBody,
 rationale: "cross-doc reference format consistency (Round 70 OPTION H-2 carry).".into(),
 },
 StyleRule {
 rule_id: "boilerplate_repetition_jaccard".into(),
 tier: StyleTier::T4,
 threshold: StyleThreshold::Jaccard(0.7),
 scope: StyleScope::ChangelogSubBullets,
 rationale: "ChangelogEntry sub_bullets use jaccard threshold boilerplate detect.".into(),
 },
 StyleRule {
 rule_id: "max_section_body_length".into(),
 tier: StyleTier::T4,
 threshold: StyleThreshold::CharCount(5000),
 scope: StyleScope::SectionBody,
 rationale: "Section.body char count threshold in split recommended (info).".into(),
 },
 StyleRule {
 rule_id: "bullet_list_preference".into(),
 tier: StyleTier::T4,
 threshold: StyleThreshold::EnumerationPattern,
 scope: StyleScope::SectionBody,
 rationale: "paragraph in enumeration pattern detect + bullet transform suggestion.".into(),
 },
 ]
}

/// Strong-carry section — frozen-feeling section bodies where length-rule
/// edits risk T2 frozen-ledger jaccard drift or carry-trail readability loss.
/// Mirrors the audit ledger classifier so
/// production detection skips the same regions the audit identified as
/// HARD_CASE. `terminology_consistency` and `cross_doc_reference_explicit`
/// continue to apply universally — they don't risk semantic drift.
pub fn is_strong_carry_section(section_id: &str) -> bool {
    if section_id.ends_with("/impact-range") {
        return true;
    }
    let lower = section_id.to_ascii_lowercase();
    if lower.contains("changelog") || section_id.contains("change-history") {
        return true;
    }
    let lower_id = section_id.to_ascii_lowercase();
    if lower_id.contains("round-")
        || lower_id.contains("/round-")
        || lower_id.contains("-round-")
        || section_id.contains("extension")
    {
        return true;
    }
    let head = section_id.split('/').next().unwrap_or("");
    let is_top_level_numeric = !section_id.contains('/')
        && !head.is_empty()
        && head.chars().all(|c| c.is_ascii_digit() || c == '.');
    is_top_level_numeric
}

/// True when the rule should skip strong-carry sections. Length rules
/// (`max_paragraph_length` / `max_sentence_length`) skip; terminology +
/// cross-doc reference checks continue to apply.
fn rule_skips_strong_carry(rule_id: &str) -> bool {
    matches!(rule_id, "max_paragraph_length" | "max_sentence_length")
}

/// true when `section_id` is a descendant of (or is) the
/// changelog area. Used by `check_style` to skip rules whose violations
/// inside frozen changelog entries can never be acted on (the entry text
/// (append-only per frozen ledger).
///
/// Pattern: section_id contains the changelog title slug. Matches both
/// the bare `change-history` section and any nested per-entry slug like
/// `<root>/change-history-atomic-ledger/extension-N--...`.
fn is_changelog_area_section(section_id: &str) -> bool {
    let lower = section_id.to_ascii_lowercase();
    lower.contains("changelog") || section_id.contains("change-history")
}

/// true when the rule's violations are unactionable inside
/// frozen changelog entries (atomic store ledger). `terminology_consistency`
/// fires on legacy variant text (`salsa` / `bitemporal`) embedded in
/// historical entries' decision_summary/changes/etc; those entries are
/// frozen by ledger and cannot be retroactively fixed. The
/// canonical-form contract still applies to live spec body via
/// `parsed.sections` outside the changelog area.
fn rule_skips_changelog_area(rule_id: &str) -> bool {
    matches!(rule_id, "terminology_consistency")
}

/// Store-direct style check — iterates the atomic store's sections and
/// changelog entries directly (the SSOT), synthesizing each section's prose
/// body via [`mnemosyne_atomic::synthesize_section_prose_body`]. `line_anchor`
/// is `None` (the section_id is the locator; there is no rendered file with
/// line numbers). `doc_label` is stamped into each violation's `doc_path`.
pub fn check_style_atomic(
    doc_label: &str,
    store: &AtomicStore,
    ruleset: &[StyleRule],
) -> Vec<StyleViolation> {
    let mut out = Vec::new();
    // A section's body is the same text for every rule that reads it, so it is
    // synthesized once, the first time a rule needs it, rather than once per
    // rule. The loop stays rule-major, so violations come out in the order
    // they always did.
    let mut bodies: HashMap<&str, String> = HashMap::new();
    for rule in ruleset {
        match rule.scope {
            StyleScope::SectionBody | StyleScope::FullDoc => {
                for (section_id, atomic) in &store.sections {
                    if rule_skips_strong_carry(&rule.rule_id)
                        && is_strong_carry_section(section_id.as_str())
                    {
                        continue;
                    }
                    if rule_skips_changelog_area(&rule.rule_id)
                        && is_changelog_area_section(section_id.as_str())
                    {
                        continue;
                    }
                    let body = bodies
                        .entry(section_id.as_str())
                        .or_insert_with(|| mnemosyne_atomic::synthesize_section_prose_body(atomic));
                    check_section_body_rule(
                        doc_label,
                        section_id.as_str(),
                        body,
                        None,
                        rule,
                        &mut out,
                    );
                }
            }
            StyleScope::ChangelogSubBullets => {
                for entry_id in store.changelog_entries.keys() {
                    // Store is authoritative — no parsed sub_bullets fallback.
                    check_changelog_entry_rule(doc_label, entry_id, &[], store, rule, &mut out);
                }
            }
        }
    }
    out
}

fn check_section_body_rule(
    doc_path: &str,
    section_id: &str,
    body: &str,
    line_anchor: Option<usize>,
    rule: &StyleRule,
    out: &mut Vec<StyleViolation>,
) {
    match (&rule.threshold, rule.rule_id.as_str()) {
        (StyleThreshold::CharCount(cap), "max_paragraph_length") => {
            for para in split_paragraphs(body) {
                let len = para.chars().count();
                if len > *cap {
                    out.push(make_violation(
                        rule,
                        doc_path,
                        section_id,
                        line_anchor,
                        format!(
   "paragraph length {} > {} (run-on detected — split into bullets or shorter paragraphs)",
   len, cap
  ),
                        Some("split into shorter paragraphs or convert to bullet list".into()),
                    ));
                }
            }
        }
        (StyleThreshold::CharCount(cap), "max_sentence_length") => {
            for sentence in split_sentences(body) {
                let len = effective_sentence_length(&sentence);
                if len > *cap {
                    out.push(make_violation(
  rule,
  doc_path,
  section_id,
  line_anchor,
  format!(
   "sentence effective length {} > {} (split required — em-dash subclause counted independently)",
   len, cap
  ),
  Some("split into shorter sentences (em-dash subclause already counted independently)".into()),
  ));
                }
            }
        }
        (StyleThreshold::CharCount(cap), "max_section_body_length") => {
            let len = body.chars().count();
            if len > *cap {
                out.push(make_violation(
                    rule,
                    doc_path,
                    section_id,
                    line_anchor,
                    format!(
                        "section body length {} > {} (consider splitting into sub-sections)",
                        len, cap
                    ),
                    Some("split into sub-sections via add_section".into()),
                ));
            }
        }
        (StyleThreshold::GlossaryLookup(glossary), "terminology_consistency") => {
            if !glossary.is_empty() {
                for (canonical, variants) in glossary {
                    for variant in variants {
                        if body.contains(variant.as_str()) && variant != canonical {
                            out.push(make_violation(
                                rule,
                                doc_path,
                                section_id,
                                line_anchor,
                                format!(
                                    "terminology variant `{}` found — use canonical `{}`",
                                    variant, canonical
                                ),
                                Some(format!("replace `{}` with `{}`", variant, canonical)),
                            ));
                        }
                    }
                }
            }
        }
        (StyleThreshold::CrossDocReferenceExplicit, "cross_doc_reference_explicit") => {
            for occ in detect_implicit_cross_doc_references(body, doc_path) {
                out.push(make_violation(
                    rule,
                    doc_path,
                    section_id,
                    line_anchor,
                    format!(
                        "implicit cross-doc reference `{}` — use `{{doc}}#§N` or `§N` form",
                        occ
                    ),
                    Some("rewrite as `{doc}#§N` (Round 70 OPTION H-2 carry)".into()),
                ));
            }
        }
        (StyleThreshold::EnumerationPattern, "bullet_list_preference") => {
            for para in split_paragraphs(body) {
                if has_enumeration_pattern(para) {
                    out.push(make_violation(
                        rule,
                        doc_path,
                        section_id,
                        line_anchor,
                        "enumeration pattern detected in paragraph — convert to bullet list".into(),
                        Some(
                            "convert `(i)/(ii)/(iii)` or `1./2./3.` enumerations to `- ` bullets"
                                .into(),
                        ),
                    ));
                }
            }
        }
        _ => {}
    }
}

fn check_changelog_entry_rule(
    doc_path: &str,
    entry_id: &str,
    fallback_sub_bullets: &[String],
    atomic_store: &AtomicStore,
    rule: &StyleRule,
    out: &mut Vec<StyleViolation>,
) {
    if let (StyleThreshold::Jaccard(cap), "boilerplate_repetition_jaccard") =
        (&rule.threshold, rule.rule_id.as_str())
    {
        // atomic-first source: the atomic ChangelogEntry's changes_bullets are
        // authoritative for the jaccard check. When the atomic entry is missing
        // or its changes_bullets are empty, fall back to the caller-supplied
        // sub_bullets (the parsed-markdown path supplies these; the store-direct
        // path passes an empty slice since the store is authoritative).
        let (bullets, source_label): (&[String], &'static str) = match atomic_store.entry(entry_id)
        {
            Some(atomic) if !atomic.changes_bullets.is_empty() => {
                (&atomic.changes_bullets, "changes_bullets")
            }
            _ => (fallback_sub_bullets, "sub_bullets"),
        };
        // Each bullet's words once, not once per pair it is in (an entry of k
        // bullets tokenized each of them k - 1 times), and as ids numbered
        // within this entry, so the pairwise loop compares integers instead of
        // strings. The counts are the same sets' counts, so every score is the
        // same number.
        // A word is allocated only the first time the entry uses it.
        let mut ids: HashMap<String, usize> = HashMap::new();
        let words: Vec<Vec<usize>> = bullets
            .iter()
            .map(|b| {
                let mut own: Vec<usize> = words_of(b)
                    .map(|w| match ids.get(w.as_ref()) {
                        Some(&id) => id,
                        None => {
                            let next = ids.len();
                            ids.insert(w.into_owned(), next);
                            next
                        }
                    })
                    .collect();
                own.sort_unstable();
                own.dedup();
                own
            })
            .collect();
        for i in 0..bullets.len() {
            for j in (i + 1)..bullets.len() {
                let sim = jaccard(&words[i], &words[j]);
                if sim >= *cap {
                    out.push(make_violation(
                        rule,
                        doc_path,
                        entry_id,
                        None,
                        format!(
                            "{}[{}] vs {}[{}] jaccard = {:.3} >= {:.3} (boilerplate)",
                            source_label, i, source_label, j, sim, cap
                        ),
                        Some("rewrite one bullet to remove repeated phrasing".into()),
                    ));
                }
            }
        }
    }
}

fn make_violation(
    rule: &StyleRule,
    doc_path: &str,
    section_id: &str,
    line_anchor: Option<usize>,
    message: String,
    suggested_fix: Option<String>,
) -> StyleViolation {
    StyleViolation {
        rule_id: rule.rule_id.clone(),
        doc_path: doc_path.to_string(),
        section_id: section_id.to_string(),
        line_anchor,
        severity: StyleSeverity::from_tier(rule.tier),
        message,
        suggested_fix,
    }
}

/// Split body into paragraphs (blank-line delimited). Code-fenced blocks count
/// as a single paragraph (skip — fences are intentionally long).
fn split_paragraphs(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut prev_blank = true;
    let mut in_code = false;
    let bytes = body.as_bytes();
    let mut line_start = 0usize;
    while line_start <= bytes.len() {
        let line_end = bytes[line_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|n| line_start + n)
            .unwrap_or(bytes.len());
        let line = &body[line_start..line_end];
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code = !in_code;
        }
        if !in_code && trimmed.is_empty() {
            if !prev_blank && start < line_start {
                let para = body[start..line_start].trim();
                if !para.is_empty() && !is_only_code_or_table(para) {
                    out.push(&body[start..line_start]);
                }
            }
            start = line_end + 1;
            prev_blank = true;
        } else {
            prev_blank = false;
        }
        if line_end >= bytes.len() {
            break;
        }
        line_start = line_end + 1;
    }
    if start < bytes.len() && !in_code {
        let para = body[start..].trim();
        if !para.is_empty() && !is_only_code_or_table(para) {
            out.push(&body[start..]);
        }
    }
    out
}

/// Suppress paragraph-level checks for table rows / fenced blocks / list-only blocks.
/// (Length rules target prose, not tables or code.)
fn is_only_code_or_table(para: &str) -> bool {
    let mut all_table = true;
    let mut all_list = true;
    let mut empty_lines = 0;
    let mut total = 0;
    for line in para.lines() {
        let t = line.trim_start();
        total += 1;
        if t.is_empty() {
            empty_lines += 1;
            continue;
        }
        if !t.starts_with('|') && !t.starts_with("```") {
            all_table = false;
        }
        if !(t.starts_with("- ") || t.starts_with("* ") || t.starts_with(char::is_numeric)) {
            all_list = false;
        }
    }
    if total == empty_lines {
        return true;
    }
    all_table || all_list
}

/// Sentence splitter — `. ` / `! ` / `? ` followed by a-zA-Z or a Hangul onset.
/// Code fences and table rows are skipped (returned as a single sentence,
/// which the length check then ignores via len cap).
fn split_sentences(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_code = false;
    for raw_para in body.split("\n\n") {
        let para = raw_para.trim();
        if para.is_empty() {
            continue;
        }
        if para.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code || is_only_code_or_table(para) {
            continue;
        }
        let mut current = String::new();
        let mut chars = para.chars().peekable();
        while let Some(ch) = chars.next() {
            current.push(ch);
            if matches!(ch, '.' | '!' | '?') {
                if let Some(&next) = chars.peek() {
                    if next == ' ' || next == '\n' {
                        let after_space: String = chars.clone().skip(1).take(1).collect();
                        let starts_new = after_space
                            .chars()
                            .next()
                            .map(|c| c.is_alphanumeric() || is_korean(c))
                            .unwrap_or(false);
                        if starts_new {
                            out.push(current.trim().to_string());
                            current.clear();
                        }
                    }
                }
            }
        }
        let last = current.trim();
        if !last.is_empty() {
            out.push(last.to_string());
        }
    }
    out
}

fn is_korean(c: char) -> bool {
    matches!(c as u32, 0xAC00..=0xD7AF)
}

/// Effective sentence length for `max_sentence_length` (detector
/// tightening). Korean technical prose chains multiple semantic clauses with
/// em-dashes (`A — B — C`) inside what reads as a single author-intended
/// sentence; counting the whole chain inflates length false-positively. This
/// helper measures the longest em-dash subclause instead, so the rule fires
/// only when an individual clause genuinely exceeds the threshold.
pub fn effective_sentence_length(sentence: &str) -> usize {
    let has_dash = sentence.chars().any(|c| c == '—' || c == '–');
    if !has_dash {
        return sentence.chars().count();
    }
    sentence
        .split(['—', '–'])
        .map(|s| s.trim().chars().count())
        .max()
        .unwrap_or(0)
}

/// The words of `text` for [`jaccard`]: whitespace split + strip punctuation +
/// lowercase, each as often as it occurs.
///
/// A word that is already lowercase ASCII is borrowed, not copied. Lowercasing
/// never turns a character into nothing, so testing for an empty word before
/// lowercasing it drops the same words as testing after; and on ASCII
/// `to_ascii_lowercase` is `to_lowercase`.
fn words_of(text: &str) -> impl Iterator<Item = Cow<'_, str>> {
    text.split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|w| !w.is_empty())
        .map(|w| {
            if !w.is_ascii() {
                Cow::Owned(w.to_lowercase())
            } else if w.bytes().any(|b| b.is_ascii_uppercase()) {
                Cow::Owned(w.to_ascii_lowercase())
            } else {
                Cow::Borrowed(w)
            }
        })
}

/// Word-level jaccard of two bullets' word sets, the words [`words_of`] reads
/// numbered by id, each given in ascending order with no repeats.
fn jaccard(sa: &[usize], sb: &[usize]) -> f64 {
    if sa.is_empty() && sb.is_empty() {
        return 0.0;
    }
    let (mut i, mut j, mut inter) = (0usize, 0usize, 0usize);
    while i < sa.len() && j < sb.len() {
        match sa[i].cmp(&sb[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                inter += 1;
                i += 1;
                j += 1;
            }
        }
    }
    let union = sa.len() + sb.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

const KNOWN_DOCS: &[&str] = &[
    "DESIGN.md",
    "ARCHITECTURE.md",
    "ROADMAP.md",
    "VISION.md",
    "CONCEPTS.md",
    "README.md",
    "PRIOR_ART.md",
];

/// Heuristic — informal cross-doc references like "see DESIGN" without
/// `#§N` anchor. Skips the following non-navigational contexts (/// false-positive triage):
/// - inside backticks (already exempt before)
/// - reference to the parser's own doc (self-reference is not cross-doc)
/// - followed by `#` (already anchored)
/// - immediately followed by a Korean nominal particle (eu / e / an / wi / deung / man / do / gwa / wa / eun / neun / i / ga / eul / reul / ro)
/// or by `Round N` source-of-truth annotations — these are noun usages, not
/// navigational pointers
fn detect_implicit_cross_doc_references(body: &str, parent_doc_path: &str) -> Vec<String> {
    let mut hits = Vec::new();
    for doc in KNOWN_DOCS {
        if parent_doc_path.ends_with(doc) {
            continue;
        }
        let mut idx = 0;
        while let Some(pos) = body[idx..].find(doc) {
            let abs = idx + pos;
            let after = &body[abs + doc.len()..];
            let next_char = after.chars().next();
            if next_char == Some('#') {
                idx = abs + doc.len();
                continue;
            }
            if is_inside_backticks(body, abs) {
                idx = abs + doc.len();
                continue;
            }
            if is_followed_by_nominal_context(after) {
                idx = abs + doc.len();
                continue;
            }
            hits.push(doc.to_string());
            idx = abs + doc.len();
        }
    }
    hits
}

/// True if the next non-space token signals noun/source usage rather than
/// navigation. English-only after; Korean particle detection
/// retired (workspace is English-only, AI-consumed; Korean prose is no
/// longer expected anywhere in the validated content).
fn is_followed_by_nominal_context(after: &str) -> bool {
    let t = after.trim_start();
    t.starts_with("extension")
        || t.starts_with("source")
        || t.starts_with("itself")
        || t.starts_with("§")
        || t.starts_with("from")
}

fn is_inside_backticks(body: &str, pos: usize) -> bool {
    let before = &body[..pos];
    let count = before.matches('`').count();
    count % 2 == 1
}

/// Detect `(i)/(ii)/(iii)` or `1./2./3.` or `first/second/third` style enumerations
/// embedded in a single paragraph (≥ 3 markers).
fn has_enumeration_pattern(para: &str) -> bool {
    let count_paren_roman = ["(i)", "(ii)", "(iii)", "(iv)", "(v)"]
        .iter()
        .filter(|m| para.contains(*m))
        .count();
    if count_paren_roman >= 3 {
        return true;
    }
    let mut count_numbered = 0;
    for n in 1..=9 {
        let needle1 = format!("{}.", n);
        let needle2 = format!("{})", n);
        if para.contains(&needle1) || para.contains(&needle2) {
            count_numbered += 1;
        }
    }
    if count_numbered >= 3 {
        return true;
    }
    let count_korean_ord = ["first", "second", "third", "fourth"]
        .iter()
        .filter(|m| para.contains(*m))
        .count();
    count_korean_ord >= 3
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemosyne_atomic::{AtomicChangelogEntry, AtomicSection, Binding, BindingKind};

    fn empty_store() -> AtomicStore {
        AtomicStore::default()
    }

    /// Seed a store with one section whose synthesized prose == `body`
    /// (placed in `intent`, the first prose part).
    fn store_with_body(id: &str, body: &str) -> AtomicStore {
        let mut store = AtomicStore::default();
        store.sections.insert(
            id.into(),
            AtomicSection {
                skeleton: mnemosyne_core::SectionSkeleton {
                    title: "Test".into(),
                    parent_doc: "spec".into(),
                    ..Default::default()
                },
                intent: Some(body.to_string()),
                ..Default::default()
            },
        );
        store
    }

    #[test]
    fn default_ruleset_has_seven_rules() {
        let rs = default_ruleset();
        assert_eq!(rs.len(), 7);
        let ids: Vec<&str> = rs.iter().map(|r| r.rule_id.as_str()).collect();
        assert!(ids.contains(&"max_paragraph_length"));
        assert!(ids.contains(&"max_sentence_length"));
        assert!(ids.contains(&"terminology_consistency"));
        assert!(ids.contains(&"cross_doc_reference_explicit"));
        assert!(ids.contains(&"boilerplate_repetition_jaccard"));
        assert!(ids.contains(&"max_section_body_length"));
        assert!(ids.contains(&"bullet_list_preference"));
    }

    #[test]
    fn check_style_empty_store_no_violations() {
        let v = check_style_atomic("spec", &empty_store(), &default_ruleset());
        assert_eq!(v.len(), 0);
    }

    #[test]
    fn max_paragraph_length_detects_run_on() {
        // prose-named section so the strong-carry skip does not apply.
        let store = store_with_body("test/prose-section", &"-".repeat(1500));
        let v = check_style_atomic("spec", &store, &default_ruleset());
        assert!(v.iter().any(|x| x.rule_id == "max_paragraph_length"));
    }

    #[test]
    fn strong_carry_section_skip_length_rules() {
        // top_level_numeric — strong-carry, length rules must skip.
        let store = store_with_body("43", &"-".repeat(2000));
        let v = check_style_atomic("spec", &store, &default_ruleset());
        assert!(
            !v.iter().any(|x| x.rule_id == "max_paragraph_length"),
            "max_paragraph_length must skip top_level_numeric strong-carry"
        );
        assert!(
            !v.iter().any(|x| x.rule_id == "max_sentence_length"),
            "max_sentence_length must skip top_level_numeric strong-carry"
        );
    }

    #[test]
    fn strong_carry_classifier_anchors() {
        assert!(is_strong_carry_section("41/impact-range"));
        assert!(is_strong_carry_section("voice-taxonomy/change-history"));
        assert!(is_strong_carry_section(
            "15/spec-mutate-api-surface-extension-123-ratify"
        ));
        assert!(is_strong_carry_section("43"));
        assert!(is_strong_carry_section("1.5"));
        assert!(!is_strong_carry_section("test/prose-section"));
        assert!(!is_strong_carry_section("mnemosyne/status"));
        assert!(!is_strong_carry_section("41/rationale"));
    }

    #[test]
    fn effective_sentence_length_em_dash_subclause() {
        let plain = "-".repeat(150);
        assert_eq!(effective_sentence_length(&plain), 150);
        let chained = format!(
            "{} — {} — {}",
            "-".repeat(100),
            "a".repeat(100),
            "b".repeat(100)
        );
        assert_eq!(effective_sentence_length(&chained), 100);
        let en_dash = format!("{}–{}", "-".repeat(50), "a".repeat(50));
        assert_eq!(effective_sentence_length(&en_dash), 50);
    }

    #[test]
    fn max_sentence_length_threshold_300_boundary() {
        // 250-char sentence — under the 300 cap.
        let under = store_with_body("test/prose-section", &format!("{}.", "-".repeat(250)));
        assert!(
            !check_style_atomic("spec", &under, &default_ruleset())
                .iter()
                .any(|x| x.rule_id == "max_sentence_length"),
            "250-char sentence must not violate the 300-char cap"
        );
        // 350-char sentence — over the cap.
        let over = store_with_body("test/prose-section", &format!("{}.", "-".repeat(350)));
        assert!(
            check_style_atomic("spec", &over, &default_ruleset())
                .iter()
                .any(|x| x.rule_id == "max_sentence_length"),
            "350-char sentence must violate the 300-char cap"
        );
    }

    #[test]
    fn max_section_body_length_t4_info() {
        let store = store_with_body("1", &"-".repeat(6000));
        let v = check_style_atomic("spec", &store, &default_ruleset());
        let body_len_v: Vec<_> = v
            .iter()
            .filter(|x| x.rule_id == "max_section_body_length")
            .collect();
        assert_eq!(body_len_v.len(), 1);
        assert_eq!(body_len_v[0].severity, StyleSeverity::Info);
    }

    #[test]
    fn boilerplate_jaccard_detects_repetition() {
        // The store changelog entry's audit bullets are the jaccard source.
        let mut store = AtomicStore::default();
        store.changelog_entries.insert(
            "Round 1".into(),
            AtomicChangelogEntry {
                changes_bullets: vec![
                    "this round's substantive contribution = round-scope ratify carry".into(),
                    "this round's substantive contribution = round-scope ratify pass".into(),
                ],
                ..Default::default()
            },
        );
        let v = check_style_atomic("spec", &store, &default_ruleset());
        assert!(v
            .iter()
            .any(|x| x.rule_id == "boilerplate_repetition_jaccard"));
        // The score itself, through the whole path: seven words each, six shared
        // (`=` is punctuation and drops out), so 6 / 8.
        assert!(
            v.iter()
                .any(|x| x.rule_id == "boilerplate_repetition_jaccard"
                    && x.message.contains("jaccard = 0.750")),
            "{v:?}"
        );
    }

    /// The pairwise score over word ids is the set formula: |A ∩ B| / |A ∪ B|,
    /// and two empty bullets score 0 rather than dividing by nothing.
    #[test]
    fn jaccard_over_word_ids_is_intersection_over_union() {
        assert_eq!(jaccard(&[0, 1, 2], &[1, 2, 3]), 0.5);
        assert_eq!(jaccard(&[0, 1], &[2, 3]), 0.0);
        assert_eq!(jaccard(&[4, 9], &[4, 9]), 1.0);
        assert_eq!(jaccard(&[], &[]), 0.0);
        assert_eq!(jaccard(&[], &[7]), 0.0);
    }

    /// Punctuation is trimmed off both ends, every word is lowercased whether
    /// or not it is ASCII, and a word of punctuation alone is no word.
    #[test]
    fn words_are_trimmed_and_lowercased_in_every_script() {
        let words: Vec<String> = words_of("(Foo), foo; ÄB äb -- 가나. x_Y")
            .map(Cow::into_owned)
            .collect();
        assert_eq!(words, ["foo", "foo", "äb", "äb", "가나", "x_y"]);
    }

    #[test]
    fn enumeration_pattern_detection() {
        let para = "Trade-off — (i) closure scope 5-language emit break acknowledged, (ii) Phase entry block framing deprecate, (iii) Tier 5 measurement-pending lock new 1cases registered.";
        assert!(has_enumeration_pattern(para));
    }

    fn glossary_rule(canon_variants: &[(&str, &[&str])]) -> StyleRule {
        let mut glossary = BTreeMap::new();
        for (canon, variants) in canon_variants {
            let set: BTreeSet<String> = variants.iter().map(|s| s.to_string()).collect();
            glossary.insert(canon.to_string(), set);
        }
        StyleRule {
            rule_id: "terminology_consistency".into(),
            tier: StyleTier::T3,
            threshold: StyleThreshold::GlossaryLookup(glossary),
            scope: StyleScope::FullDoc,
            rationale: "test".into(),
        }
    }

    #[test]
    fn glossary_lookup_fires_on_variant() {
        let rule = glossary_rule(&[("Salsa", &["salsa"])]);
        let store = store_with_body("1", "uses salsa not Salsa");
        let v = check_style_atomic("spec", &store, &[rule]);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].rule_id, "terminology_consistency");
    }

    /// Regression — `terminology_consistency` MUST NOT fire on file paths in
    /// `Section.bindings`. Filesystem paths are mechanical citations
    /// (lowercase by Unix/C convention), excluded from the synthesized prose.
    #[test]
    fn terminology_consistency_ignores_implementation_paths() {
        let rule = glossary_rule(&[
            ("TC8", &["tc8", "Tc8"]),
            ("DUT", &["dut", "Dut"]),
            ("SOME/IP", &["someip", "SomeIP"]),
            ("DHCPv4", &["dhcpv4", "Dhcpv4"]),
        ]);
        let mut store = AtomicStore::default();
        let section = AtomicSection {
            skeleton: mnemosyne_core::SectionSkeleton {
                title: "4.2".into(),
                parent_doc: "spec".into(),
                ..Default::default()
            },
            // prose uses canonical TC8 forms — no terminology violation expected.
            intent: Some("TC8 section 4.2 — auto-seeded TC8-internal sub-section.".into()),
            bindings: vec![
                Binding {
                    kind: BindingKind::Implements,
                    file: "dut/env/smoke-test.sh".into(),
                    symbol: None,
                },
                Binding {
                    kind: BindingKind::Implements,
                    file: "include/tc8/bpf_group.h".into(),
                    symbol: None,
                },
                Binding {
                    kind: BindingKind::Implements,
                    file: "src/sce_integration/cases/someip_ets_084.h".into(),
                    symbol: None,
                },
                Binding {
                    kind: BindingKind::Implements,
                    file: "src/proto/dhcpv4_common.h".into(),
                    symbol: None,
                },
            ],
            ..Default::default()
        };
        store.sections.insert("tc8-harness/4.2".into(), section);

        let v = check_style_atomic("spec", &store, &[rule]);
        let term_hits: Vec<&StyleViolation> = v
            .iter()
            .filter(|x| x.rule_id == "terminology_consistency")
            .collect();
        assert!(
            term_hits.is_empty(),
            "binding file paths must not trigger terminology_consistency; got: {:?}",
            term_hits
        );
    }

    /// Companion: the rule MUST still fire when a lowercase variant appears in
    /// genuine authored prose (intent text).
    #[test]
    fn terminology_consistency_still_fires_on_prose_variants() {
        let rule = glossary_rule(&[("TC8", &["tc8"])]);
        let store = store_with_body("p/1", "the tc8 spec defines ...");
        let v = check_style_atomic("spec", &store, &[rule]);
        assert!(v
            .iter()
            .any(|x| x.rule_id == "terminology_consistency" && x.message.contains("`tc8`")));
    }

    #[test]
    fn terminology_and_jaccard_fire_store_direct() {
        let mut ruleset = default_ruleset();
        for r in ruleset.iter_mut() {
            if r.rule_id == "terminology_consistency" {
                r.threshold = StyleThreshold::GlossaryLookup({
                    let mut g = BTreeMap::new();
                    let mut variants = BTreeSet::new();
                    variants.insert("salsa".to_string());
                    g.insert("Salsa".to_string(), variants);
                    g
                });
            }
        }
        let mut store = AtomicStore::default();
        store.sections.insert(
            "engine/1".into(),
            AtomicSection {
                skeleton: mnemosyne_core::SectionSkeleton {
                    title: "1".into(),
                    parent_doc: "spec".into(),
                    ..Default::default()
                },
                intent: Some("the salsa incremental layer drives this".into()),
                ..Default::default()
            },
        );
        store.changelog_entries.insert(
            "Round 1".into(),
            AtomicChangelogEntry {
                changes_bullets: vec![
                    "the salsa incremental layer drives this engine".into(),
                    "the salsa incremental layer drives this engine now".into(),
                ],
                ..Default::default()
            },
        );
        let v = check_style_atomic("spec", &store, &ruleset);
        assert!(v.iter().any(|x| x.rule_id == "terminology_consistency"));
        assert!(v
            .iter()
            .any(|x| x.rule_id == "boilerplate_repetition_jaccard"));
    }

    #[test]
    fn cross_doc_reference_implicit_detected() {
        let store = store_with_body("1", "see ARCHITECTURE.md for layer");
        let v = check_style_atomic("spec", &store, &default_ruleset());
        assert!(v
            .iter()
            .any(|x| x.rule_id == "cross_doc_reference_explicit"));
    }

    #[test]
    fn cross_doc_reference_anchored_allowed() {
        let m = '\u{a7}'; // section sign — kept out of source as a literal citation
        let store = store_with_body("1", &format!("see ARCHITECTURE.md#{m}3 for layer"));
        let v = check_style_atomic("spec", &store, &default_ruleset());
        assert!(!v
            .iter()
            .any(|x| x.rule_id == "cross_doc_reference_explicit"));
    }
}
