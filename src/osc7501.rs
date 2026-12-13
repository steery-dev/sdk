//! OSC 7501 — the Program Status Protocol (rev 0.4).
//!
//! A terminal escape sequence (`ESC ] 7501 ; key=value:… ST`) that lets any program or
//! coding agent report its own operational state (`idle`, `working`, `done`, `blocked`,
//! `error`, or `clear`) and the state of its concurrent sub-tasks or sub-agents (`id=a/b`).
//!
//! This module implements the full rev 0.4 specification with zero external dependencies:
//!
//! - [`parse_body`] parses and validates one OSC 7501 body under every spec grammar and size
//!   limit.
//! - [`Scanner`] streams arbitrary byte chunks (PTY output, stdout, pipes) and yields parsed
//!   [`ScanEvent`]s (`Report`, `Query`, `PromptStart` on OSC 133 A, `FullReset` on RIS).
//! - [`Store`] maintains the bounded per-terminal record table (256 LRU records, hierarchical
//!   `/` clearing, nearest-ancestor `app` inheritance, prompt/exit lifecycle).
//! - [`Report::encode`] encodes a valid report back to an ST-terminated OSC 7501 sequence.
//!
//! Reference: <https://www.superlogical.com/rex/docs/build/program-status>

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Maximum length of a whole OSC 7501 sequence from `ESC ]` through `ST` or `BEL`.
pub const MAX_SEQUENCE_BYTES: usize = 4096;
/// Maximum length of the body between `7501;` and the terminator (ST is 2 bytes, prefix 7).
pub const MAX_BODY_BYTES: usize = MAX_SEQUENCE_BYTES - 9;
/// Maximum byte length of a key.
pub const MAX_KEY_BYTES: usize = 16;
/// Maximum byte length of `app`.
pub const MAX_APP_BYTES: usize = 32;
/// Maximum total byte length of `id`.
pub const MAX_ID_BYTES: usize = 128;
/// Maximum byte length of one `/`-separated `id` segment.
pub const MAX_ID_SEGMENT_BYTES: usize = 32;
/// Maximum number of `/`-separated levels in `id`.
pub const MAX_ID_LEVELS: usize = 8;
/// Maximum encoded base64 byte length of `title`.
pub const MAX_TITLE_ENCODED_BYTES: usize = 256;
/// Maximum decoded UTF-8 byte length of `title`.
pub const MAX_TITLE_DECODED_BYTES: usize = 192;
/// Maximum encoded base64 byte length of `msg`.
pub const MAX_MSG_ENCODED_BYTES: usize = 2732;
/// Maximum decoded UTF-8 byte length of `msg`.
pub const MAX_MSG_DECODED_BYTES: usize = 2048;
/// Maximum number of stored records per terminal/session (LRU evicted past this cap).
pub const MAX_RECORDS: usize = 256;

/// Feature-detection query (ST-terminated).
pub const QUERY: &str = "\x1b]7501;?\x1b\\";
/// Feature-detection reply (ST-terminated), advertising all rev 0.4 states and kinds.
pub const QUERY_REPLY_ST: &str =
    "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";
/// Feature-detection reply (BEL-terminated), mirroring a BEL-terminated query.
pub const QUERY_REPLY_BEL: &str =
    "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x07";

/// Feature-detection reply matching the terminator style of the incoming query.
pub fn query_reply(bel: bool) -> &'static str {
    if bel { QUERY_REPLY_BEL } else { QUERY_REPLY_ST }
}

/// The state of a stored OSC 7501 record (every protocol state except `clear`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum StatusState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

impl StatusState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Error => "error",
        }
    }

    /// True while work is actively running or blocked waiting on the user.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Working | Self::Blocked)
    }
}

/// The `state` value parsed from one OSC 7501 report, including `clear`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReportState {
    State(StatusState),
    Clear,
}

impl ReportState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::State(state) => state.as_str(),
            Self::Clear => "clear",
        }
    }
}

