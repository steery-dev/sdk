//! Unified, liberal model spelling normalization, equivalence, and catalog resolution.
//!
//! One canonical home shared by the Steery server, runtime, and every harness driver:
//! - [`same_model`]: exact or provider-compatible canonical identity (case, separator,
//!   bracketed context tag, and optional single-sided date snapshot normalized).
//! - [`same_bare_model`]: [`same_model`] ignoring provider prefixes (road swaps).
//! - [`same_model_liberal`]: cross-harness alias and suffix equivalence (`opus-5.5` ↔
//!   `hydro-claude/claude-opus-5-5`, `steery-claude/claude-haiku-5-5` ↔ `haiku`,
//!   `gpt-6.3-astra` ↔ `astra`) without crossing model families, distinct variant qualifiers
//!   ([`DISTINCT_MODEL_WORDS`]), or conflicting versions.
//! - [`resolve_in_models`]: resolve a requested model spelling against a driver's reported
//!   [`crate::wire::harness::Model`] catalog.

use std::borrow::Cow;

use crate::wire::harness::Model;

/// Every thinking level a harness names, least first, one entry per level holding every
/// harness's spelling of it (Codex says `none`, omp and pi `off`). The scale a level is
/// carried along to one a model takes, and the words a level read from a session is known by.
pub const THINKING_SCALE: [&[&str]; 7] = [
    &["none", "off"],
    &["minimal"],
    &["low"],
    &["medium"],
    &["high"],
    &["xhigh"],
    &["max"],
];

/// The word a model's spelling may end in besides a level, as in `-thinking`
/// ([`strip_model_suffix`]).
pub const THINKING_WORD: &str = "thinking";

/// Model family and variant/role qualifier tokens that distinguish a different model (with
/// distinct capabilities, wrapper modes, modalities, or thinking selectors) from another model
/// sharing the same vendor or family word: `gemini-pro-orchestrator-neon` != `gemini-4-neon`,
/// `gemini-3.5-flash` != `gemini-3.1-flash-lite`, `gpt-6-astra` != `gpt-6-astra-mini`,
/// `claude-opus-5-5` != `claude-opus-5-5-fast`. Vendor prefixes (`claude`, `gpt`, `gemini`,
/// `anthropic`, `openai`, `google`) and release tags (`preview`, `latest`, `custom`) are
/// intentionally NOT listed so aliases like `opus-5.5` <-> `claude-opus-5-5` and `neon` <->
/// `gemini-4-neon` still match.
pub const DISTINCT_MODEL_WORDS: &[&str] = &[
    // Wrapper / routing / multi-agent modes
    "orchestrator",
    "router",
    "agent",
    "swarm",
    // Size / speed / tier variants
    "mini",
    "nano",
    "micro",
    "tiny",
    "small",
    "lite",
    "spark",
    "fast",
    "turbo",
    "flash",
    "pro",
    "ultra",
    "air",
    // Modality / specialized task variants
    "image",
    "audio",
    "voice",
    "video",
    "realtime",
    "embed",
    "embedding",
    "search",
    "research",
    "vision",
    // Distinct model families / roles
    "neon",
    "carbon",
    "argon",
    "helium",
    "hydrogen",
    "opus",
    "sonnet",
    "haiku",
    "astra",
    "sol",
    "luna",
];

/// Where `level` stands on [`THINKING_SCALE`], least first: nothing for a word no harness
/// names.
pub fn thinking_rank(level: &str) -> Option<usize> {
    THINKING_SCALE
        .iter()
        .position(|spellings| spellings.contains(&level))
}

/// Where a word of a model's spelling stands on [`THINKING_SCALE`], read without case: the
/// level that a harness which has no level of its own writes into the model's name
/// (`claude-opus-5-5-medium`).
pub fn level_word(word: &str) -> Option<usize> {
    THINKING_SCALE.iter().position(|spellings| {
        spellings
            .iter()
            .any(|spelled| spelled.eq_ignore_ascii_case(word))
    })
}

