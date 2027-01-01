//! Steery's program protocol ([PROTOCOL.md](https://github.com/steery-dev/sdk/blob/main/PROTOCOL.md)):
//! the one contract between Steery's runtime and each driver and adapter.
//!
//! A program is a child process. It speaks JSON-RPC 2.0 on its standard input and output,
//! one JSON object on each line. [`serve`] is that loop for a program in Rust:
//!
//! - It answers `initialize` and `shutdown`.
//! - It keeps the answers to the last 256 ids.
//! - It gives each other method to a [`Program`].
//!
//! [`client::Client`] is the side of the runtime. [`wire`] holds each shape that the two
//! sides read. [`refusal`] holds the only words that a program can refuse with, and the
//! [`refusal::Outcome`] that carries one. [`release`] holds the manifest that publishes a
//! release of programs. [`start`] starts a program with the descriptors that it is given and no
//! other, as the client starts each program.

mod classify;
#[cfg(unix)]
pub mod client;
mod frame;
pub mod listing;
pub mod model_match;
pub mod osc7501;
pub mod refusal;
pub mod release;
#[cfg(unix)]
pub mod start;
pub mod wire;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::de::DeserializeOwned;
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Each protocol version that this crate speaks, oldest first (PROTOCOL.md §10):
///
/// - 25 is the floor (protocols 3–24 are retired): OSC 7501 program status records
///   (`LiveState.statuses`, `Welcome.program_status`, and [`osc7501`]), with `models` / `quota`.
/// - 26 is 25 with `bare.tools` and `harness.bare_tools` for tool-less bare turns.
/// - 27 is 26 with one typed outcome for every refusal and failed turn ([`refusal::Outcome`]),
///   `capacity` in place of `models` and `quota`, the methods that a driver declares, and
///   `start`'s `session_key`.
/// - 28 is 27 with rich running tool-call details on [`wire::harness::LiveCall`] and
///   [`wire::harness::LiveChild`] (`group`, `server`, `detail`, `about`, `output`, `output_at`)
///   and `Welcome.call_details` on the plugin door.
/// - 29 is 28 with normalized `edited_paths` on [`wire::harness::Call`] for `FilesEdit` calls.
///
/// A program answers with the newest of these that the runtime offers. Each constant below
/// names the version that added what it gates.
pub const PROTOCOLS: &[u32] = &[25, 26, 27, 28, 29];

/// The first version in which `LiveState` can carry OSC 7501 program status records
/// (`LiveState.statuses`, PROTOCOL.md §4.3). A driver that picked an older version says none
/// ([`Notifier::notify`] drops it, and [`wire::check_said`] reads it as invalid).
pub const PROGRAM_STATUS: u32 = 25;

/// The first version in which a harness can say `bare_tools` (`HarnessInfo.bare_tools`,
/// PROTOCOL.md §3.1) and `start`'s `bare` can carry `tools` (`Bare.tools`, §4.2), including
/// `none` for tool-less bare turns such as a live canvas plotter. A driver that picked 25 or
/// older says no `bare_tools` ([`wire::Initialized::said`] drops it), and the runtime sends
/// it no `bare.tools` ([`wire::said_in`] drops it).
pub const BARE_TOOLS: u32 = 26;

/// The first version in which a refusal is an [`refusal::Outcome`] of the one vocabulary
/// ([`refusal::ALL`]), valid on every method, and in which `turn/read` and `ended` can say an
/// `outcome` (PROTOCOL.md §2, §8). A program that picked an older version refuses with
/// `{refused, line?}` ([`serve`] writes that shape for it) and says no `outcome`.
pub const OUTCOMES: u32 = 27;

/// The first version in which a driver answers `capacity` (PROTOCOL.md §4.2), and is no longer
/// asked `models` or `quota`; and in which `ended`, a `Sample` and a `LiveState` can say
/// `account` and `vendor_model`.
pub const CAPACITY: u32 = 27;

/// The first version in which a driver declares its methods and `preset` (PROTOCOL.md §3.1),
/// `start` carries `session_key`, and `turn/read` says a `stage` or a `retry` (§4.2). The
/// runtime sends a driver that picked it only the methods that it declares.
pub const METHODS: u32 = 27;