/// What a `blocked` record waits on (`kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BlockedKind {
    Permission,
    Question,
    Auth,
}

impl BlockedKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

/// One parsed OSC 7501 report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub state: ReportState,
    pub id: Option<String>,
    pub kind: Option<BlockedKind>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

impl Report {
    /// Construct a `clear` report for `id` (or all records when `id` is `None`).
    pub fn clear(id: Option<String>) -> Self {
        Self {
            state: ReportState::Clear,
            id,
            kind: None,
            progress: None,
            app: None,
            title: None,
            msg: None,
        }
    }

    /// Encode this report as a spec-compliant ST-terminated OSC 7501 sequence.
    /// Returns `None` if any field violates the protocol grammar or sequence size cap.
    pub fn encode(&self) -> Option<String> {
        let mut pairs = Vec::with_capacity(7);
        pairs.push(format!("state={}", self.state.as_str()));
        if let Some(id) = &self.id {
            if !is_valid_id(id) {
                return None;
            }
            pairs.push(format!("id={id}"));
        }
        if let ReportState::State(state) = self.state {
            if let Some(kind) = self.kind
                && state == StatusState::Blocked
            {
                pairs.push(format!("kind={}", kind.as_str()));
            }
            if let Some(progress) = self.progress
                && state.is_active()
            {
                if progress > 100 {
                    return None;
                }
                pairs.push(format!("progress={progress}"));
            }
            if let Some(app) = &self.app {
                if !is_valid_app(app) {
                    return None;
                }
                pairs.push(format!("app={app}"));
            }
            if let Some(title) = &self.title {
                let encoded = encode_text(title, MAX_TITLE_DECODED_BYTES, MAX_TITLE_ENCODED_BYTES)?;
                pairs.push(format!("title={encoded}"));
            }
            if let Some(msg) = &self.msg {
                let encoded = encode_text(msg, MAX_MSG_DECODED_BYTES, MAX_MSG_ENCODED_BYTES)?;
                pairs.push(format!("msg={encoded}"));
            }
        }
        let seq = format!("\x1b]7501;{}\x1b\\", pairs.join(":"));
        (seq.len() <= MAX_SEQUENCE_BYTES).then_some(seq)
    }
}

/// One stored OSC 7501 record carried over `LiveState.statuses` and Steery's loopback ingress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ProgramStatus {
    /// Hierarchical record path (`segment ("/" segment)*`). Absent means the root record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Current state of this record.
    pub state: StatusState,
    /// What a `blocked` record waits on. Absent for other states.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<BlockedKind>,
    /// Percentage 0..=100 while `working` or `blocked`. Absent means indeterminate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    /// Stable program identifier (`[A-Za-z0-9_.+-]{1,32}`), inherited from nearest ancestor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Short human-readable label (at most 192 UTF-8 bytes, no control characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// One human-readable status line (at most 2048 UTF-8 bytes, no control characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
    /// When this record started its current run, in milliseconds since 1970.
    pub since: u64,
    /// When this record was last updated, in milliseconds since 1970.
    pub updated_at: u64,
}

impl ProgramStatus {
    /// True when this record is actively `working` or `blocked`.
    pub fn is_active(&self) -> bool {
        self.state.is_active()
    }

    /// True when this record is a child record (carries an `id`), not the root record.
    pub fn is_child(&self) -> bool {
        self.id.is_some()
    }

    /// The immediate parent id of a nested record (`a/b/c` -> `Some("a/b")`, `a` -> `None`).
    pub fn parent_id(&self) -> Option<&str> {
        self.id
            .as_deref()
            .and_then(|id| id.rsplit_once('/').map(|(parent, _)| parent))
    }
}

