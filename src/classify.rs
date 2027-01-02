//! The one classifier of a harness's failure line (PROTOCOL.md §8). Both drivers and the
//! Steery runtime call [`classify`] so a failure line says the same [`Word`], [`Layer`] and
//! [`Evidence`] everywhere.

use crate::refusal::{ContextSizes, Evidence, GONE, Layer, Outcome, UNCLASSIFIED, Word};

/// Words of a line that say its harness is not signed in to its account.
const SIGNED_OUT: &[&str] = &[
    "not logged in",
    "run /login",
    "please log in",
    "please login",
    "re-login",
    "relogin",
    "login required",
    "sign in again",
    "sign-in required",
    "auth_unavailable",
    "auth_failed",
    "auth-failed",
    "authentication_failed",
    "authentication_error",
    "authentication required",
    "not authenticated",
    "unauthenticated",
    "no api key",
    "missing api key",
    "invalid api key",
    "invalid_api_key",
    "invalid x-api-key",
    "token expired",
    "token has expired",
    "session expired",
    "credentials expired",
    "expired credentials",
    "refresh token",
    "unauthorized",
];

/// Words of a line that say the conversation is over its model's context.
const CONTEXT_FULL: &[&str] = &[
    "context_size_exceeded",
    "context_length_exceeded",
    "context_window_exceeded",
    "contextwindowexceeded",
    "contextoverflow",
    "context_overflow",
    "prompt is too long",
    "input is too long",
    "request is too large",
    "exceeds the context window",
    "exceeds the maximum context",
    "exceeds the maximum number of tokens",
    "maximum context length",
    "token limit exceeded",
    "too many tokens",
];

/// A vendor's codes for a model that refused the request.
const REFUSAL_CODES: &[&str] = &[
    "refusal",
    "content_filter",
    "content_policy",
    "content_policy_violation",
    "safety",
    "safety_filter",
    "policy_violation",
];

/// Words of a line that say the model refused the request.
const REFUSED_REQUEST: &[&str] = &[
    "content_filter",
    "content_policy_violation",
    "safety_filter",
    "blocked by safety",
    "content moderation",
    "model refused",
    "policy refusal",
    "stop_reason: refusal",
    "stop_reason\":\"refusal",
    "finish_reason: refusal",
    "finish_reason\":\"refusal",
];

/// Words of a line that say the account's allowance is used up.
const LIMITED: &[&str] = &[
    "resource_exhausted",
    "resourceexhausted",
    "resource exhausted",
    "resource has been exhausted",
    "rate_limit",
    "rate limit",
    "rate-limit",
    "ratelimit",
    "usage_limit",
    "usage limit",
    "usagelimitexceeded",
    "too many requests",
    "quota reached",
    "quota exceeded",
    "quota_exceeded",
    "quota exhausted",
    "quota_exhausted",
    "quota limit",
    "quota_limit",
    "insufficient_quota",
    "out of quota",
    "exhausted your capacity",
    "hit your limit",
    "reached your limit",
];

/// Words of a line that say the provider is down or overloaded.
const UNAVAILABLE: &[&str] = &[
    "overloaded",
    "capacity exhausted",
    "bad gateway",
    "gateway timeout",
    "service unavailable",
    "temporarily unavailable",
    "internal server error",
];

/// Words of a line that say the service does not have the model the harness asked for. A
/// line says it only beside the word `model` (`model not found`, `404 … model …`), or by the
/// vendor's own code (`model_not_found`).
const MODEL_MISSING: &[&str] = &[
    "not found",
    "not_found",
    "does not exist",
    "doesn't exist",
    "not available",
    "not supported",
    "unknown model",
    "invalid model",
    "disallowed",
];

/// A classified unreachable or cut connection: the short cause shown in `evidence.line` and
/// the layer that owns it (`transport` for a short-lived cut, `harness` for a service out of
/// reach).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unreachable {
    pub cause: &'static str,
    pub layer: Layer,
}

/// The cause of a proxy that refused the connection. The status of its refusal is the
/// proxy's, never the model service's, so it is `offline` whatever status it names.
const PROXY: &str = "proxy refused the connection";