/// The first version in which [`wire::harness::LiveCall`] carries rich running tool-call details
/// (`group`, `server`, `detail`, `about`, `output`, `output_at`) and [`wire::harness::LiveChild`]
/// carries `detail` and `about` (PROTOCOL.md §4.3, §4.4). A driver that picked 27 or older says
/// none ([`wire::said_in`] drops them), and a plugin omits them on `hello` and until `welcome`
/// sets `call_details: true`.
pub const LIVE_CALL_DETAILS: u32 = 28;

/// The first version in which [`wire::harness::Call`] carries `edited_paths`: file paths
/// edited by a `FilesEdit` tool call, normalized at the driver boundary (PROTOCOL.md §4.1).
/// A driver that picked 28 or older omits it ([`wire::said_in`] drops it).
pub const CALL_EDITED_PATHS: u32 = 29;

/// The version that a program answers `initialize` with: the newest version that it
/// `speaks` and the runtime `offered`. None when they share none: [`serve`] then answers
/// [`wire::NoCommonProtocol`] for the program.
pub fn pick(speaks: &[u32], offered: &[u32]) -> Option<u32> {
    speaks
        .iter()
        .copied()
        .filter(|version| offered.contains(version))
        .max()
}

pub mod method;

/// The JSON-RPC error code of a refusal.
pub const REFUSED_CODE: i64 = -32001;
/// The JSON-RPC error code of a method the program does not have.
pub const UNKNOWN_CODE: i64 = -32601;
/// The JSON-RPC error code of parameters the program cannot read.
pub const INVALID_CODE: i64 = -32602;
/// The JSON-RPC error code of a message that is not a request: not JSON, too long, or sent
/// before `initialize`.
pub const BAD_REQUEST_CODE: i64 = -32600;

/// Why a program does not do what the runtime asks.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A refusal: the outcome that says why. [`serve`] writes it in the shape of the version
    /// that the program picked.
    #[error("refused: {}", .0.word)]
    Refused(Box<refusal::Outcome>),
    /// The program has no such method.
    #[error("unknown method")]
    Unknown,
    /// The parameters do not match the parameters of the method.
    #[error("invalid: {0}")]
    Invalid(String),
    /// The runtime's `initialize` offers no protocol that the program speaks. [`serve`] says
    /// it for the program; a program never gives it.
    #[error("the runtime offers no protocol that this program speaks: {:?}", .0.protocols)]
    NoCommonProtocol(wire::NoCommonProtocol),
}

impl Error {
    /// A refusal with `word`, its own layer, and one line for a person.
    pub fn refused(word: refusal::Word, line: impl Into<String>) -> Self {
        Self::Refused(Box::new(refusal::Outcome::new(word, line)))
    }

    /// A refusal that says `outcome`.
    pub fn outcome(outcome: refusal::Outcome) -> Self {
        Self::Refused(Box::new(outcome))
    }

    /// Parameters the program cannot read, and why.
    pub fn invalid(why: impl Into<String>) -> Self {
        Self::Invalid(why.into())
    }

    /// The JSON-RPC error, as a program that picked `protocol` says it, as a refusal of a
    /// method whose 23 words are `refuses`.
    fn to_json(&self, protocol: u32, refuses: Option<&[&str]>) -> Value {
        match self {
            Self::Refused(outcome) => json!({
                "code": REFUSED_CODE,
                "message": self.to_string(),
                "data": outcome.data(protocol, refuses),
            }),
            Self::Unknown => json!({ "code": UNKNOWN_CODE, "message": self.to_string() }),
            Self::Invalid(why) => json!({ "code": INVALID_CODE, "message": why }),
            Self::NoCommonProtocol(speaks) => json!({
                "code": INVALID_CODE,
                "message": self.to_string(),
                "data": speaks,
            }),
        }
    }
}

/// The parameters of a method, read as `T`.
pub fn params<T: DeserializeOwned>(value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|e| Error::Invalid(e.to_string()))
}

/// The result of a method, written as JSON.
pub fn result<T: Serialize>(value: T) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|e| Error::Invalid(e.to_string()))
}

/// Sends the notifications of a program to the runtime, in order with its answers, in the
/// shape of the version that the program picked ([`wire::said_in`]).
#[derive(Clone)]
pub struct Notifier {
    out: mpsc::UnboundedSender<Option<Arc<[u8]>>>,
    /// The version that the program picked; 0 until it answered `initialize`.
    protocol: Arc<AtomicU32>,
}