/// Why an OSC 7501 body was discarded whole.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("osc7501: missing required state")]
    MissingState,
    #[error("osc7501: unknown state")]
    UnknownState,
    #[error("osc7501: invalid id")]
    InvalidId,
    #[error("osc7501: invalid base64 or text in {0}")]
    InvalidText(&'static str),
    #[error("osc7501: limit exceeded on {0}")]
    Limit(&'static str),
}

/// Validate a record `id`: `segment ("/" segment)*`, <= 128 bytes, <= 8 levels,
/// each segment `[A-Za-z0-9_.+-]{1,32}`.
pub fn is_valid_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_ID_BYTES {
        return false;
    }
    let mut levels = 0usize;
    for segment in id.split('/') {
        levels += 1;
        if levels > MAX_ID_LEVELS
            || segment.is_empty()
            || segment.len() > MAX_ID_SEGMENT_BYTES
            || !segment.bytes().all(is_ident_byte)
        {
            return false;
        }
    }
    true
}

/// Validate an `app` identifier: `[A-Za-z0-9_.+-]{1,32}`.
pub fn is_valid_app(app: &str) -> bool {
    !app.is_empty() && app.len() <= MAX_APP_BYTES && app.bytes().all(is_ident_byte)
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-')
}

fn is_value_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
}

fn has_control_char(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '\u{0000}'..='\u{001F}' | '\u{007F}' | '\u{0080}'..='\u{009F}'))
}

/// Parse one OSC 7501 body (the bytes between `7501;` and `ST`/`BEL`) per rev 0.4.
///
/// Any limit violation, malformed `id`, missing/unknown `state`, invalid base64, or
/// control character in decoded text discards the entire report.
pub fn parse_body(body: &[u8]) -> Result<Report, ParseError> {
    if body.len() > MAX_BODY_BYTES {
        return Err(ParseError::Limit("sequence"));
    }

    let mut state: Option<ReportState> = None;
    let mut id: Option<String> = None;
    let mut kind: Option<BlockedKind> = None;
    let mut progress: Option<u8> = None;
    let mut app: Option<String> = None;
    let mut title: Option<String> = None;
    let mut msg: Option<String> = None;

    for raw_pair in body.split(|&b| b == b':') {
        let Some(eq) = raw_pair.iter().position(|&b| b == b'=') else {
            continue;
        };
        let key = raw_pair[..eq].trim_ascii();
        let value = raw_pair[eq + 1..].trim_ascii();
        if key.is_empty() || !key.iter().all(u8::is_ascii_lowercase) {
            continue;
        }
        if key.len() > MAX_KEY_BYTES {
            return Err(ParseError::Limit("key"));
        }
        if !value.iter().all(|&b| is_value_byte(b)) {
            continue;
        }
        let Ok(value_str) = std::str::from_utf8(value) else {
            continue;
        };

        match key {
            b"state" => {
                state = Some(match value_str {
                    "idle" => ReportState::State(StatusState::Idle),
                    "working" => ReportState::State(StatusState::Working),
                    "done" => ReportState::State(StatusState::Done),
                    "blocked" => ReportState::State(StatusState::Blocked),
                    "error" => ReportState::State(StatusState::Error),
                    "clear" => ReportState::Clear,
                    _ => return Err(ParseError::UnknownState),
                });
            }
            b"id" => {
                if value_str.len() > MAX_ID_BYTES {
                    return Err(ParseError::Limit("id"));
                }
                if !is_valid_id(value_str) {
                    return Err(ParseError::InvalidId);
                }
                id = Some(value_str.to_owned());
            }
            b"kind" => {
                kind = match value_str {
                    "permission" => Some(BlockedKind::Permission),
                    "question" => Some(BlockedKind::Question),
                    "auth" => Some(BlockedKind::Auth),
                    _ => None,
                };
            }
            b"progress" => {
                progress = if !value_str.is_empty() && value_str.bytes().all(|b| b.is_ascii_digit())
                {
                    value_str.parse::<u8>().ok().filter(|&n| n <= 100)
                } else {
                    None
                };
            }
            b"app" => {
                if value_str.len() > MAX_APP_BYTES {
                    return Err(ParseError::Limit("app"));
                }
                app = is_valid_app(value_str).then(|| value_str.to_owned());
            }
            b"title" => {
                title = Some(decode_text(
                    "title",
                    value_str,
                    MAX_TITLE_ENCODED_BYTES,
                    MAX_TITLE_DECODED_BYTES,
                )?);
            }
            b"msg" => {
                msg = Some(decode_text(
                    "msg",
                    value_str,
                    MAX_MSG_ENCODED_BYTES,
                    MAX_MSG_DECODED_BYTES,
                )?);
            }
            _ => {
                // Unknown keys MUST be ignored (protocol extension mechanism).
            }
        }
    }

    let state = state.ok_or(ParseError::MissingState)?;
    match state {
        ReportState::Clear => Ok(Report {
            state,
            id,
            kind: None,
            progress: None,
            app: None,
            title: None,
            msg: None,
        }),
        ReportState::State(status) => Ok(Report {
            state,
            id,
            kind: (status == StatusState::Blocked).then_some(kind).flatten(),
            progress: status.is_active().then_some(progress).flatten(),
            app,
            title,
            msg,
        }),
    }
}