/// A model's provider prefix and bare model spelling, split at the last `/`.
///
/// Multi-segment provider prefixes (`openrouter/anthropic/claude-opus-5-5`) keep their
/// full road before the last `/` and the bare model name after it.
pub fn split_provider(model: &str) -> (Option<&str>, &str) {
    let trimmed = model.trim();
    match trimmed.rsplit_once('/') {
        Some((provider, bare)) if !provider.is_empty() && !bare.is_empty() => {
            (Some(provider), bare)
        }
        _ => (None, trimmed),
    }
}

/// The provider prefix of a `provider/model` spelling, if it has one.
pub fn model_provider(model: &str) -> Option<&str> {
    let (provider, rest) = model.split_once('/')?;
    (!provider.is_empty() && !rest.is_empty()).then_some(provider)
}

/// A model's spelling without its provider: `steery-claude/claude-opus-5-5` is
/// `claude-opus-5-5`.
pub fn bare_name(model: &str) -> &str {
    split_provider(model).1
}

/// Remove bracketed context or variant annotations (`[1m]`, `[200k]`, `(1m)`) from a
/// model spelling so `claude-opus-5-5[1m]` normalizes alongside `claude-opus-5-5`.
pub fn strip_context_tags(text: &str) -> Cow<'_, str> {
    if !text.contains('[') && !text.contains('(') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut square = 0usize;
    let mut round = 0usize;
    for ch in text.chars() {
        match ch {
            '[' => square += 1,
            ']' if square > 0 => square -= 1,
            '(' => round += 1,
            ')' if round > 0 => round -= 1,
            _ if square == 0 && round == 0 => out.push(ch),
            _ => {}
        }
    }
    Cow::Owned(out)
}

