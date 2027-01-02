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

const INLINE_TOKEN_CAP: usize = 16;
const INLINE_VERSION_CAP: usize = 8;

#[inline]
const fn bytes_eq_ignore_ascii_case(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if !a[i].eq_ignore_ascii_case(&b[i]) {
            return false;
        }
        i += 1;
    }
    true
}

/// Bit in a `u64` mask for `word` if it matches an entry of [`DISTINCT_MODEL_WORDS`]
/// (ASCII case-insensitive), or `0` otherwise.
#[inline]
const fn distinct_word_bit_ci(word: &str) -> u64 {
    let b = word.as_bytes();
    let len = b.len();
    if len < 3 || len > 12 {
        return 0;
    }
    match (len, b[0].to_ascii_lowercase()) {
        (3, b'a') if bytes_eq_ignore_ascii_case(b, b"air") => 1 << 16,
        (3, b'p') if bytes_eq_ignore_ascii_case(b, b"pro") => 1 << 14,
        (3, b's') if bytes_eq_ignore_ascii_case(b, b"sol") => 1 << 36,
        (4, b'f') if bytes_eq_ignore_ascii_case(b, b"fast") => 1 << 11,
        (4, b'l') if bytes_eq_ignore_ascii_case(b, b"lite") => 1 << 9,
        (4, b'l') if bytes_eq_ignore_ascii_case(b, b"luna") => 1 << 37,
        (4, b'm') if bytes_eq_ignore_ascii_case(b, b"mini") => 1 << 4,
        (4, b'n') if bytes_eq_ignore_ascii_case(b, b"nano") => 1 << 5,
        (4, b'n') if bytes_eq_ignore_ascii_case(b, b"neon") => 1 << 27,
        (4, b'o') if bytes_eq_ignore_ascii_case(b, b"opus") => 1 << 32,
        (4, b't') if bytes_eq_ignore_ascii_case(b, b"tiny") => 1 << 7,
        (5, b'a') if bytes_eq_ignore_ascii_case(b, b"agent") => 1 << 2,
        (5, b'a') if bytes_eq_ignore_ascii_case(b, b"audio") => 1 << 18,
        (5, b'a') if bytes_eq_ignore_ascii_case(b, b"argon") => 1 << 29,
        (5, b'a') if bytes_eq_ignore_ascii_case(b, b"astra") => 1 << 35,
        (5, b'e') if bytes_eq_ignore_ascii_case(b, b"embed") => 1 << 22,
        (5, b'f') if bytes_eq_ignore_ascii_case(b, b"flash") => 1 << 13,
        (5, b'h') if bytes_eq_ignore_ascii_case(b, b"haiku") => 1 << 34,
        (5, b'i') if bytes_eq_ignore_ascii_case(b, b"image") => 1 << 17,
        (5, b'm') if bytes_eq_ignore_ascii_case(b, b"micro") => 1 << 6,
        (5, b's') if bytes_eq_ignore_ascii_case(b, b"swarm") => 1 << 3,
        (5, b's') if bytes_eq_ignore_ascii_case(b, b"small") => 1 << 8,
        (5, b's') if bytes_eq_ignore_ascii_case(b, b"spark") => 1 << 10,
        (5, b't') if bytes_eq_ignore_ascii_case(b, b"turbo") => 1 << 12,
        (5, b'u') if bytes_eq_ignore_ascii_case(b, b"ultra") => 1 << 15,
        (5, b'v') if bytes_eq_ignore_ascii_case(b, b"voice") => 1 << 19,
        (5, b'v') if bytes_eq_ignore_ascii_case(b, b"video") => 1 << 20,
        (6, b'c') if bytes_eq_ignore_ascii_case(b, b"carbon") => 1 << 28,
        (6, b'h') if bytes_eq_ignore_ascii_case(b, b"helium") => 1 << 30,
        (6, b'r') if bytes_eq_ignore_ascii_case(b, b"router") => 1 << 1,
        (6, b's') if bytes_eq_ignore_ascii_case(b, b"search") => 1 << 24,
        (6, b's') if bytes_eq_ignore_ascii_case(b, b"sonnet") => 1 << 33,
        (6, b'v') if bytes_eq_ignore_ascii_case(b, b"vision") => 1 << 26,
        (8, b'h') if bytes_eq_ignore_ascii_case(b, b"hydrogen") => 1 << 31,
        (8, b'r') if bytes_eq_ignore_ascii_case(b, b"realtime") => 1 << 21,
        (8, b'r') if bytes_eq_ignore_ascii_case(b, b"research") => 1 << 25,
        (9, b'e') if bytes_eq_ignore_ascii_case(b, b"embedding") => 1 << 23,
        (12, b'o') if bytes_eq_ignore_ascii_case(b, b"orchestrator") => 1 << 0,
        _ => 0,
    }
}