/// Whether `serde_json/preserve_order` is active in the Cargo dependency graph.
///
/// Checking `serde_json::Map` once lets zero-copy reply envelopes emit the exact same key order
/// as `serde_json::json!` under both default `BTreeMap` and unified `preserve_order`.
fn preserve_order() -> bool {
    static PRESERVE: OnceLock<bool> = OnceLock::new();
    *PRESERVE.get_or_init(|| {
        let mut map = serde_json::Map::new();
        map.insert("b".to_owned(), Value::Null);
        map.insert("a".to_owned(), Value::Null);
        map.keys().next().map(String::as_str) == Some("b")
    })
}

#[derive(Serialize)]
struct NotificationEnvelope<'a> {
    jsonrpc: &'static str,
    method: &'a str,
    params: &'a Value,
}

struct OkEnvelope<'a> {
    id: &'a Value,
    result: &'a Value,
}

impl Serialize for OkEnvelope<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("OkEnvelope", 3)?;
        if preserve_order() {
            state.serialize_field("jsonrpc", "2.0")?;
            state.serialize_field("id", self.id)?;
            state.serialize_field("result", self.result)?;
        } else {
            state.serialize_field("id", self.id)?;
            state.serialize_field("jsonrpc", "2.0")?;
            state.serialize_field("result", self.result)?;
        }
        state.end()
    }
}

struct ErrEnvelope<'a> {
    id: &'a Value,
    error: &'a Value,
}

impl Serialize for ErrEnvelope<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("ErrEnvelope", 3)?;
        if preserve_order() {
            state.serialize_field("jsonrpc", "2.0")?;
            state.serialize_field("id", self.id)?;
            state.serialize_field("error", self.error)?;
        } else {
            state.serialize_field("error", self.error)?;
            state.serialize_field("id", self.id)?;
            state.serialize_field("jsonrpc", "2.0")?;
        }
        state.end()
    }
}

impl Notifier {
    /// Send `method` with `params`. After the runtime closes the program, the notifier
    /// drops the message.
    pub fn notify(&self, method: &str, mut params: Value) {
        wire::said_in(self.protocol.load(Ordering::SeqCst), method, &mut params);
        let line = frame::encode(&NotificationEnvelope {
            jsonrpc: "2.0",
            method,
            params: &params,
        });
        let _ = self.out.send(Some(Arc::from(line)));
    }
}

/// A driver or an adapter: what it is, and what it does when the runtime asks.
pub trait Program: Send + Sync + 'static {
    /// Each protocol version that the program speaks. [`serve`] picks the newest of them that
    /// the runtime offers ([`pick`]); with none in common, it answers `initialize` itself
    /// ([`wire::NoCommonProtocol`]), and the program's own `initialize` never runs.
    fn protocols(&self) -> &[u32] {
        PROTOCOLS
    }

    /// What the program is, for the `initialize` of the runtime. `picked` is the version that
    /// [`serve`] picked from [`Self::protocols`], and [`serve`] answers with it as `protocol`
    /// whatever the program sets there, so the program's shapes and its answer never differ.
    fn initialize(
        &self,
        params: &wire::InitializeParams,
        picked: u32,
    ) -> Result<wire::Initialized, Error>;

    /// Any other method. For a method that the program does not have, give [`Error::Unknown`].
    fn call(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, Error>> + Send;
}

/// How many answers a program keeps for an id sent again.
const MEMO: usize = 256;

/// One id's call: the method and parameters it was sent with, and its answer once there
/// is one, or how many more times it is owed.
struct Call {
    method: String,
    params: Value,
    answer: Answer,
}

enum Answer {
    Owed { again: usize },
    Given(Arc<[u8]>),
}

#[derive(Default)]
struct Memo {
    calls: HashMap<String, Call>,
    order: VecDeque<String>,
}

impl Memo {
    fn remember(&mut self, key: String, call: Call) {
        self.order.push_back(key.clone());
        self.calls.insert(key, call);
        while self.order.len() > MEMO {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            // An answer still owed is kept past the bound: it is forgotten once given.
            if matches!(
                self.calls.get(&oldest).map(|call| &call.answer),
                Some(Answer::Given(_))
            ) {
                self.calls.remove(&oldest);
            } else {
                self.order.push_back(oldest);
                break;
            }
        }
    }
}