/// The words of a spelling: its runs of ASCII letters and digits (`claude-opus-5-5` is
/// `claude`, `opus`, `5`, `5`).
pub fn words(spelled: &str) -> impl Iterator<Item = &str> {
    spelled
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// Lowercased ASCII alphanumeric tokens of a bare spelling after stripping bracketed
/// context tags (`claude-opus-5.5[1m]` → `["claude", "opus", "5", "5"]`).
pub fn normalized_tokens(spelled: &str) -> Vec<String> {
    let clean = strip_context_tags(spelled);
    words(&clean)
        .map(|word| word.to_ascii_lowercase())
        .collect()
}

/// Strip a trailing date snapshot from normalized tokens: either an 8-digit `YYYYMMDD`
/// token (`20261101`) or a 3-token `YYYY`, `MM`, `DD` run (`2026`, `12`, `01`).
///
/// Returns `(tokens_without_date, optional_date_key)`.
pub fn split_date_stamp(tokens: &[String]) -> (&[String], Option<String>) {
    if let Some(last) = tokens.last()
        && tokens.len() > 1
        && last.len() == 8
        && last.starts_with("20")
        && last.bytes().all(|b| b.is_ascii_digit())
    {
        return (&tokens[..tokens.len() - 1], Some(last.clone()));
    }
    if tokens.len() >= 4 {
        let tail = &tokens[tokens.len() - 3..];
        let year = &tail[0];
        let month = &tail[1];
        let day = &tail[2];
        let valid_year =
            year.len() == 4 && year.starts_with("20") && year.bytes().all(|b| b.is_ascii_digit());
        let valid_month =
            month.len() == 2 && month.parse::<u8>().is_ok_and(|m| (1..=12).contains(&m));
        let valid_day = day.len() == 2 && day.parse::<u8>().is_ok_and(|d| (1..=31).contains(&d));
        if valid_year && valid_month && valid_day {
            return (
                &tokens[..tokens.len() - 3],
                Some(format!("{year}{month}{day}")),
            );
        }
    }
    (tokens, None)
}

/// Strip trailing thinking-level or `-thinking` suffixes (`-high`, `-xhigh`, `:high`,
/// `-thinking`) from a model spelling while keeping any `provider/` prefix intact.
pub fn strip_model_suffix(model: &str) -> &str {
    let bare = bare_name(model);
    let prefix_len = model.len() - bare.len();
    let mut trimmed = bare;
    loop {
        let Some((base, suffix)) = trimmed.rsplit_once(['-', ':']) else {
            break;
        };
        if base.is_empty()
            || (level_word(suffix).is_none() && !suffix.eq_ignore_ascii_case(THINKING_WORD))
        {
            break;
        }
        trimmed = base;
    }
    &model[..prefix_len + trimmed.len()]
}

/// The suffixes [`strip_model_suffix`] strips, as a Postgres regular expression anchored at
/// the end of a spelling, from the same words: SQL that compares two spellings' bases reads
/// `regexp_replace(<spelling>, <it>, '', 'i')`.
pub fn model_suffix_pattern() -> String {
    let words: Vec<&str> = THINKING_SCALE
        .iter()
        .flat_map(|spellings| spellings.iter().copied())
        .chain([THINKING_WORD])
        .collect();
    format!("([-:]({}))+$", words.join("|"))
}

/// Whether two bare model spellings (with providers already removed) share the same
/// canonical identity: identical normalized tokens, or matching base tokens when only one
/// side carries a trailing date snapshot.
fn same_canonical_bare(ba: &str, bb: &str) -> bool {
    if ba.eq_ignore_ascii_case(bb) {
        return true;
    }
    let ta = normalized_tokens(ba);
    let tb = normalized_tokens(bb);
    if ta.is_empty() || tb.is_empty() {
        return false;
    }
    if ta == tb {
        return true;
    }
    let (base_a, date_a) = split_date_stamp(&ta);
    let (base_b, date_b) = split_date_stamp(&tb);
    base_a == base_b && (date_a.is_none() || date_b.is_none())
}

/// Whether two spellings name the same model: identical or normalized bare identity (case,
/// dot/dash/underscore separators, bracketed context tags like `[1m]`, and single-sided
/// date snapshots), with compatible providers. Two different explicit providers never match
/// so distinct roads to the same model remain addressable.
pub fn same_model(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (pa, ba) = split_provider(a);
    let (pb, bb) = split_provider(b);
    if let (Some(pa), Some(pb)) = (pa, pb)
        && !pa.eq_ignore_ascii_case(pb)
    {
        return false;
    }
    same_canonical_bare(ba, bb)
}

/// Whether two spellings name the same bare model regardless of provider prefix
/// (`cliproxy/claude-opus-5.5` and `steery-claude/claude-opus-5-5`).
pub fn same_bare_model(a: &str, b: &str) -> bool {
    same_canonical_bare(bare_name(a), bare_name(b))
}

/// Whether two spellings name the same underlying model, ignoring thinking-level suffixes
/// (`gemini-4-neon-xhigh` matches `gemini-4-neon`, `provider/model-high` matches
/// `provider/model-low`). Models under two different explicit providers never match.
pub fn same_base_model(a: &str, b: &str) -> bool {
    same_model(a, b) || same_model(strip_model_suffix(a), strip_model_suffix(b))
}

/// Split a bare spelling (with thinking and date suffixes stripped) into its non-numeric,
/// non-level core family words and its numeric version tokens.
pub fn core_and_versions(spelled: &str) -> (Vec<String>, Vec<u64>) {
    let stripped = strip_model_suffix(bare_name(spelled));
    let tokens = normalized_tokens(stripped);
    let (base, _) = split_date_stamp(&tokens);
    let mut core = Vec::new();
    let mut versions = Vec::new();
    for token in base {
        if token.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(number) = token.parse::<u64>() {
                versions.push(number);
            }
        } else if level_word(token).is_none() && !token.eq_ignore_ascii_case(THINKING_WORD) {
            core.push(token.clone());
        }
    }
    (core, versions)
}

/// Whether two version digit sequences agree wherever both specify a component:
/// `[]` agrees with `[5, 5]`, `[5]` agrees with `[5, 5]`, `[5, 5]` disagrees with `[4, 1]`.
pub fn versions_compatible(a: &[u64], b: &[u64]) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| x == y)
}

/// Whether every word in `small` appears in `large`.
pub fn is_word_subset(small: &[String], large: &[String]) -> bool {
    !small.is_empty() && small.iter().all(|w| large.iter().any(|l| l == w))
}

/// Whether either token list carries a [`DISTINCT_MODEL_WORDS`] qualifier absent from the other.
pub fn has_unshared_distinct_word(a: &[String], b: &[String]) -> bool {
    let only_in = |left: &[String], right: &[String]| {
        left.iter().any(|word| {
            !right.iter().any(|other| other == word)
                && DISTINCT_MODEL_WORDS.contains(&word.as_str())
        })
    };
    only_in(a, b) || only_in(b, a)
}