/// Events yielded by [`Scanner`] as bytes flow through a terminal stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanEvent {
    /// A valid OSC 7501 report.
    Report(Report),
    /// A feature-detection query (`OSC 7501 ; ? ST/BEL`). `bel` is true when BEL-terminated.
    Query { bel: bool },
    /// Shell integration prompt start (`OSC 133 ; A`), which drops `working`/`blocked` records.
    PromptStart,
    /// Full terminal reset (`ESC c`, RIS), which clears all records.
    FullReset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Normal,
    Esc,
    Osc,
    OscEsc,
}

/// Streaming byte scanner for OSC 7501 reports, queries, OSC 133 A prompts, and RIS resets.
///
/// Sequences may be split across writes at any byte boundary. Bytes are never modified;
/// callers forward the original slice untouched and feed the same slice to [`Scanner::feed`].
#[derive(Debug, Clone)]
pub struct Scanner {
    state: ScanState,
    buf: Vec<u8>,
    seq_len: usize,
    discard: bool,
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new()
    }
}

impl Scanner {
    pub fn new() -> Self {
        Self {
            state: ScanState::Normal,
            buf: Vec::with_capacity(256),
            seq_len: 0,
            discard: false,
        }
    }

    /// Scan `chunk` and invoke `on_event` for each complete event in order.
    pub fn feed(&mut self, chunk: &[u8], mut on_event: impl FnMut(ScanEvent)) {
        for &b in chunk {
            match self.state {
                ScanState::Normal => {
                    if b == 0x1B {
                        self.state = ScanState::Esc;
                    }
                }
                ScanState::Esc => match b {
                    b']' => {
                        self.buf.clear();
                        self.seq_len = 2;
                        self.discard = false;
                        self.state = ScanState::Osc;
                    }
                    b'c' => {
                        self.state = ScanState::Normal;
                        on_event(ScanEvent::FullReset);
                    }
                    0x1B => {}
                    _ => self.state = ScanState::Normal,
                },
                ScanState::Osc => match b {
                    0x07 => {
                        self.seq_len += 1;
                        self.finish_osc(true, &mut on_event);
                        self.state = ScanState::Normal;
                    }
                    0x1B => {
                        self.state = ScanState::OscEsc;
                    }
                    0x18 | 0x1A => {
                        self.buf.clear();
                        self.state = ScanState::Normal;
                    }
                    _ => self.push_osc_byte(b),
                },
                ScanState::OscEsc => match b {
                    b'\\' => {
                        self.seq_len += 2;
                        self.finish_osc(false, &mut on_event);
                        self.state = ScanState::Normal;
                    }
                    b']' => {
                        self.buf.clear();
                        self.seq_len = 2;
                        self.discard = false;
                        self.state = ScanState::Osc;
                    }
                    b'c' => {
                        self.buf.clear();
                        self.state = ScanState::Normal;
                        on_event(ScanEvent::FullReset);
                    }
                    0x1B => {}
                    _ => {
                        self.buf.clear();
                        self.state = ScanState::Normal;
                    }
                },
            }
        }
    }