/// Serve the program of `make` on standard input and output until `shutdown`, or until the
/// runtime closes standard input. The loop answers each call that the runtime already sent
/// first, and `shutdown` last.
pub async fn serve<P: Program>(make: impl FnOnce(Notifier) -> P) -> std::io::Result<()> {
    let (out, mut lines) = mpsc::unbounded_channel::<Option<Arc<[u8]>>>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(Some(line)) = lines.recv().await {
            stdout.write_all(&line).await?;
            stdout.flush().await?;
        }
        stdout.flush().await
    });
    let protocol = Arc::new(AtomicU32::new(0));
    let program = Arc::new(make(Notifier {
        out: out.clone(),
        protocol: protocol.clone(),
    }));
    let memo = Arc::new(Mutex::new(Memo::default()));
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut line = Vec::new();
    // The version that the program picked, once it answered `initialize`, and the agreed method
    // versions (PROTOCOL.md §3, method versions).
    let mut picked = None;
    let mut agreed_methods: Arc<BTreeMap<String, u32>> = Arc::new(BTreeMap::new());
    // Every call still running: `shutdown` is answered once each has been.
    let mut calls = tokio::task::JoinSet::new();
    let mut shutdown = None;
    let send = |message: Value| {
        let _ = out.send(Some(Arc::from(frame::encode(&message))));
    };
    while let Some(read) = frame::next(&mut stdin, &mut line).await? {
        while calls.try_join_next().is_some() {}
        let message = match read {
            frame::Read::TooLong => {
                send(bad_request(Value::Null, "the line is over 16 MiB"));
                continue;
            }
            frame::Read::Line => {
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                match serde_json::from_slice::<Value>(&line) {
                    Ok(message) => message,
                    Err(e) => {
                        send(bad_request(Value::Null, &format!("not JSON: {e}")));
                        continue;
                    }
                }
            }
        };
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // Answers to requests a program never sends, in this version.
            continue;
        };
        let method = method.to_owned();
        let params = match message.get("params") {
            Some(params) if !params.is_null() => params.clone(),
            _ => json!({}),
        };
        let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
            // A notification from the runtime: done, and answered by nobody.
            if picked.is_some() {
                let program = program.clone();
                calls.spawn(async move {
                    let _ = program.call(&method, params).await;
                });
            }
            continue;
        };
        if method == method::SHUTDOWN {
            shutdown = Some(id);
            break;
        }
        if picked.is_none() && method != method::INITIALIZE {
            send(bad_request(id, "send `initialize` first"));
            continue;
        }
        let key = id.to_string();
        {
            let mut memo = memo.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(call) = memo.calls.get_mut(&key) {
                if call.method != method || call.params != params {
                    send(bad_request(id, "this id was sent with another call"));
                } else {
                    match &mut call.answer {
                        Answer::Given(line) => {
                            let _ = out.send(Some(Arc::clone(line)));
                        }
                        Answer::Owed { again } => *again += 1,
                    }
                }
                continue;
            }
            memo.remember(
                key.clone(),
                Call {
                    method: method.clone(),
                    params: params.clone(),
                    answer: Answer::Owed { again: 0 },
                },
            );
        }
        if method == method::INITIALIZE {
            let answered = crate::params::<wire::InitializeParams>(params).and_then(|params| {
                let speaks = program.protocols();
                let version = pick(speaks, &params.protocol).ok_or_else(|| {
                    let mut protocols = speaks.to_vec();
                    protocols.sort_unstable();
                    protocols.dedup();
                    Error::NoCommonProtocol(wire::NoCommonProtocol { protocols })
                })?;
                let mut initialized = program.initialize(&params, version)?;
                initialized.protocol = version;
                let agreed = if version >= crate::METHODS
                    && let Some(harness) = &initialized.harness
                {
                    harness
                        .methods
                        .keys()
                        .filter_map(|name| {
                            method::agreed(&harness.methods, params.methods.as_ref(), name)
                                .map(|ver| (name.clone(), ver))
                        })
                        .collect()
                } else {
                    BTreeMap::new()
                };
                let said = initialized
                    .said()
                    .map_err(|e| Error::Invalid(e.to_string()))?;
                picked = Some(version);
                agreed_methods = Arc::new(agreed);
                protocol.store(version, Ordering::SeqCst);
                Ok(said)
            });
            let picked = picked.unwrap_or_default();
            give(&memo, &out, key, &id, answered, picked, &method);
            continue;
        }
        let picked = picked.unwrap_or_default();
        let method_version = agreed_methods.get(&method).copied().unwrap_or(1);
        let program = program.clone();
        let memo = memo.clone();
        let out = out.clone();
        calls.spawn(async move {
            let answered = match wire::check_said_method(picked, method_version, &method, &params) {
                Err(why) => Err(Error::Invalid(why)),
                Ok(()) => program.call(&method, params).await.map(|mut result| {
                    wire::said_in_method(picked, method_version, &method, &mut result);
                    result
                }),
            };
            give(&memo, &out, key, &id, answered, picked, &method);
        });
    }
    while calls.join_next().await.is_some() {}
    if let Some(id) = shutdown {
        send(json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
    }
    let _ = out.send(None);
    match writer.await {
        Ok(written) => written,
        Err(e) => Err(std::io::Error::other(e)),
    }
}