/// Whether two spellings liberally refer to the same model across harness naming styles:
/// - same bare model (case, separators, provider prefix, context tags, date stamp, or
///   thinking suffix normalized), OR
/// - one spelling's core family words are a subset of the other's (`opus` ↔
///   `claude-opus-5-5`, `opus-5.5` ↔ `hydro-claude/claude-opus-5-5`,
///   `steery-claude/claude-haiku-5-5` ↔ `haiku`, `gpt-6.3-astra` ↔ `astra`), with no
///   unshared distinct model/variant qualifier (`orchestrator`, `mini`, `lite`, `pro`, …),
///   AND their numeric version components do not conflict.
///
/// Never matches across families (`claude-opus-5-5` vs `claude-sonnet-5`), across distinct
/// variants (`gemini-4-neon` vs `gemini-pro-orchestrator-neon`), or across conflicting
/// versions (`claude-opus-4-1` vs `claude-opus-5-5`).
pub fn same_model_liberal(a: &str, b: &str) -> bool {
    if same_bare_model(a, b) || same_bare_model(strip_model_suffix(a), strip_model_suffix(b)) {
        return true;
    }
    let (core_a, ver_a) = core_and_versions(a);
    let (core_b, ver_b) = core_and_versions(b);
    if core_a.is_empty() || core_b.is_empty() {
        return false;
    }
    (is_word_subset(&core_a, &core_b) || is_word_subset(&core_b, &core_a))
        && !has_unshared_distinct_word(&core_a, &core_b)
        && versions_compatible(&ver_a, &ver_b)
}

/// Whether `named` names `spelled`: the same model ([`same_model`]), or `named`'s normalized
/// bare words in a contiguous run among `spelled`'s words (`opus` names `claude-opus-5-5`
/// and `"Claude Opus 5.5"`, never `opus2`), without crossing distinct model/variant qualifiers
/// or conflicting numeric versions.
pub fn names_spelling(named: &str, spelled: &str) -> bool {
    let wanted = normalized_tokens(bare_name(named));
    if wanted.is_empty() {
        return false;
    }
    if same_model(named, spelled) {
        return true;
    }
    let (core_a, ver_a) = core_and_versions(named);
    let (core_b, ver_b) = core_and_versions(spelled);
    !has_unshared_distinct_word(&core_a, &core_b)
        && versions_compatible(&ver_a, &ver_b)
        && normalized_tokens(spelled)
            .windows(wanted.len())
            .any(|run| run == wanted.as_slice())
}