/// Why a harness could not reach its model service, in the short words the server shows,
/// by the words of its line: a code of the system (`ECONNREFUSED`) or the words a harness
/// writes beside it. The first cause whose words the line holds is the one. A cut connection
/// or stream is short-lived (`transport`); a service out of reach stays at `harness`.
const UNREACHABLE: &[(&str, Layer, &[&str])] = &[
    (
        "connection refused",
        Layer::Harness,
        &["econnrefused", "connection refused"],
    ),
    (
        "connection reset",
        Layer::Transport,
        &[
            "econnreset",
            "connection reset",
            "socket hang up",
            "socket closed",
            "connection closed",
            "connection was closed",
            "connection dropped",
            "broken pipe",
            "epipe",
            "unexpected eof",
            "premature close",
            "stream closed",
            "stream disconnected",
            "stream error",
        ],
    ),
    (
        "name did not resolve",
        Layer::Harness,
        &[
            "enotfound",
            "eai_again",
            "getaddrinfo",
            "could not resolve host",
        ],
    ),
    (
        "connection timed out",
        Layer::Transport,
        &[
            "etimedout",
            "connection timed out",
            "connect timeout",
            "request timed out",
            "request_timeout",
        ],
    ),
    (
        "network unreachable",
        Layer::Harness,
        &[
            "ehostunreach",
            "enetunreach",
            "network is unreachable",
            "network unreachable",
            "no route to host",
        ],
    ),
    (
        PROXY,
        Layer::Harness,
        &[
            "proxy may be blocking",
            "proxyerror",
            "proxy error",
            "proxy connection",
        ],
    ),
    (
        "connection failed",
        Layer::Harness,
        &["connection error", "network error", "fetch failed"],
    ),
];

/// Classify a harness's failure `line`, with the vendor's `code` and HTTP `status` where
/// known, into an [`Outcome`]. Precedence is strongest first: `signed-out` (or a 401),
/// `context-full`, `refused-request`, a 429 `limited` and a 5xx `unavailable`, `limited`,
/// `model-missing`, `unavailable`, and `offline` (at `transport` for a cut connection or
/// stream, `harness` for an unreachable service) where no status says the service answered or
/// a proxy refused. Else `unclassified`.
pub fn classify(line: &str, code: Option<&str>, status: Option<u16>) -> Outcome {
    let status = status.or_else(|| http_status(line));
    let lower = line.to_ascii_lowercase();
    let code_lower = code.map(str::to_ascii_lowercase);
    let has = |words: &[&str]| {
        words.iter().any(|word| {
            lower.contains(word)
                || code_lower
                    .as_deref()
                    .is_some_and(|code| code.contains(word))
        })
    };
    let refusal = code_lower
        .as_deref()
        .is_some_and(|code| REFUSAL_CODES.contains(&code))
        || lower
            .trim_start()
            .strip_prefix("refusal")
            .is_some_and(|rest| {
                !rest
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
        || has(REFUSED_REQUEST);

    let model_missing = has(&["model_not_found"])
        || (lower.contains("model") && (status == Some(404) || has(MODEL_MISSING)));

    let (word, layer, said) = if status == Some(401) || has(SIGNED_OUT) {
        (Word::SignedOut, Word::SignedOut.layer(), line)
    } else if has(CONTEXT_FULL) {
        (Word::ContextFull, Word::ContextFull.layer(), line)
    } else if refusal {
        (Word::RefusedRequest, Word::RefusedRequest.layer(), line)
    } else if status == Some(429) {
        (Word::Limited, Word::Limited.layer(), line)
    } else if matches!(status, Some(500..=599)) {
        (Word::Unavailable, Word::Unavailable.layer(), line)
    } else if has(LIMITED) {
        (Word::Limited, Word::Limited.layer(), line)
    } else if model_missing {
        (Word::ModelMissing, Word::ModelMissing.layer(), line)
    } else if has(UNAVAILABLE)
        || (lower.contains("unknown provider") && lower.contains("model"))
    {
        (Word::Unavailable, Word::Unavailable.layer(), line)
    } else if let Some(cut) = unreachable_lower(&lower)
        .or_else(|| code_lower.as_deref().and_then(unreachable_lower))
        .filter(|cut| status.is_none() || cut.cause == PROXY)
    {
        (Word::Offline, cut.layer, cut.cause)
    } else if status == Some(408) {
        (Word::Offline, Layer::Transport, "connection timed out")
    } else {
        (Word::Unclassified, Word::Unclassified.layer(), line)
    };

    let context = (word == Word::ContextFull)
        .then(|| context_sizes(line))
        .flatten();
    let mut evidence = Evidence::new(said);
    evidence.status = status;
    evidence.vendor_code = code.filter(|code| !code.is_empty()).map(str::to_owned);
    evidence.context = context;
    Outcome {
        handed: word.handed(),
        word,
        layer,
        evidence,
    }
}

/// Classify a driver's pre-send `receipt/mark` refusal word into [`GONE`] when a store lookup
/// reports a missing session (`not-found`) or an inconsistent paginated history lineage
/// (`invalid paginated history lineage [for <id>][: <cause>]`).
///
/// Call only on a pre-send `receipt/mark` lookup before any words go in. Never infer [`GONE`]
/// from a failed `receipt/find` after a possible handoff.
pub fn receipt_mark_word<'a>(word: &'a str, line: &str) -> &'a str {
    match word {
        "not-found" => GONE,
        UNCLASSIFIED | "refused" if has_invalid_history_lineage(line) => GONE,
        _ => word,
    }
}