/// Answer `id`, as many times as it was sent, and keep the answer for its next sending. A
/// refusal takes the shape of `protocol`, the version that the program picked, and of
/// `method`'s refusal words of 23.
fn give(
    memo: &Mutex<Memo>,
    out: &mpsc::UnboundedSender<Option<Arc<[u8]>>>,
    key: String,
    id: &Value,
    answered: Result<Value, Error>,
    protocol: u32,
    method: &str,
) {
    let line: Arc<[u8]> = Arc::from(match answered {
        Ok(result) => frame::encode(&OkEnvelope {
            id,
            result: &result,
        }),
        Err(error) => {
            let error = error.to_json(protocol, method::refuses(method));
            frame::encode(&ErrEnvelope { id, error: &error })
        }
    });
    let times = {
        let mut memo = memo.lock().unwrap_or_else(|e| e.into_inner());
        match memo.calls.get_mut(&key) {
            Some(call) => {
                let times = match call.answer {
                    Answer::Owed { again } => again + 1,
                    Answer::Given(_) => 1,
                };
                call.answer = Answer::Given(Arc::clone(&line));
                times
            }
            None => 1,
        }
    };
    for _ in 1..times {
        if out.send(Some(Arc::clone(&line))).is_err() {
            return;
        }
    }
    let _ = out.send(Some(line));
}