    fn push_osc_byte(&mut self, b: u8) {
        self.seq_len = self.seq_len.saturating_add(1);
        if self.discard {
            return;
        }
        if self.seq_len > MAX_SEQUENCE_BYTES {
            self.discard = true;
            self.buf.clear();
            return;
        }
        self.buf.push(b);
        // Drop irrelevant OSCs early once their prefix rules out 7501; and 133;.
        if self.buf.len() <= 5 {
            let matches_7501 = b"7501;".starts_with(&self.buf);
            let matches_133 = b"133;".starts_with(&self.buf);
            let complete_133 = self.buf.starts_with(b"133;");
            if !matches_7501 && !matches_133 && !complete_133 {
                self.discard = true;
                self.buf.clear();
            }
        }
    }

    fn finish_osc(&mut self, bel: bool, on_event: &mut impl FnMut(ScanEvent)) {
        if self.discard || self.seq_len > MAX_SEQUENCE_BYTES {
            self.buf.clear();
            return;
        }
        if self.buf == b"7501;?" {
            on_event(ScanEvent::Query { bel });
        } else if let Some(body) = self.buf.strip_prefix(b"7501;") {
            if let Ok(report) = parse_body(body) {
                on_event(ScanEvent::Report(report));
            }
        } else if self.buf == b"133;A" || self.buf.starts_with(b"133;A;") {
            on_event(ScanEvent::PromptStart);
        }
        self.buf.clear();
    }
}

/// Bounded per-terminal/session OSC 7501 record store (rev 0.4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Store {
    records: BTreeMap<Option<String>, ProgramStatus>,
}

impl Store {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Apply a parsed [`Report`] stamped at `now_ms`. Returns true when stored state changed.
    pub fn apply(&mut self, report: Report, now_ms: u64) -> bool {
        match report.state {
            ReportState::Clear => match report.id {
                None => {
                    let changed = !self.records.is_empty();
                    self.records.clear();
                    changed
                }
                Some(prefix) => {
                    let before = self.records.len();
                    self.records.retain(|key, _| match key {
                        None => true,
                        Some(id) => !is_same_or_descendant(id, &prefix),
                    });
                    self.records.len() != before
                }
            },
            ReportState::State(state) => {
                let key = report.id.clone();
                let since = match self.records.get(&key) {
                    Some(prev) => {
                        // Preserve `since` while active, across active->terminal completion,
                        // or across repeated identical state updates. Reset when starting a
                        // fresh active run from a previously resting/terminal record.
                        if state.is_active() && !prev.state.is_active() {
                            now_ms
                        } else {
                            prev.since
                        }
                    }
                    None => now_ms,
                };
                if !self.records.contains_key(&key)
                    && self.records.len() >= MAX_RECORDS
                    && let Some(evict) = self
                        .records
                        .iter()
                        .min_by_key(|(_, rec)| rec.updated_at)
                        .map(|(k, _)| k.clone())
                {
                    self.records.remove(&evict);
                }
                let next = ProgramStatus {
                    id: report.id,
                    state,
                    kind: report.kind,
                    progress: report.progress,
                    app: report.app,
                    title: report.title,
                    msg: report.msg,
                    since,
                    updated_at: now_ms,
                };
                let changed = self
                    .records
                    .get(&key)
                    .is_none_or(|prev| !same_content(prev, &next));
                self.records.insert(key, next);
                changed
            }
        }
    }