/// Whether a store diagnostic line contains a `: `-delimited segment whose reason is
/// `invalid paginated history lineage` (optionally followed by ` for <id>`).
fn has_invalid_history_lineage(line: &str) -> bool {
    line.split(": ").any(|segment| {
        let segment = segment.trim();
        let reason = segment
            .split_once(" for ")
            .map_or(segment, |(reason, _)| reason)
            .trim();
        reason.eq_ignore_ascii_case("invalid paginated history lineage")
    })
}

/// Why the harness of `line` could not reach its model service, and whether the failure is a
/// short-lived cut (`transport`) or an unreachable service (`harness`).
pub fn unreachable(line: &str) -> Option<Unreachable> {
    unreachable_lower(&line.to_ascii_lowercase())
}

fn unreachable_lower(lower: &str) -> Option<Unreachable> {
    UNREACHABLE
        .iter()
        .find(|(_, _, words)| words.iter().any(|word| lower.contains(word)))
        .map(|&(cause, layer, _)| Unreachable { cause, layer })
}

/// The 4xx or 5xx HTTP status that `line` names: leading (`429 …`, `RESOURCE_EXHAUSTED 429
/// …`) or after `http`, `status`, `error` or `code` (`HTTP 429`, `HTTP/1.1 503`,
/// `status=429`, `status_code: 401`, `error (503)`).
pub fn http_status(line: &str) -> Option<u16> {
    let trimmed = line.trim_start();
    if let Some(status) = three_digits(trimmed) {
        return Some(status);
    }
    let mut words = trimmed.split_whitespace();
    if let (Some(first), Some(second)) = (words.next(), words.next()) {
        let first = first.trim_end_matches(':');
        if first
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && first.bytes().any(|b| b.is_ascii_uppercase())
            && let Some(status) = three_digits(second)
        {
            return Some(status);
        }
    }
    let lower = line.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let separators = |extra: &'static [char]| {
        move |c: char| matches!(c, ' ' | '\t' | ':' | '=') || extra.contains(&c)
    };
    (0..lower.len())
        .filter(|&at| lower.is_char_boundary(at))
        .filter(|&at| at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_'))
        .find_map(|at| {
            let rest = &lower[at..];
            let after = if let Some(after) = rest.strip_prefix("http") {
                let after = after.strip_prefix('/').map_or(after, |version| {
                    version.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
                });
                after
                    .strip_prefix(separators(&['-']))
                    .map(|after| after.trim_start_matches(separators(&[])))
            } else if let Some(after) = rest.strip_prefix("status") {
                let after = ["_code", "-code", " code"]
                    .iter()
                    .find_map(|code| after.strip_prefix(code))
                    .unwrap_or(after);
                after
                    .strip_prefix(separators(&[]))
                    .map(|after| after.trim_start_matches(separators(&[])))
            } else {
                rest.strip_prefix("error")
                    .or_else(|| rest.strip_prefix("code"))
                    .and_then(|after| after.strip_prefix(separators(&['('])))
                    .map(|after| after.trim_start_matches(separators(&['('])))
            };
            after.and_then(three_digits)
        })
}

/// The status that `token` starts with: three digits from 400 to 599 that no letter, digit
/// or `_` follows.
fn three_digits(token: &str) -> Option<u16> {
    let bytes = token.as_bytes();
    if bytes.len() < 3
        || !matches!(bytes[0], b'4' | b'5')
        || !bytes[1].is_ascii_digit()
        || !bytes[2].is_ascii_digit()
        || bytes
            .get(3)
            .is_some_and(|next| next.is_ascii_alphanumeric() || *next == b'_')
    {
        return None;
    }
    token[..3].parse().ok()
}