/// Resolve `wanted` liberally against a driver's reported [`Model`] catalog, returning the
/// single best native `provider/id` spelling:
/// 1. Exact id match (case-sensitive, then case-insensitive).
/// 2. Same provider-compatible canonical model ([`same_model`], or base after thinking suffix).
/// 3. Same canonical bare model across providers ([`same_bare_model`]).
/// 4. Liberal family/alias/version match ([`same_model_liberal`]) on id or label, respecting
///    [`DISTINCT_MODEL_WORDS`].
///
/// Ties break by newest numeric version tuple, then catalog order.
pub fn resolve_in_models<'a>(models: &'a [Model], wanted: &str) -> Option<&'a str> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return None;
    }
    models
        .iter()
        .enumerate()
        .filter_map(|(at, offer)| {
            let tier: u8 = if offer.model == wanted {
                0
            } else if offer.model.eq_ignore_ascii_case(wanted) {
                1
            } else if same_base_model(wanted, &offer.model) {
                2
            } else if same_bare_model(wanted, &offer.model)
                || same_bare_model(strip_model_suffix(wanted), strip_model_suffix(&offer.model))
            {
                3
            } else if same_model_liberal(wanted, &offer.model)
                || offer
                    .label
                    .as_deref()
                    .is_some_and(|label| same_model_liberal(wanted, label))
            {
                4
            } else {
                return None;
            };
            let (_, ver) = core_and_versions(&offer.model);
            Some(((tier, std::cmp::Reverse(ver), at), offer.model.as_str()))
        })
        .min_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, model)| model)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, label: Option<&str>) -> Model {
        Model {
            provider: id.split_once('/').map(|(p, _)| p.to_owned()),
            model: id.to_owned(),
            label: label.map(str::to_owned),
            thinking: Vec::new(),
            cost: None,
            runs: Vec::new(),
            access: None,
        }
    }

    #[test]
    fn distinct_model_words_prevent_cross_variant_matches() {
        assert!(!same_model_liberal("gpt-6-astra", "gpt-6-astra-mini"));
        assert!(!same_model_liberal(
            "claude-opus-5-5",
            "claude-opus-5-5-fast"
        ));
        assert!(!same_model_liberal(
            "gemini-4-neon",
            "gemini-pro-orchestrator-neon"
        ));
        assert!(!same_model_liberal(
            "gemini-3.5-flash",
            "gemini-3.5-flash-lite"
        ));
        for qualifier in [
            "router",
            "agent",
            "swarm",
            "micro",
            "tiny",
            "small",
            "image",
            "audio",
            "voice",
            "video",
            "realtime",
            "embed",
            "embedding",
            "search",
            "research",
            "vision",
        ] {
            let qualified = format!("gemini-4-neon-{qualifier}");
            assert!(
                !same_model_liberal("gemini-4-neon", &qualified),
                "expected qualifier {qualifier} to block liberal match"
            );
            assert!(
                !names_spelling("gemini-4-neon", &qualified),
                "expected qualifier {qualifier} to block names_spelling"
            );
        }
        assert!(!names_spelling("claude-opus-4-1", "claude-opus-5-5"));
        assert!(names_spelling("opus", "steery-claude/claude-opus-5-5"));
        assert!(same_model_liberal(
            "opus-5.5",
            "steery-claude/claude-opus-5-5"
        ));
        assert!(same_model_liberal(
            "openai-gateway/gpt-6.3-astra",
            "steery-openai/gpt-6.3-astra"
        ));
        assert!(same_model_liberal("neon", "gemini-4-neon"));
    }

    #[test]
    fn resolve_in_models_ranks_specificity_and_blocks_distinct_variants() {
        let variants_only = vec![
            model("steery-openai/gpt-6-astra-mini", Some("GPT-6 Astra Mini")),
            model(
                "steery-claude/claude-opus-5-5-fast",
                Some("Claude Opus 5.5 Fast"),
            ),
            model(
                "steery-google/gemini-pro-orchestrator-neon",
                Some("Gemini Pro Orchestrator Neon"),
            ),
            model(
                "steery-google/gemini-4-neon-router",
                Some("Gemini 4 Neon Router"),
            ),
            model(
                "steery-openai/gpt-6-astra-small",
                Some("GPT-6 Astra Small"),
            ),
            model(
                "steery-claude/claude-opus-5-5-vision",
                Some("Claude Opus 5.5 Vision"),
            ),
        ];
        assert_eq!(resolve_in_models(&variants_only, "gpt-6-astra"), None);
        assert_eq!(resolve_in_models(&variants_only, "claude-opus-5-5"), None);
        assert_eq!(resolve_in_models(&variants_only, "gemini-4-neon"), None);

        let catalog = vec![
            model("steery-openai/gpt-6-astra-mini", Some("GPT-6 Astra Mini")),
            model(
                "steery-claude/claude-opus-5-5-fast",
                Some("Claude Opus 5.5 Fast"),
            ),
            model("steery-claude/claude-opus-5-5", Some("Claude Opus 5.5")),
            model("steery-claude/claude-opus-5-6", Some("Claude Opus 5.6")),
            model("steery-openai/gpt-6.3-astra", Some("GPT-6.3 Astra")),
        ];
        assert_eq!(
            resolve_in_models(&catalog, "gpt-6-astra"),
            Some("steery-openai/gpt-6.3-astra")
        );
        assert_eq!(
            resolve_in_models(&catalog, "claude-opus-5-5"),
            Some("steery-claude/claude-opus-5-5")
        );
        assert_eq!(
            resolve_in_models(&catalog, "openai-gateway/gpt-6.3-astra"),
            Some("steery-openai/gpt-6.3-astra")
        );
        assert_eq!(
            resolve_in_models(&catalog, "opus"),
            Some("steery-claude/claude-opus-5-6")
        );
        assert_eq!(
            resolve_in_models(&catalog, "astra"),
            Some("steery-openai/gpt-6.3-astra")
        );
    }
}