    /// Apply an OSC 133 A prompt boundary: drop `working` and `blocked`, keep `done` and `error`.
    pub fn on_prompt(&mut self) -> bool {
        let before = self.records.len();
        self.records.retain(|_, rec| !rec.is_active());
        self.records.len() != before
    }

    /// Apply process exit: drop `working`, `blocked`, and `idle`; keep `done` and `error`.
    pub fn on_exit(&mut self) -> bool {
        let before = self.records.len();
        self.records
            .retain(|_, rec| matches!(rec.state, StatusState::Done | StatusState::Error));
        self.records.len() != before
    }

    /// Apply a full terminal reset (RIS): remove every record.
    pub fn on_reset(&mut self) -> bool {
        let changed = !self.records.is_empty();
        self.records.clear();
        changed
    }

    /// Apply any [`ScanEvent`] directly (ignoring `Query`, which callers answer on stdin).
    pub fn apply_event(&mut self, event: ScanEvent, now_ms: u64) -> bool {
        match event {
            ScanEvent::Report(report) => self.apply(report, now_ms),
            ScanEvent::PromptStart => self.on_prompt(),
            ScanEvent::FullReset => self.on_reset(),
            ScanEvent::Query { .. } => false,
        }
    }

    /// Snapshot every stored record with nearest-ancestor `app` inheritance applied (rev 0.4 §Keys).
    pub fn records(&self) -> Vec<ProgramStatus> {
        self.records
            .values()
            .map(|rec| {
                let mut out = rec.clone();
                if out.app.is_none() {
                    out.app = self.inherited_app(out.id.as_deref());
                }
                out
            })
            .collect()
    }

    /// Count of active child records (`id.is_some()` and `working | blocked`).
    pub fn active_children(&self) -> u32 {
        self.records
            .values()
            .filter(|rec| rec.is_child() && rec.is_active())
            .count() as u32
    }

    fn inherited_app(&self, id: Option<&str>) -> Option<String> {
        let mut cur = id?;
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if let Some(app) = self
                .records
                .get(&Some(parent.to_owned()))
                .and_then(|rec| rec.app.as_ref())
            {
                return Some(app.clone());
            }
            cur = parent;
        }
        self.records.get(&None).and_then(|rec| rec.app.clone())
    }
}

fn same_content(a: &ProgramStatus, b: &ProgramStatus) -> bool {
    a.id == b.id
        && a.state == b.state
        && a.kind == b.kind
        && a.progress == b.progress
        && a.app == b.app
        && a.title == b.title
        && a.msg == b.msg
}

fn is_same_or_descendant(id: &str, prefix: &str) -> bool {
    id == prefix
        || (id.len() > prefix.len()
            && id.starts_with(prefix)
            && id.as_bytes()[prefix.len()] == b'/')
}

fn decode_text(
    field: &'static str,
    encoded: &str,
    max_encoded: usize,
    max_decoded: usize,
) -> Result<String, ParseError> {
    if encoded.len() > max_encoded {
        return Err(ParseError::Limit(field));
    }
    let bytes = b64_decode(encoded).ok_or(ParseError::InvalidText(field))?;
    if bytes.len() > max_decoded {
        return Err(ParseError::Limit(field));
    }
    let text = String::from_utf8(bytes).map_err(|_| ParseError::InvalidText(field))?;
    if has_control_char(&text) {
        return Err(ParseError::InvalidText(field));
    }
    Ok(text)
}

fn encode_text(text: &str, max_decoded: usize, max_encoded: usize) -> Option<String> {
    if text.len() > max_decoded || has_control_char(text) {
        return None;
    }
    let encoded = b64_encode(text.as_bytes());
    (encoded.len() <= max_encoded).then_some(encoded)
}