/// How long, in milliseconds, `line` says to wait before the service takes requests again:
/// `retry-after-ms=<ms>`, `Provider requested <duration>`, `Resets in <duration>`, `Reset in
/// <duration>`, `retry in`, `try again in`, `retry after`, `available in`, or
/// `retry-after:`/`retry-after=` with seconds or a duration. A wait over a year is none.
pub fn retry_after(line: &str) -> Option<u64> {
    let lower = line.to_ascii_lowercase();
    if let Some((_, rest)) = lower.rsplit_once("retry-after-ms=") {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(ms) = digits.parse::<u64>()
            && (1..=YEAR).contains(&ms)
        {
            return Some(ms);
        }
    }
    if let Some((_, rest)) = lower.rsplit_once("provider requested ")
        && let Some(ms) = span(rest, false)
    {
        return Some(ms);
    }
    [
        ("resets in ", false),
        ("reset in ", false),
        ("retry in ", false),
        ("try again in ", false),
        ("retry after ", false),
        ("available in ", false),
        ("retry-after:", true),
        ("retry-after=", true),
    ]
    .iter()
    .find_map(|(marker, bare)| {
        let at = lower.rfind(marker)?;
        span(&lower[at + marker.len()..], *bare)
    })
}

/// A year, in milliseconds.
const YEAR: u64 = 365 * 86_400_000;

/// The duration that `text`, lower case, starts with, in milliseconds: numbers each with a
/// unit (`97h29m`, `1 hour, 5 minutes`, `1.5s`, `250ms`); where `bare`, one number with no
/// unit is seconds.
fn span(text: &str, bare: bool) -> Option<u64> {
    let mut rest = text.trim_start();
    let mut total: u64 = 0;
    let mut read = false;
    loop {
        let whole_len = rest.bytes().take_while(u8::is_ascii_digit).count();
        if whole_len == 0 {
            break;
        }
        let whole: u64 = rest[..whole_len].parse().ok()?;
        let mut at = whole_len;
        let mut fraction = "";
        if rest[at..].starts_with('.') {
            let len = rest[at + 1..]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
            if len > 0 {
                fraction = &rest[at + 1..at + 1 + len];
                at += 1 + len;
            }
        }
        let after = rest[at..].trim_start();
        let unit_len = after.bytes().take_while(u8::is_ascii_alphabetic).count();
        let scale: u64 = match &after[..unit_len] {
            "ms" | "msec" | "msecs" | "millisecond" | "milliseconds" => 1,
            "s" | "sec" | "secs" | "second" | "seconds" => 1_000,
            "m" | "min" | "mins" | "minute" | "minutes" => 60_000,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000,
            "d" | "day" | "days" => 86_400_000,
            "" if bare && !read => 1_000,
            _ => break,
        };
        let mut part = whole.checked_mul(scale)?;
        if !fraction.is_empty() {
            let digits = fraction.len().min(6) as u32;
            let fraction: u64 = fraction[..digits as usize].parse().ok()?;
            part = part.checked_add(fraction.checked_mul(scale)? / 10u64.pow(digits))?;
        }
        total = total.checked_add(part)?;
        read = true;
        rest = after[unit_len..].trim_start();
        rest = rest.strip_prefix(',').map_or(rest, str::trim_start);
        rest = rest.strip_prefix("and ").map_or(rest, str::trim_start);
        if unit_len == 0 {
            break;
        }
    }
    (read && (1..=YEAR).contains(&total)).then_some(total)
}

/// The prompt token count and the model token limit named by a `context-full` line, where
/// the line names both. Reads integers with `.` or `,` thousands separators (`24.796` is
/// `24796`).
pub fn context_sizes(line: &str) -> Option<ContextSizes> {
    let lower = line.to_ascii_lowercase();
    let nums = token_numbers(&lower);
    if nums.len() < 2 {
        return None;
    }

    // Explicit `<prompt> [tokens] > <limit>` comparison (e.g. Anthropic's `210000 tokens > 200000 maximum`).
    for pair in nums.windows(2) {
        let between = &lower[pair[0].end..pair[1].start];
        if is_greater_between(between) {
            return Some(ContextSizes {
                prompt: pair[0].value,
                limit: pair[1].value,
            });
        }
    }

    let mut prompt = None;
    let mut limit = None;
    for num in &nums {
        let before = lower[..num.start].trim_end_matches([' ', '\t', '(', ':', '=']);
        let after = lower[num.end..].trim_start_matches([' ', '\t', ')']);
        if limit.is_none()
            && (ends_with_cue(before, LIMIT_BEFORE) || starts_with_limit_after(after))
        {
            limit = Some(num.value);
        } else if prompt.is_none()
            && (ends_with_cue(before, PROMPT_BEFORE) || starts_with_prompt_after(after))
        {
            prompt = Some(num.value);
        }
    }

    match (prompt, limit) {
        (Some(prompt), Some(limit)) => Some(ContextSizes { prompt, limit }),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy)]