fn bad_request(id: Value, why: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": BAD_REQUEST_CODE, "message": why } })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_process_list(n: usize) -> Value {
        let processes = (0..n)
            .map(|i| wire::process::Entry {
                pid: 1000 + i as u32,
                ppid: 1 + (i % 7) as u32,
                pgid: 1000 + (i / 4) as u32,
                process_start: 1_767_200_000_000 + i as u64 * 17,
                command: format!("worker-proc-{i:03}"),
                args: Some(vec![
                    format!("/usr/local/bin/worker-proc-{i:03}"),
                    "--flag".to_owned(),
                    format!("val\"\\\n{i}"),
                ]),
                user: "tester".to_owned(),
                cwd: Some(PathBuf::from(format!("/tmp/work-{i}"))),
                stopped: i % 5 == 0,
            })
            .collect();
        serde_json::to_value(wire::process::Listed { processes }).unwrap()
    }

    #[test]
    fn give_and_notify_match_json_macro_bytes_across_success_error_large_and_ids() {
        let ids = [
            json!("req-1"),
            json!(42),
            json!(-7),
            json!("escaped\"\\\n\u{0001}🚀"),
            json!(true),
        ];
        let payloads = [
            json!({}),
            json!(null),
            json!([]),
            json!({ "z": 1, "a": [true, false, null, -3.5, "x\"y\\z\n"] }),
            sample_process_list(64),
            sample_process_list(512),
        ];

        for id in &ids {
            for payload in &payloads {
                let expected = frame::encode(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": payload,
                }));
                let key = id.to_string();
                let memo = Mutex::new(Memo::default());
                memo.lock().unwrap().remember(
                    key.clone(),
                    Call {
                        method: method::PROCESS_LIST.to_owned(),
                        params: json!({}),
                        answer: Answer::Owed { again: 0 },
                    },
                );
                let (tx, mut rx) = mpsc::unbounded_channel();
                give(
                    &memo,
                    &tx,
                    key.clone(),
                    id,
                    Ok(payload.clone()),
                    28,
                    method::PROCESS_LIST,
                );
                let sent = rx.try_recv().unwrap().unwrap();
                assert_eq!(&*sent, expected.as_slice());
                assert!(rx.try_recv().is_err());

                // Memo and channel share the exact same Arc allocation (zero buffer copies).
                let guard = memo.lock().unwrap();
                match &guard.calls.get(&key).unwrap().answer {
                    Answer::Given(cached) => assert!(Arc::ptr_eq(&sent, cached)),
                    Answer::Owed { .. } => panic!("expected Answer::Given"),
                }
            }
        }

        let errors: Vec<(u32, Error)> = vec![
            (28, Error::refused(refusal::Word::read("offline"), "gone")),
            (25, Error::refused(refusal::Word::read("offline"), "gone")),
            (28, Error::Unknown),
            (28, Error::invalid("bad params")),
            (
                28,
                Error::NoCommonProtocol(wire::NoCommonProtocol {
                    protocols: PROTOCOLS.to_vec(),
                }),
            ),
        ];
        for (protocol, error) in errors {
            let id = json!("err-1");
            let expected = frame::encode(&json!({
                "jsonrpc": "2.0",
                "id": &id,
                "error": error.to_json(protocol, method::refuses(method::PROCESS_LIST)),
            }));
            let memo = Mutex::new(Memo::default());
            let (tx, mut rx) = mpsc::unbounded_channel();
            give(
                &memo,
                &tx,
                id.to_string(),
                &id,
                Err(error),
                protocol,
                method::PROCESS_LIST,
            );
            let sent = rx.try_recv().unwrap().unwrap();
            assert_eq!(&*sent, expected.as_slice());
        }

        // Notification framing byte parity.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let notifier = Notifier {
            out: tx,
            protocol: Arc::new(AtomicU32::new(28)),
        };
        let params = json!({ "b": [1, 2], "a": "hello\nworld" });
        let expected = frame::encode(&json!({
            "jsonrpc": "2.0",
            "method": "bench/event",
            "params": &params,
        }));
        notifier.notify("bench/event", params);
        let sent = rx.try_recv().unwrap().unwrap();
        assert_eq!(&*sent, expected.as_slice());
    }

    #[test]
    fn give_shares_single_buffer_for_duplicate_owed_and_handles_writer_disconnect() {
        let id = json!("dup-1");
        let key = id.to_string();
        let memo = Mutex::new(Memo::default());
        memo.lock().unwrap().remember(
            key.clone(),
            Call {
                method: method::PROCESS_LIST.to_owned(),
                params: json!({}),
                answer: Answer::Owed { again: 3 },
            },
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        give(
            &memo,
            &tx,
            key.clone(),
            &id,
            Ok(sample_process_list(8)),
            28,
            method::PROCESS_LIST,
        );
        let mut received = Vec::new();
        while let Ok(Some(line)) = rx.try_recv() {
            received.push(line);
        }
        assert_eq!(received.len(), 4);
        let cached = match &memo.lock().unwrap().calls.get(&key).unwrap().answer {
            Answer::Given(line) => Arc::clone(line),
            Answer::Owed { .. } => panic!("expected Answer::Given"),
        };
        for line in &received {
            assert!(Arc::ptr_eq(line, &cached));
        }

        // Writer disconnected before `give`: must not panic and still caches Answer::Given.
        let (dead_tx, dead_rx) = mpsc::unbounded_channel();
        drop(dead_rx);
        let key2 = "\"dead\"".to_owned();
        memo.lock().unwrap().remember(
            key2.clone(),
            Call {
                method: method::PROCESS_LIST.to_owned(),
                params: json!({}),
                answer: Answer::Owed { again: 5 },
            },
        );
        give(
            &memo,
            &dead_tx,
            key2.clone(),
            &json!("dead"),
            Ok(sample_process_list(4)),
            28,
            method::PROCESS_LIST,
        );
        assert!(matches!(
            memo.lock().unwrap().calls.get(&key2).unwrap().answer,
            Answer::Given(_)
        ));
    }
}