/// Compile-time proof that [`distinct_word_bit_ci`] stays in exact 1:1 sync with
/// [`DISTINCT_MODEL_WORDS`].
const _: () = {
    assert!(DISTINCT_MODEL_WORDS.len() <= 64);
    let mut seen = 0u64;
    let mut i = 0;
    while i < DISTINCT_MODEL_WORDS.len() {
        let bit = distinct_word_bit_ci(DISTINCT_MODEL_WORDS[i]);
        assert!(bit == (1u64 << i));
        seen |= bit;
        i += 1;
    }
    assert!(seen == (1u64 << DISTINCT_MODEL_WORDS.len()) - 1);
};

#[inline]
fn distinct_word_bit_exact(word: &str) -> u64 {
    let bit = distinct_word_bit_ci(word);
    if bit != 0 && word.bytes().all(|b| !b.is_ascii_uppercase()) {
        bit
    } else {
        0
    }
}

#[inline]
fn is_all_ascii_digits(token: &str) -> bool {
    let bytes = token.as_bytes();
    !bytes.is_empty() && bytes[0].is_ascii_digit() && bytes.iter().all(u8::is_ascii_digit)
}

#[inline]
fn parse_two_ascii_digits(token: &str) -> Option<u8> {
    let bytes = token.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_digit() && bytes[1].is_ascii_digit() {
        Some((bytes[0] - b'0') * 10 + (bytes[1] - b'0'))
    } else {
        None
    }
}

#[inline]
fn providers_compatible(pa: Option<&str>, pb: Option<&str>) -> bool {
    match (pa, pb) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => true,
    }
}