struct NumberSpan {
    start: usize,
    end: usize,
    value: u64,
}

/// Cues immediately preceding the model's token limit.
const LIMIT_BEFORE: &[&str] = &[
    "maximum allowed is",
    "maximum allowed",
    "max allowed is",
    "max allowed",
    "maximum context length is",
    "maximum context length",
    "max context length is",
    "max context length",
    "maximum context window is",
    "maximum context window",
    "max context window is",
    "max context window",
    "maximum context size is",
    "maximum context size",
    "max context size is",
    "max context size",
    "maximum number of tokens allowed",
    "maximum number of tokens is",
    "maximum number of tokens",
    "maximum tokens allowed is",
    "maximum tokens allowed",
    "maximum tokens is",
    "maximum tokens",
    "max tokens is",
    "max tokens",
    "maximum is",
    "max is",
    "maximum",
    "max",
    "context length is",
    "context length",
    "context window is",
    "context window",
    "context size is",
    "context size",
    "token limit is",
    "token limit of",
    "token limit",
    "limit is",
    "limit of",
    "limit",
    "allowed is",
    "allowed",
];

/// Cues immediately preceding the prompt's token count.
const PROMPT_BEFORE: &[&str] = &[
    "provided",
    "resulted in",
    "requested",
    "received",
    "sent",
    "got",
    "used",
    "input token count",
    "prompt token count",
    "token count is",
    "token count",
    "input tokens",
    "prompt tokens",
    "prompt is",
    "prompt has",
    "prompt of",
    "prompt",
    "input is",
    "input has",
    "input of",
    "messages have",
    "total tokens",
];

fn ends_with_cue(before: &str, cues: &[&str]) -> bool {
    let bytes = before.as_bytes();
    cues.iter().any(|cue| {
        if !before.ends_with(cue) {
            return false;
        }
        let start = before.len() - cue.len();
        start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_')
    })
}