/// Standard base64 decode accepting optional trailing `=` padding, rejecting invalid bytes
/// or non-zero trailing padding bits.
fn b64_decode(input: &str) -> Option<Vec<u8>> {
    if input.is_empty() {
        return Some(Vec::new());
    }
    let bytes = input.as_bytes();
    let trimmed = match bytes.iter().rposition(|&b| b != b'=') {
        Some(last) => {
            let pad = bytes.len() - 1 - last;
            if pad > 2 || (pad > 0 && !bytes.len().is_multiple_of(4)) {
                return None;
            }
            &bytes[..=last]
        }
        None => return None,
    };
    if trimmed.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((trimmed.len() * 3) / 4);
    let mut chunks = trimmed.chunks_exact(4);
    for chunk in &mut chunks {
        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        let c = b64_val(chunk[2])?;
        let d = b64_val(chunk[3])?;
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
        out.push((c << 6) | d);
    }
    match chunks.remainder() {
        [] => {}
        [c0, c1] => {
            let a = b64_val(*c0)?;
            let b = b64_val(*c1)?;
            if b & 0x0F != 0 {
                return None;
            }
            out.push((a << 2) | (b >> 4));
        }
        [c0, c1, c2] => {
            let a = b64_val(*c0)?;
            let b = b64_val(*c1)?;
            let c = b64_val(*c2)?;
            if c & 0x03 != 0 {
                return None;
            }
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        }
        _ => return None,
    }
    Some(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn b64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for chunk in &mut chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
    }
    match chunks.remainder() {
        [a] => {
            let n = (*a as u32) << 16;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = ((*a as u32) << 16) | ((*b as u32) << 8);
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spec_terraform_example() {
        let body = b"state=blocked:kind=permission:app=terraform:msg=QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/";
        let report = parse_body(body).expect("valid spec report");
        assert_eq!(report.state, ReportState::State(StatusState::Blocked));
        assert_eq!(report.kind, Some(BlockedKind::Permission));
        assert_eq!(report.app.as_deref(), Some("terraform"));
        assert_eq!(
            report.msg.as_deref(),
            Some("Apply 3 to add, 1 to change, 0 to destroy?")
        );
        assert_eq!(report.id, None);
    }

    #[test]
    fn parses_unpadded_base64_and_ignores_unknown_keys() {
        let body = b" state = working : progress = 42 : id = subagents/a1b2c3d4e5f6 : future = abc : title = c2NvdXQ : msg = UnVubmluZyBiYXNo ";
        let report = parse_body(body).expect("valid report");
        assert_eq!(report.state, ReportState::State(StatusState::Working));
        assert_eq!(report.progress, Some(42));
        assert_eq!(report.id.as_deref(), Some("subagents/a1b2c3d4e5f6"));
        assert_eq!(report.title.as_deref(), Some("scout"));
        assert_eq!(report.msg.as_deref(), Some("Running bash"));
    }

    #[test]
    fn rejects_invalid_id_control_chars_and_limits() {
        // Malformed id must discard whole report, never fall back to root.
        assert_eq!(
            parse_body(b"state=working:id=bad//id"),
            Err(ParseError::InvalidId)
        );
        assert_eq!(
            parse_body(b"state=working:id=a/b/c/d/e/f/g/h/i"),
            Err(ParseError::InvalidId)
        );
        // Control characters (newline) in msg must discard whole report.
        let bad_msg = b64_encode(b"line1\nline2");
        assert_eq!(
            parse_body(format!("state=working:msg={bad_msg}").as_bytes()),
            Err(ParseError::InvalidText("msg"))
        );
        // C1 control character (U+0085 NEL) must discard whole report.
        let c1_msg = b64_encode("hi\u{0085}there".as_bytes());
        assert_eq!(
            parse_body(format!("state=working:msg={c1_msg}").as_bytes()),
            Err(ParseError::InvalidText("msg"))
        );
        // Unknown state must discard whole report.
        assert_eq!(
            parse_body(b"state=paused"),
            Err(ParseError::UnknownState)
        );
        // Key > 16 bytes discards whole report even if unknown.
        assert_eq!(
            parse_body(b"state=working:seventeenletterky=1"),
            Err(ParseError::Limit("key"))
        );
        // Duplicate key where earlier one breaks limit still discards whole report.
        let long_app = "a".repeat(33);
        assert_eq!(
            parse_body(format!("state=working:app={long_app}:app=ok").as_bytes()),
            Err(ParseError::Limit("app"))
        );
    }

    #[test]
    fn scanner_handles_byte_by_byte_splits_queries_prompts_and_ris() {
        let mut scanner = Scanner::new();
        let mut events = Vec::new();
        let stream = concat!(
            "hello ",
            "\x1b]7501;?\x07",
            "\x1b]7501;state=working:app=pi:id=subagents/run1:title=c2NvdXQ=\x1b\\",
            "normal text \x1b]0;window title\x07",
            "\x1b]133;A\x1b\\",
            "\x1bc"
        );
        for byte in stream.as_bytes() {
            scanner.feed(&[*byte], |ev| events.push(ev));
        }
        assert_eq!(events.len(), 4);
        assert_eq!(events[0], ScanEvent::Query { bel: true });
        assert!(matches!(
            &events[1],
            ScanEvent::Report(r)
                if r.state == ReportState::State(StatusState::Working)
                    && r.id.as_deref() == Some("subagents/run1")
                    && r.title.as_deref() == Some("scout")
        ));
        assert_eq!(events[2], ScanEvent::PromptStart);
        assert_eq!(events[3], ScanEvent::FullReset);
    }

    #[test]
    fn store_inherits_app_clears_descendants_and_evicts_lru() {
        let mut store = Store::new();
        store.apply(parse_body(b"state=working:app=deploy").unwrap(), 100);
        store.apply(
            parse_body(b"state=working:id=region/us-east:progress=40").unwrap(),
            200,
        );
        store.apply(
            parse_body(b"state=blocked:kind=permission:id=region/eu-west").unwrap(),
            300,
        );
        assert_eq!(store.active_children(), 2);
        let recs = store.records();
        assert_eq!(recs.len(), 3);
        // Children inherit app=deploy from root.
        assert!(recs.iter().all(|r| r.app.as_deref() == Some("deploy")));

        // Clearing `region` removes both `region/us-east` and `region/eu-west`, keeps root.
        store.apply(parse_body(b"state=clear:id=region").unwrap(), 400);
        assert_eq!(store.len(), 1);
        assert_eq!(store.active_children(), 0);

        // Done survives on_prompt and on_exit; working drops.
        store.apply(parse_body(b"state=done:id=job1").unwrap(), 500);
        store.apply(parse_body(b"state=working:id=job2").unwrap(), 600);
        store.on_prompt();
        assert_eq!(store.len(), 1);
        assert_eq!(store.records()[0].id.as_deref(), Some("job1"));

        // LRU cap at 256.
        for i in 0..300u64 {
            let body = format!("state=working:id=k{i}");
            store.apply(parse_body(body.as_bytes()).unwrap(), 1000 + i);
        }
        assert_eq!(store.len(), MAX_RECORDS);
        assert!(store.records().iter().all(|r| r.id.as_deref() != Some("job1")));
    }

    #[test]
    fn encode_roundtrips_through_scanner() {
        let report = Report {
            state: ReportState::State(StatusState::Blocked),
            id: Some("subagents/r123".into()),
            kind: Some(BlockedKind::Question),
            progress: Some(75),
            app: Some("pi-subagents".into()),
            title: Some("reviewer".into()),
            msg: Some("Waiting for a reply".into()),
        };
        let encoded = report.encode().expect("encodes");
        let mut scanner = Scanner::new();
        let mut got = Vec::new();
        scanner.feed(encoded.as_bytes(), |ev| got.push(ev));
        assert_eq!(got, vec![ScanEvent::Report(report)]);
    }
}