/// Zero-allocation token container for model spellings.
///
/// Stores direct slices into the input `&str` (original casing; compared with
/// `eq_ignore_ascii_case`) up to [`INLINE_TOKEN_CAP`]. Spills to `Vec<&str>` beyond 16 tokens,
/// and falls back to owned normalized strings only when a bracketed tag splits two adjacent
/// ASCII alphanumeric runs (`foo[1m]bar` -> `"foobar"`).
#[allow(clippy::large_enum_variant)]
enum Tokens<'a> {
    Inline {
        buf: [&'a str; INLINE_TOKEN_CAP],
        len: usize,
    },
    Spilled(Vec<&'a str>),
    Owned(Vec<String>),
}

impl<'a> Tokens<'a> {
    #[inline]
    fn push_slice(
        inline: &mut [&'a str; INLINE_TOKEN_CAP],
        len: &mut usize,
        spilled: &mut Option<Vec<&'a str>>,
        slice: &'a str,
    ) {
        if let Some(vec) = spilled {
            vec.push(slice);
        } else if *len < INLINE_TOKEN_CAP {
            inline[*len] = slice;
            *len += 1;
        } else {
            let mut vec = Vec::with_capacity(INLINE_TOKEN_CAP * 2);
            vec.extend_from_slice(&inline[..*len]);
            vec.push(slice);
            *spilled = Some(vec);
        }
    }

    fn parse(text: &'a str) -> Self {
        let bytes = text.as_bytes();
        let mut inline = [""; INLINE_TOKEN_CAP];
        let mut len = 0usize;
        let mut spilled: Option<Vec<&'a str>> = None;
        let mut tok_start: Option<usize> = None;
        let mut square = 0usize;
        let mut round = 0usize;
        // True iff a visible ASCII alphanumeric run ended by entering a hidden bracket span
        // with no visible non-alphanumeric separator since. Seeing a visible ASCII alphanumeric
        // byte while this is true means `strip_context_tags` merges the two runs into one token.
        let mut prev_ended_at_hidden = false;

        for (i, &b) in bytes.iter().enumerate() {
            if square == 0 && round == 0 {
                if b.is_ascii_alphanumeric() {
                    if prev_ended_at_hidden {
                        return Self::Owned(normalized_tokens(text));
                    }
                    if tok_start.is_none() {
                        tok_start = Some(i);
                    }
                } else if b == b'[' {
                    if let Some(start) = tok_start.take() {
                        Self::push_slice(&mut inline, &mut len, &mut spilled, &text[start..i]);
                        prev_ended_at_hidden = true;
                    }
                    square = 1;
                } else if b == b'(' {
                    if let Some(start) = tok_start.take() {
                        Self::push_slice(&mut inline, &mut len, &mut spilled, &text[start..i]);
                        prev_ended_at_hidden = true;
                    }
                    round = 1;
                } else {
                    prev_ended_at_hidden = false;
                    if let Some(start) = tok_start.take() {
                        Self::push_slice(&mut inline, &mut len, &mut spilled, &text[start..i]);
                    }
                }
            } else {
                match b {
                    b'[' => square += 1,
                    b']' if square > 0 => square -= 1,
                    b'(' => round += 1,
                    b')' if round > 0 => round -= 1,
                    _ => {}
                }
            }
        }
        if let Some(start) = tok_start {
            Self::push_slice(&mut inline, &mut len, &mut spilled, &text[start..]);
        }
        match spilled {
            Some(vec) => Self::Spilled(vec),
            None => Self::Inline { buf: inline, len },
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len,
            Self::Spilled(v) => v.len(),
            Self::Owned(v) => v.len(),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    fn at(&self, idx: usize) -> &str {
        match self {
            Self::Inline { buf, .. } => buf[idx],
            Self::Spilled(v) => v[idx],
            Self::Owned(v) => v[idx].as_str(),
        }
    }

    #[inline]
    fn prefix_eq_ignore_ascii_case(
        &self,
        self_len: usize,
        other: &Tokens<'_>,
        other_len: usize,
    ) -> bool {
        if self_len != other_len {
            return false;
        }
        for i in 0..self_len {
            if !self.at(i).eq_ignore_ascii_case(other.at(i)) {
                return false;
            }
        }
        true
    }

    /// Zero-allocation equivalent of [`split_date_stamp`]: returns `(base_len, has_date)`.
    fn split_date_stamp_len(&self) -> (usize, bool) {
        let len = self.len();
        if len > 1 {
            let last = self.at(len - 1);
            if last.len() == 8 && last.starts_with("20") && is_all_ascii_digits(last) {
                return (len - 1, true);
            }
        }
        if len >= 4 {
            let year = self.at(len - 3);
            let month = self.at(len - 2);
            let day = self.at(len - 1);
            let valid_year = year.len() == 4 && year.starts_with("20") && is_all_ascii_digits(year);
            let valid_month = parse_two_ascii_digits(month).is_some_and(|m| (1..=12).contains(&m));
            let valid_day = parse_two_ascii_digits(day).is_some_and(|d| (1..=31).contains(&d));
            if valid_year && valid_month && valid_day {
                return (len - 3, true);
            }
        }
        (len, false)
    }
}

struct ParsedTokens<'a> {
    tokens: Tokens<'a>,
    base_len: usize,
    has_date: bool,
}

impl<'a> ParsedTokens<'a> {
    #[inline]
    fn parse(text: &'a str) -> Self {
        let tokens = Tokens::parse(text);
        let (base_len, has_date) = tokens.split_date_stamp_len();
        Self {
            tokens,
            base_len,
            has_date,
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    #[inline]
    fn same_canonical(&self, other: &ParsedTokens<'_>) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        if self.tokens.prefix_eq_ignore_ascii_case(
            self.tokens.len(),
            &other.tokens,
            other.tokens.len(),
        ) {
            return true;
        }
        (!self.has_date || !other.has_date)
            && self
                .tokens
                .prefix_eq_ignore_ascii_case(self.base_len, &other.tokens, other.base_len)
    }
}

enum SmallVersions {
    Inline {
        buf: [u64; INLINE_VERSION_CAP],
        len: usize,
    },
    Spilled(Vec<u64>),
}

impl SmallVersions {
    #[inline]
    fn new() -> Self {
        Self::Inline {
            buf: [0; INLINE_VERSION_CAP],
            len: 0,
        }
    }

    #[inline]
    fn push(&mut self, value: u64) {
        match self {
            Self::Inline { buf, len } => {
                if *len < INLINE_VERSION_CAP {
                    buf[*len] = value;
                    *len += 1;
                } else {
                    let mut vec = Vec::with_capacity(INLINE_VERSION_CAP * 2);
                    vec.extend_from_slice(&buf[..*len]);
                    vec.push(value);
                    *self = Self::Spilled(vec);
                }
            }
            Self::Spilled(vec) => vec.push(value),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[u64] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Spilled(vec) => vec.as_slice(),
        }
    }
}

#[allow(clippy::large_enum_variant)]
enum CoreWords<'a> {
    Inline {
        buf: [&'a str; INLINE_TOKEN_CAP],
        len: usize,
    },
    Spilled(Vec<&'a str>),
    Owned(Vec<String>),
}

impl<'a> CoreWords<'a> {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len,
            Self::Spilled(v) => v.len(),
            Self::Owned(v) => v.len(),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    fn at(&self, idx: usize) -> &str {
        match self {
            Self::Inline { buf, .. } => buf[idx],
            Self::Spilled(v) => v[idx],
            Self::Owned(v) => v[idx].as_str(),
        }
    }

    #[inline]
    fn contains_ignore_ascii_case(&self, target: &str) -> bool {
        for i in 0..self.len() {
            if self.at(i).eq_ignore_ascii_case(target) {
                return true;
            }
        }
        false
    }
}

struct CoreAndVersions<'a> {
    words: CoreWords<'a>,
    versions: SmallVersions,
    distinct_mask: u64,
}

impl<'a> CoreAndVersions<'a> {
    fn from_tokens(tokens: &Tokens<'a>, base_len: usize) -> Self {
        let mut versions = SmallVersions::new();
        let mut distinct_mask = 0u64;

        match tokens {
            Tokens::Inline { buf, .. } => {
                let mut words_buf = [""; INLINE_TOKEN_CAP];
                let mut words_len = 0usize;
                for &token in &buf[..base_len] {
                    if is_all_ascii_digits(token) {
                        if let Ok(number) = token.parse::<u64>() {
                            versions.push(number);
                        }
                    } else if level_word(token).is_none()
                        && !token.eq_ignore_ascii_case(THINKING_WORD)
                    {
                        distinct_mask |= distinct_word_bit_ci(token);
                        words_buf[words_len] = token;
                        words_len += 1;
                    }
                }
                Self {
                    words: CoreWords::Inline {
                        buf: words_buf,
                        len: words_len,
                    },
                    versions,
                    distinct_mask,
                }
            }
            Tokens::Spilled(vec) => {
                let mut words_buf = [""; INLINE_TOKEN_CAP];
                let mut words_len = 0usize;
                let mut spilled: Option<Vec<&'a str>> = None;
                for &token in &vec[..base_len] {
                    if is_all_ascii_digits(token) {
                        if let Ok(number) = token.parse::<u64>() {
                            versions.push(number);
                        }
                    } else if level_word(token).is_none()
                        && !token.eq_ignore_ascii_case(THINKING_WORD)
                    {
                        distinct_mask |= distinct_word_bit_ci(token);
                        Tokens::push_slice(&mut words_buf, &mut words_len, &mut spilled, token);
                    }
                }
                let words = match spilled {
                    Some(v) => CoreWords::Spilled(v),
                    None => CoreWords::Inline {
                        buf: words_buf,
                        len: words_len,
                    },
                };
                Self {
                    words,
                    versions,
                    distinct_mask,
                }
            }
            Tokens::Owned(vec) => {
                let mut owned = Vec::new();
                for token in &vec[..base_len] {
                    if is_all_ascii_digits(token) {
                        if let Ok(number) = token.parse::<u64>() {
                            versions.push(number);
                        }
                    } else if level_word(token).is_none()
                        && !token.eq_ignore_ascii_case(THINKING_WORD)
                    {
                        distinct_mask |= distinct_word_bit_ci(token);
                        owned.push(token.clone());
                    }
                }
                Self {
                    words: CoreWords::Owned(owned),
                    versions,
                    distinct_mask,
                }
            }
        }
    }
}

#[inline]
fn extract_versions(tokens: &Tokens<'_>, base_len: usize) -> SmallVersions {
    let mut versions = SmallVersions::new();
    for i in 0..base_len {
        let token = tokens.at(i);
        if is_all_ascii_digits(token)
            && let Ok(number) = token.parse::<u64>()
        {
            versions.push(number);
        }
    }
    versions
}

/// Evaluate liberal core/version/distinct-word compatibility between pre-parsed `pw` and
/// a candidate's tokenized base prefix without building intermediate core/version buffers.
fn liberal_core_matches(pw: &CoreAndVersions<'_>, toks: &Tokens<'_>, base_len: usize) -> bool {
    if pw.words.is_empty() {
        return false;
    }
    let pw_vers = pw.versions.as_slice();
    let mut ver_idx = 0usize;
    let mut mask_b = 0u64;
    let mut has_core_b = false;

    for i in 0..base_len {
        let token = toks.at(i);
        if is_all_ascii_digits(token) {
            if let Ok(number) = token.parse::<u64>() {
                if ver_idx < pw_vers.len() && pw_vers[ver_idx] != number {
                    return false;
                }
                ver_idx += 1;
            }
        } else if level_word(token).is_none() && !token.eq_ignore_ascii_case(THINKING_WORD) {
            has_core_b = true;
            mask_b |= distinct_word_bit_ci(token);
        }
    }

    if !has_core_b || mask_b != pw.distinct_mask {
        return false;
    }

    // Check `is_word_subset(core_b, pw.words)` first.
    let mut b_in_a = true;
    for i in 0..base_len {
        let token = toks.at(i);
        if !is_all_ascii_digits(token)
            && level_word(token).is_none()
            && !token.eq_ignore_ascii_case(THINKING_WORD)
            && !pw.words.contains_ignore_ascii_case(token)
        {
            b_in_a = false;
            break;
        }
    }
    if b_in_a {
        return true;
    }

    // Otherwise check `is_word_subset(pw.words, core_b)`. Every word in `pw.words` is
    // already non-digit, non-level, and non-thinking, so a case-insensitive match against
    // `toks[..base_len]` guarantees membership in `core_b`.
    for j in 0..pw.words.len() {
        let w = pw.words.at(j);
        let mut found = false;
        for i in 0..base_len {
            if toks.at(i).eq_ignore_ascii_case(w) {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

/// Pre-parsed query representation built once outside the catalog scan loop in
/// [`resolve_in_models`] (and reused by [`same_model_liberal`]).
struct ParsedWanted<'a> {
    provider: Option<&'a str>,
    bare: &'a str,
    bare_tokens: ParsedTokens<'a>,
    stripped_provider: Option<&'a str>,
    stripped_bare: &'a str,
    /// `None` when `stripped_bare == bare` (reuses `bare_tokens`).
    stripped_tokens: Option<ParsedTokens<'a>>,
    core: CoreAndVersions<'a>,
}

impl<'a> ParsedWanted<'a> {
    fn parse(raw: &'a str) -> Self {
        let (provider, bare) = split_provider(raw);
        let bare_tokens = ParsedTokens::parse(bare);

        let stripped_full = strip_model_suffix(raw);
        let (stripped_provider, stripped_bare) = if stripped_full == raw {
            (provider, bare)
        } else {
            split_provider(stripped_full)
        };
        let stripped_tokens = if stripped_bare == bare {
            None
        } else {
            Some(ParsedTokens::parse(stripped_bare))
        };

        let core_input = strip_model_suffix(bare);
        let core = if core_input == bare {
            CoreAndVersions::from_tokens(&bare_tokens.tokens, bare_tokens.base_len)
        } else if core_input == stripped_bare
            && let Some(st) = &stripped_tokens
        {
            CoreAndVersions::from_tokens(&st.tokens, st.base_len)
        } else {
            let ct = ParsedTokens::parse(core_input);
            CoreAndVersions::from_tokens(&ct.tokens, ct.base_len)
        };

        Self {
            provider,
            bare,
            bare_tokens,
            stripped_provider,
            stripped_bare,
            stripped_tokens,
            core,
        }
    }

    #[inline]
    fn stripped_tokens(&self) -> &ParsedTokens<'a> {
        self.stripped_tokens.as_ref().unwrap_or(&self.bare_tokens)
    }
}

fn same_model_liberal_with_wanted(pw: &ParsedWanted<'_>, other: &str) -> bool {
    let bare_other = bare_name(other);
    if pw.bare.eq_ignore_ascii_case(bare_other) {
        return true;
    }
    let stripped_other = strip_model_suffix(other);
    let stripped_bare_other = if stripped_other == other {
        bare_other
    } else {
        bare_name(stripped_other)
    };
    if pw.stripped_bare.eq_ignore_ascii_case(stripped_bare_other) {
        return true;
    }

    let mut bare_toks: Option<ParsedTokens<'_>> = None;
    let mut stripped_toks: Option<ParsedTokens<'_>> = None;

    if !pw.bare_tokens.is_empty() {
        let bt = bare_toks.get_or_insert_with(|| ParsedTokens::parse(bare_other));
        if pw.bare_tokens.same_canonical(bt) {
            return true;
        }
    }
    if pw.stripped_tokens.is_some() || stripped_bare_other != bare_other {
        let pw_st = pw.stripped_tokens();
        if !pw_st.is_empty() {
            let st_matches = if stripped_bare_other == bare_other {
                let bt = bare_toks.get_or_insert_with(|| ParsedTokens::parse(bare_other));
                pw_st.same_canonical(bt)
            } else {
                let st =
                    stripped_toks.get_or_insert_with(|| ParsedTokens::parse(stripped_bare_other));
                pw_st.same_canonical(st)
            };
            if st_matches {
                return true;
            }
        }
    }

    if pw.core.words.is_empty() {
        return false;
    }
    let core_input = strip_model_suffix(bare_other);
    if core_input == bare_other {
        let bt = bare_toks.get_or_insert_with(|| ParsedTokens::parse(bare_other));
        liberal_core_matches(&pw.core, &bt.tokens, bt.base_len)
    } else if core_input == stripped_bare_other {
        let st = stripped_toks.get_or_insert_with(|| ParsedTokens::parse(stripped_bare_other));
        liberal_core_matches(&pw.core, &st.tokens, st.base_len)
    } else {
        let ct = ParsedTokens::parse(core_input);
        liberal_core_matches(&pw.core, &ct.tokens, ct.base_len)
    }
}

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
    match word.len() {
        3 => {
            if word.eq_ignore_ascii_case("off") {
                Some(0)
            } else if word.eq_ignore_ascii_case("low") {
                Some(2)
            } else if word.eq_ignore_ascii_case("max") {
                Some(6)
            } else {
                None
            }
        }
        4 => {
            if word.eq_ignore_ascii_case("none") {
                Some(0)
            } else if word.eq_ignore_ascii_case("high") {
                Some(4)
            } else {
                None
            }
        }
        5 => word.eq_ignore_ascii_case("xhigh").then_some(5),
        6 => word.eq_ignore_ascii_case("medium").then_some(3),
        7 => word.eq_ignore_ascii_case("minimal").then_some(1),
        _ => None,
    }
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
    while let Some((base, suffix)) = trimmed.rsplit_once(['-', ':']) {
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
    let pa = ParsedTokens::parse(ba);
    if pa.is_empty() {
        return false;
    }
    let pb = ParsedTokens::parse(bb);
    pa.same_canonical(&pb)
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
    if !providers_compatible(pa, pb) {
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
    if same_model(a, b) {
        return true;
    }
    let sa = strip_model_suffix(a);
    let sb = strip_model_suffix(b);
    if sa == a && sb == b {
        return false;
    }
    same_model(sa, sb)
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
    let mut mask_a = 0u64;
    for word in a {
        mask_a |= distinct_word_bit_exact(word);
    }
    let mut mask_b = 0u64;
    for word in b {
        mask_b |= distinct_word_bit_exact(word);
    }
    mask_a != mask_b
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
    if bare_name(a).eq_ignore_ascii_case(bare_name(b)) {
        return true;
    }
    let pw = ParsedWanted::parse(a);
    same_model_liberal_with_wanted(&pw, b)
}

/// Whether `named` names `spelled`: the same model ([`same_model`]), or `named`'s normalized
/// bare words in a contiguous run among `spelled`'s words (`opus` names `claude-opus-5-5`
/// and `"Claude Opus 5.5"`, never `opus2`), without crossing distinct model/variant qualifiers
/// or conflicting numeric versions.
pub fn names_spelling(named: &str, spelled: &str) -> bool {
    let wanted = Tokens::parse(bare_name(named));
    if wanted.is_empty() {
        return false;
    }
    if same_model(named, spelled) {
        return true;
    }
    let parsed_a = ParsedTokens::parse(strip_model_suffix(bare_name(named)));
    let parsed_b = ParsedTokens::parse(strip_model_suffix(bare_name(spelled)));
    let core_a = CoreAndVersions::from_tokens(&parsed_a.tokens, parsed_a.base_len);

    // Check distinct-word bitmask and version compatibility in a single pass over `parsed_b`.
    let ver_a = core_a.versions.as_slice();
    let mut ver_idx = 0usize;
    let mut mask_b = 0u64;
    for i in 0..parsed_b.base_len {
        let token = parsed_b.tokens.at(i);
        if is_all_ascii_digits(token) {
            if let Ok(number) = token.parse::<u64>() {
                if ver_idx < ver_a.len() && ver_a[ver_idx] != number {
                    return false;
                }
                ver_idx += 1;
            }
        } else if level_word(token).is_none() && !token.eq_ignore_ascii_case(THINKING_WORD) {
            mask_b |= distinct_word_bit_ci(token);
        }
    }
    if core_a.distinct_mask != mask_b {
        return false;
    }

    let haystack = Tokens::parse(spelled);
    let wlen = wanted.len();
    let hlen = haystack.len();
    if hlen < wlen {
        return false;
    }
    for start in 0..=(hlen - wlen) {
        let mut matched = true;
        for offset in 0..wlen {
            if !haystack
                .at(start + offset)
                .eq_ignore_ascii_case(wanted.at(offset))
            {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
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
    // Safe tier-0 exact fast path: tier 0 beats all tiers >= 1, and duplicate exact matches
    // have identical `offer.model` (hence identical version tuples), so earliest index wins.
    if let Some(exact) = models.iter().find(|offer| offer.model == wanted) {
        return Some(exact.model.as_str());
    }

    let pw = ParsedWanted::parse(wanted);
    let mut best: Option<(u8, SmallVersions, &'a str)> = None;

    for offer in models {
        let offer_model = offer.model.as_str();
        // Tier 1: exact case-insensitive match. Tier 0 is ruled out above, and ASCII-case
        // equivalent ids yield identical version tuples, so earliest index always wins.
        if offer_model.eq_ignore_ascii_case(wanted) {
            return Some(offer_model);
        }

        let best_tier = best.as_ref().map_or(u8::MAX, |(t, _, _)| *t);

        let (po, bo) = split_provider(offer_model);
        let providers_compat = providers_compatible(pw.provider, po);

        let stripped_offer = strip_model_suffix(offer_model);
        let same_as_unstripped = stripped_offer == offer_model;
        let (stripped_po, stripped_bo) = if same_as_unstripped {
            (po, bo)
        } else {
            split_provider(stripped_offer)
        };
        let stripped_providers_compat = if same_as_unstripped {
            providers_compat
        } else {
            providers_compatible(pw.stripped_provider, stripped_po)
        };

        let mut raw_tier2 = (providers_compat && pw.bare.eq_ignore_ascii_case(bo))
            || (stripped_providers_compat && pw.stripped_bare.eq_ignore_ascii_case(stripped_bo));
        let mut raw_tier3 = !raw_tier2
            && best_tier >= 3
            && (pw.bare.eq_ignore_ascii_case(bo)
                || pw.stripped_bare.eq_ignore_ascii_case(stripped_bo));

        let mut bare_toks: Option<ParsedTokens<'_>> = None;
        let mut stripped_toks: Option<ParsedTokens<'_>> = None;

        if !raw_tier2 {
            let need_bare_cmp = providers_compat || (!raw_tier3 && best_tier >= 3);
            let need_stripped_cmp = (stripped_providers_compat || (!raw_tier3 && best_tier >= 3))
                && (pw.stripped_tokens.is_some()
                    || stripped_bo != bo
                    || stripped_providers_compat != providers_compat);

            if need_bare_cmp && !pw.bare_tokens.is_empty() {
                let bt = bare_toks.get_or_insert_with(|| ParsedTokens::parse(bo));
                if pw.bare_tokens.same_canonical(bt) {
                    if providers_compat {
                        raw_tier2 = true;
                    } else if best_tier >= 3 {
                        raw_tier3 = true;
                    }
                }
            }

            if !raw_tier2 && need_stripped_cmp {
                let pw_st = pw.stripped_tokens();
                if !pw_st.is_empty() {
                    let st_matches = if stripped_bo == bo {
                        let bt = bare_toks.get_or_insert_with(|| ParsedTokens::parse(bo));
                        pw_st.same_canonical(bt)
                    } else {
                        let st =
                            stripped_toks.get_or_insert_with(|| ParsedTokens::parse(stripped_bo));
                        pw_st.same_canonical(st)
                    };
                    if st_matches {
                        if stripped_providers_compat {
                            raw_tier2 = true;
                        } else if best_tier >= 3 {
                            raw_tier3 = true;
                        }
                    }
                }
            }
        }

        let matched_tier: Option<u8> = if raw_tier2 {
            Some(2)
        } else if raw_tier3 {
            Some(3)
        } else if best_tier >= 4 {
            let core_input = strip_model_suffix(bo);
            let model_liberal = if !pw.core.words.is_empty() {
                if core_input == bo {
                    let bt = bare_toks.get_or_insert_with(|| ParsedTokens::parse(bo));
                    liberal_core_matches(&pw.core, &bt.tokens, bt.base_len)
                } else if core_input == stripped_bo {
                    let st = stripped_toks.get_or_insert_with(|| ParsedTokens::parse(stripped_bo));
                    liberal_core_matches(&pw.core, &st.tokens, st.base_len)
                } else {
                    let ct = ParsedTokens::parse(core_input);
                    liberal_core_matches(&pw.core, &ct.tokens, ct.base_len)
                }
            } else {
                false
            };

            if model_liberal
                || offer
                    .label
                    .as_deref()
                    .is_some_and(|label| same_model_liberal_with_wanted(&pw, label))
            {
                Some(4)
            } else {
                None
            }
        } else {
            None
        };

        let Some(tier) = matched_tier else {
            continue;
        };

        if tier > best_tier {
            continue;
        }

        let core_input = strip_model_suffix(bo);
        let ver = if core_input == bo {
            let bt = bare_toks.get_or_insert_with(|| ParsedTokens::parse(bo));
            extract_versions(&bt.tokens, bt.base_len)
        } else if core_input == stripped_bo {
            let st = stripped_toks.get_or_insert_with(|| ParsedTokens::parse(stripped_bo));
            extract_versions(&st.tokens, st.base_len)
        } else {
            let ct = ParsedTokens::parse(core_input);
            extract_versions(&ct.tokens, ct.base_len)
        };

        let replace = match &best {
            None => true,
            Some((bt, bv, _)) => tier < *bt || (tier == *bt && ver.as_slice() > bv.as_slice()),
        };
        if replace {
            best = Some((tier, ver, offer_model));
        }
    }

    best.map(|(_, _, model)| model)
}