fn strip_tokens_word(text: &str) -> &str {
    let rest = text
        .strip_prefix("tokens")
        .or_else(|| text.strip_prefix("token"))
        .filter(|rest| {
            !rest
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .unwrap_or(text);
    rest.trim_start_matches([' ', '\t', ')'])
}

fn starts_with_word(text: &str, word: &str) -> bool {
    text.strip_prefix(word).is_some_and(|rest| {
        !rest
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

fn starts_with_limit_after(after: &str) -> bool {
    let rest = strip_tokens_word(after);
    ["maximum", "max", "limit", "allowed"]
        .iter()
        .any(|cue| starts_with_word(rest, cue))
}

fn starts_with_prompt_after(after: &str) -> bool {
    let rest = strip_tokens_word(after);
    ["exceeds", "exceeded"]
        .iter()
        .any(|cue| starts_with_word(rest, cue))
}

fn is_greater_between(between: &str) -> bool {
    let trimmed = between.trim_start_matches([' ', '\t', ')']);
    let after_tokens = strip_tokens_word(trimmed);
    let Some(after_gt) = after_tokens.strip_prefix('>') else {
        return false;
    };
    after_gt.bytes().all(|b| matches!(b, b' ' | b'\t' | b'('))
}

/// Every standalone positive integer in `text`, allowing consistent `.` or `,` thousands
/// grouping (`24.796` -> `24796`, `1,048,576` -> `1048576`) while rejecting decimals,
/// version strings, and numbers attached to identifiers.
fn token_numbers(text: &str) -> Vec<NumberSpan> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // Reject numbers attached to a preceding identifier, digit, or decimal/version dot.
        if i > 0
            && (bytes[i - 1].is_ascii_alphanumeric()
                || matches!(bytes[i - 1], b'_' | b'.' | b',' | b'-'))
        {
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            continue;
        }

        let start = i;
        let first_end = start
            + bytes[start..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
        let first_len = first_end - start;
        let mut end = first_end;
        let mut digits = String::with_capacity(16);
        digits.push_str(&text[start..first_end]);

        // Optional consistent thousands grouping (`.` or `,` followed by exact 3-digit groups).
        let mut sep: Option<u8> = None;
        let mut bad = false;
        if first_len <= 3
            && end + 3 < bytes.len()
            && matches!(bytes[end], b'.' | b',')
            && bytes[end + 1].is_ascii_digit()
            && bytes[end + 2].is_ascii_digit()
            && bytes[end + 3].is_ascii_digit()
            && !bytes.get(end + 4).is_some_and(u8::is_ascii_digit)
        {
            let chosen = bytes[end];
            sep = Some(chosen);
            while end + 3 < bytes.len()
                && bytes[end] == chosen
                && bytes[end + 1].is_ascii_digit()
                && bytes[end + 2].is_ascii_digit()
                && bytes[end + 3].is_ascii_digit()
                && !bytes.get(end + 4).is_some_and(u8::is_ascii_digit)
            {
                digits.push_str(&text[end + 1..end + 4]);
                end += 4;
            }
        }

        // Reject mixed separators or fractional/version tails (e.g. `1.5`, `24.7961`, `1,234.567`).
        if bytes.get(end).is_some_and(|b| matches!(b, b'.' | b','))
            && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)
        {
            bad = true;
            end += 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_digit() || matches!(bytes[end], b'.' | b','))
            {
                end += 1;
            }
        }
        // Reject numbers attached to a trailing identifier (`128k`, `4o`, `1month`).
        if !bad
            && bytes
                .get(end)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            bad = true;
        }
        let _ = sep;
        if !bad
            && let Ok(value) = digits.parse::<u64>()
            && value > 0
        {
            out.push(NumberSpan { start, end, value });
        }
        i = end.max(start + 1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refusal::Handed;
    use crate::wire::Kind;

    #[test]
    fn apple_on_device_context_full_with_dot_thousands_separators() {
        let line = "Prompt is too long: Provided 24.796 tokens, but the maximum allowed is 8.192. (context_size_exceeded)";
        let outcome = classify(line, None, None);
        assert_eq!(outcome.word, Word::ContextFull);
        assert_eq!(outcome.layer, Layer::Session);
        assert_eq!(outcome.handed, Handed::No);
        assert_eq!(
            outcome.evidence.context,
            Some(ContextSizes {
                prompt: 24_796,
                limit: 8_192,
            })
        );
        assert_eq!(outcome.evidence.line, line);
    }

    #[test]
    fn econnreset_fetch_is_offline_at_transport() {
        let line = "ECONNRESET: The socket connection was closed unexpectedly. For more information, pass `verbose: true` in the second argument to fetch().";
        let outcome = classify(line, None, None);
        assert_eq!(outcome.word, Word::Offline);
        assert_eq!(outcome.layer, Layer::Transport);
        assert_eq!(outcome.handed, Handed::Maybe);
        assert_eq!(outcome.evidence.line, "connection reset");
        assert_eq!(outcome.evidence.context, None);
        // Drivers may emit Layer::Transport over the wire without being downgraded to Unknown.
        assert_eq!(
            outcome.clone().from_program(Some(Kind::Harness)).layer,
            Layer::Transport
        );
    }

    #[test]
    fn a_closed_socket_without_a_code_is_a_cut_and_a_missing_model_is_model_missing() {
        let cut = classify(
            "API Error: The socket connection was closed unexpectedly.",
            None,
            None,
        );
        assert_eq!((cut.word, cut.layer), (Word::Offline, Layer::Transport));
        for (line, status) in [
            (
                "404 {\"error\":{\"message\":\"model: claude-opus-9 not found\"}}",
                None,
            ),
            (
                "The model `gpt-9` does not exist or you do not have access to it.",
                None,
            ),
            ("error: model_not_found", None),
            ("No such model here", Some(404)),
        ] {
            let outcome = classify(line, None, status);
            assert_eq!(outcome.word, Word::ModelMissing, "{line}");
            assert_eq!(outcome.layer, Layer::Harness, "{line}");
        }
        let gone = classify("Conversation not found", None, Some(404));
        assert_eq!(gone.word, Word::Unclassified);
    }

    #[test]
    fn context_full_sizes_across_vendors() {
        let cases = [
            (
                "Prompt is too long: Provided 24.796 tokens, but the maximum allowed is 8.192.",
                Some(ContextSizes {
                    prompt: 24_796,
                    limit: 8_192,
                }),
            ),
            (
                "prompt is too long: 210000 tokens > 200000 maximum",
                Some(ContextSizes {
                    prompt: 210_000,
                    limit: 200_000,
                }),
            ),
            (
                "HTTP 400: prompt is too long: 210,000 tokens > 200,000 maximum",
                Some(ContextSizes {
                    prompt: 210_000,
                    limit: 200_000,
                }),
            ),
            (
                "maximum context length is 128000 tokens. However, your messages resulted in 130000 tokens",
                Some(ContextSizes {
                    prompt: 130_000,
                    limit: 128_000,
                }),
            ),
            (
                "This model's maximum context length is 8192 tokens, however you requested 9000 tokens (8000 in your prompt; 1000 for the completion).",
                Some(ContextSizes {
                    prompt: 9_000,
                    limit: 8_192,
                }),
            ),
            (
                "The input token count (1,050,000) exceeds the maximum number of tokens allowed (1,048,576).",
                Some(ContextSizes {
                    prompt: 1_050_000,
                    limit: 1_048_576,
                }),
            ),
            ("maximum context length is 128000 tokens", None),
            ("context_length_exceeded", None),
        ];
        for (line, expected) in cases {
            let outcome = classify(line, None, None);
            assert_eq!(outcome.word, Word::ContextFull, "{line}");
            assert_eq!(outcome.layer, Layer::Session, "{line}");
            assert_eq!(outcome.evidence.context, expected, "{line}");
        }
    }

    #[test]
    fn transport_cuts_vs_unreachable_hosts() {
        for line in [
            "ECONNRESET",
            "socket hang up",
            "socket closed",
            "connection closed by peer",
            "connection dropped",
            "broken pipe",
            "EPIPE writing request",
            "unexpected eof while reading body",
            "premature close",
            "stream closed before response",
            "HTTP/2 stream error",
            "ETIMEDOUT",
            "request timed out",
            "connection timed out",
        ] {
            let outcome = classify(line, None, None);
            assert_eq!(outcome.word, Word::Offline, "{line}");
            assert_eq!(outcome.layer, Layer::Transport, "{line}");
            assert_eq!(outcome.handed, Handed::Maybe, "{line}");
        }

        for line in [
            "ECONNREFUSED 127.0.0.1:443",
            "ENOTFOUND api.example.com",
            "getaddrinfo EAI_AGAIN api.example.com",
            "Could not resolve host: api.example.com",
            "EHOSTUNREACH",
            "ENETUNREACH",
            "network is unreachable",
            "network unreachable",
            "no route to host",
            "ProxyError: tunneling socket could not be established, status=407",
            "HTTP 403 a firewall or proxy may be blocking it",
        ] {
            let outcome = classify(line, None, None);
            assert_eq!(outcome.word, Word::Offline, "{line}");
            assert_eq!(outcome.layer, Layer::Harness, "{line}");
            assert_eq!(outcome.handed, Handed::Maybe, "{line}");
        }
    }

    #[test]
    fn classification_precedence_and_helpers() {
        let auth = classify("HTTP 401 unauthorized", None, None);
        assert_eq!(auth.word, Word::SignedOut);
        assert_eq!(auth.layer, Layer::Harness);
        assert_eq!(auth.evidence.status, Some(401));

        let refusal = classify("blocked", Some("content_filter"), Some(400));
        assert_eq!(refusal.word, Word::RefusedRequest);
        assert_eq!(refusal.layer, Layer::Session);
        assert_eq!(
            refusal.evidence.vendor_code.as_deref(),
            Some("content_filter")
        );

        let limited = classify("Third-party quota reached. Resets in 76h7m4s.", None, None);
        assert_eq!(limited.word, Word::Limited);
        assert_eq!(limited.layer, Layer::Account);
        assert_eq!(
            retry_after("Third-party quota reached. Resets in 76h7m4s."),
            Some((76 * 3_600 + 7 * 60 + 4) * 1_000)
        );
        assert_eq!(
            retry_after("Quota exhausted. Resets in 2 days, 4 hours and 10 minutes."),
            Some((2 * 86_400 + 4 * 3_600 + 10 * 60) * 1_000)
        );
        assert_eq!(retry_after("Out of quota. Try again in 500ms"), Some(500));
        assert_eq!(
            retry_after("You've hit your limit. Resets in 1month."),
            None
        );
        assert_eq!(retry_after("429 retry-after-ms=90000"), Some(90_000));
        assert_eq!(retry_after("Provider requested 1.5s"), Some(1_500));
        assert_eq!(retry_after("retry-after: 30"), Some(30_000));

        let overloaded = classify("HTTP/1.1 529 overloaded", None, None);
        assert_eq!(overloaded.word, Word::Unavailable);
        assert_eq!(overloaded.layer, Layer::Provider);
        assert_eq!(overloaded.evidence.status, Some(529));

        let plain = classify("error: failed to read /tmp/foo", None, None);
        assert_eq!(plain.word, Word::Unclassified);
        assert_eq!(plain.layer, Layer::Unknown);
        assert_eq!(plain.evidence.context, None);

        // HTTP status on non-proxy unreachable line prevents Offline classification.
        let with_status = classify("HTTP 400 connection closed in payload", None, None);
        assert_eq!(with_status.word, Word::Unclassified);
        assert_eq!(with_status.evidence.status, Some(400));

        // Restarting model gateway unknown-provider response is provider Unavailable.
        let unknown_provider = classify(
            "400 unknown provider for model anthropic/claude-sonnet-4",
            None,
            None,
        );
        assert_eq!(unknown_provider.word, Word::Unavailable);
        assert_eq!(unknown_provider.layer, Layer::Provider);
        assert_eq!(unknown_provider.handed, Handed::No);
        assert_eq!(unknown_provider.evidence.status, Some(400));

        // HTTP 408, request_timeout vendor code, and stream disconnected are Transport Offline cuts.
        let timeout_408 = classify("HTTP 408 Request Timeout", None, None);
        assert_eq!(timeout_408.word, Word::Offline);
        assert_eq!(timeout_408.layer, Layer::Transport);
        assert_eq!(timeout_408.handed, Handed::Maybe);
        assert_eq!(timeout_408.evidence.line, "connection timed out");
        assert_eq!(timeout_408.evidence.status, Some(408));

        let req_timeout_code = classify("request failed", Some("request_timeout"), None);
        assert_eq!(req_timeout_code.word, Word::Offline);
        assert_eq!(req_timeout_code.layer, Layer::Transport);
        assert_eq!(req_timeout_code.evidence.line, "connection timed out");

        let stream_disc = classify("stream disconnected before completion", None, None);
        assert_eq!(stream_disc.word, Word::Offline);
        assert_eq!(stream_disc.layer, Layer::Transport);
        assert_eq!(stream_disc.evidence.line, "connection reset");

        assert_eq!(
            http_status("RESOURCE_EXHAUSTED: 429 too many requests"),
            Some(429)
        );
        assert_eq!(http_status("status_code: 503"), Some(503));
        assert_eq!(http_status("error (502)"), Some(502));
    }

    #[test]
    fn evidence_context_serializes_only_when_present() {
        let plain = Evidence::new("boom");
        let json = serde_json::to_value(&plain).unwrap();
        assert!(json.get("context").is_none());

        let mut full = Evidence::new("prompt is too long");
        full.context = Some(ContextSizes {
            prompt: 24_796,
            limit: 8_192,
        });
        let json = serde_json::to_value(&full).unwrap();
        assert_eq!(
            json.get("context"),
            Some(&serde_json::json!({"prompt": 24796, "limit": 8192}))
        );
        let back: Evidence = serde_json::from_value(json).unwrap();
        assert_eq!(back, full);
    }

    #[test]
    fn receipt_mark_word_classifies_missing_and_invalid_lineage_as_gone() {
        let plain = "thread/turns/list: invalid paginated history lineage for thread-1";
        let with_cause = "thread/turns/list: invalid paginated history lineage for thread-1: paginated rollout path does not have a canonical rollout filename";
        let chained = "thread/turns/list: invalid paginated history lineage for thread-1: store read: missing parent";

        assert_eq!(receipt_mark_word(UNCLASSIFIED, plain), GONE);
        assert_eq!(receipt_mark_word("refused", with_cause), GONE);
        assert_eq!(receipt_mark_word(UNCLASSIFIED, chained), GONE);
        assert_eq!(receipt_mark_word("not-found", "missing"), GONE);

        // Non-store refusals and unrelated diagnostics stay untouched.
        assert_eq!(receipt_mark_word("no-answer", plain), "no-answer");
        assert_eq!(receipt_mark_word("no-answer", with_cause), "no-answer");
        assert_eq!(
            receipt_mark_word(UNCLASSIFIED, "thread/turns/list: timeout"),
            UNCLASSIFIED
        );
        assert_eq!(
            receipt_mark_word(
                UNCLASSIFIED,
                "thread/turns/list: note about invalid paginated history lineage"
            ),
            UNCLASSIFIED
        );
    }
}
