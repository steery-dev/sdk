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
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Each protocol version that this crate speaks, oldest first (PROTOCOL.md §10):
///
/// - 25 is the floor (protocols 3–24 are retired): OSC 7501 program status records
///   (`LiveState.statuses`, `Welcome.program_status`, and [`osc7501`]), with the words of 23
///   ([`refusal::ONLY_23`]) and `models` / `quota`.
/// - 26 is 25 with `bare.tools` and `harness.bare_tools` for tool-less bare turns.
/// - 27 is 26 with one typed outcome for every refusal and failed turn ([`refusal::Outcome`]),
///   `capacity` in place of `models` and `quota`, the methods that a driver declares, and
///   `start`'s `session_key`.
/// - 28 is 27 with rich running tool-call details on [`wire::harness::LiveCall`] and
///   [`wire::harness::LiveChild`] (`group`, `server`, `detail`, `about`, `output`, `output_at`)
///   and `Welcome.call_details` on the plugin door.
///
/// A program answers with the newest of these that the runtime offers. Each constant below
/// names the version that added what it gates. The versions before 25 are no longer offered:
/// their constants say only when a shape came.
pub const PROTOCOLS: &[u32] = &[25, 26, 27, 28];

/// The first version in which `say` has an `id` and `stop` can name one (PROTOCOL.md §4.2,
/// §4.3). The runtime gives neither to a program that picked an older version.
pub const SAY_IDS: u32 = 7;

/// The first version in which `identity` can have `call_meta` (PROTOCOL.md §3.3). A driver
/// that picked an older version gives no `call_meta`.
pub const CALL_META: u32 = 8;

/// The first version in which a harness can give `lines` and `hosted` (PROTOCOL.md §3.1).
/// A driver that picked an older version gives neither.
pub const LINES_HOSTED: u32 = 9;

/// The first version in which `sessions/list` takes `after` and answers `cursor`, `after`
/// and `gone` (PROTOCOL.md §4.1): an answer that gives only what changed since an earlier
/// listing ([`listing`]). The runtime gives no `after` to a driver that picked an older
/// version, and that driver answers none of the three.
pub const LIST_CHANGES: u32 = 10;

/// The first version in which a driver can say `facts.touches` and send `sessions/touched`
/// (PROTOCOL.md §4.1). A driver that picked an older version does neither, and the runtime
/// sweeps its conversations.
pub const TOUCHES: u32 = 12;

/// The first version in which a hook can say `keeps`: the standing scopes that its harness
/// keeps (PROTOCOL.md §3.1). A driver that picked an older version leaves it absent, and the
/// runtime offers both scopes.
pub const KEEPS: u32 = 13;

/// The first version in which a setup entry can be `yaml` (PROTOCOL.md §4.1). The runtime
/// refuses the plan of a driver that picked an older version and plans one.
pub const YAML: u32 = 14;

/// The first version in which `setup/plan` takes `ask` and `done` can name `unset`
/// (PROTOCOL.md §4.1). The runtime sends no `ask` to a driver that picked an older version,
/// and that driver names no `unset`.
pub const ASK: u32 = 15;

/// The first version in which a harness can say `bare` and `start` can carry `bare`
/// (PROTOCOL.md §3.1, §4.2). A driver that picked an older version says no `bare`, and the
/// runtime sends it none.
pub const BARE: u32 = 16;

/// The first version in which a hook can say `room`, `setup` says `skill` in place of
/// `reads_skills`, a hook can be `sub_agent_end` or `compacting`, and a moment can carry
/// `forked_from` (PROTOCOL.md §3.1, §4.1). A driver that picked an older version says none
/// of them ([`wire::Initialized::said`] writes `reads_skills` for it), and the runtime sends
/// it none.
pub const WORDS: u32 = 17;

/// The first version in which `models` can say `signed_in_at`: when the harness's own
/// account last signed in here (PROTOCOL.md §4.2). A driver that picked an older version says
/// none, and the runtime dates a login by the first listing that said `signed_in`.
pub const SIGNED_IN_AT: u32 = 18;

/// The first version in which `call_ended` can say `error`: a failed call's failure as its
/// tool said it, without the harness's own words round it and uncut (PROTOCOL.md §4.1). A
/// driver that picked an older version says none, and the runtime reads the call's `tool`
/// words.
pub const CALL_ERROR: u32 = 19;

/// The first version in which a harness can say `taste`: how an agent works best in it, which
/// Steery's skill says after Steery's own taste (PROTOCOL.md §3.1). A driver that picked an
/// older version says none ([`wire::Initialized::said`] drops it).
pub const TASTE: u32 = 21;

/// The first version in which a driver answers `quota`: what the accounts of its harness have
/// left (PROTOCOL.md §4.2). The runtime sends it only to a driver that picked this version
/// or a newer one ([`client::Client::ask`] does not send it to an older pick).
pub const QUOTA: u32 = 22;

/// The first version in which `steery host serve` answers `host/status`: the load of its host
/// (PROTOCOL.md §6.5). A `serve` that does not know it answers -32601, and control then reads
/// no load for that host: control does not check this version before it asks.
pub const HOST_STATUS: u32 = 22;

/// The first version in which a model that `models` lists can say `runs`: the models that an
/// alias runs (PROTOCOL.md §4.2). A driver that picked an older version says none ([`serve`]
/// drops it, and [`wire::check_said`] reads it as invalid), and the runtime reads each model
/// as running itself.
pub const MODEL_RUNS: u32 = 23;

/// The first version in which a model that `models` lists can say `access`: whose road the
/// harness reaches it by (PROTOCOL.md §4.2). A driver that picked an older version says none
/// ([`serve`] drops it, and [`wire::check_said`] reads it as invalid), and the runtime knows
/// nothing of the road.
pub const MODEL_ACCESS: u32 = 24;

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
    out: mpsc::UnboundedSender<Option<Vec<u8>>>,
    /// The version that the program picked; 0 until it answered `initialize`.
    protocol: Arc<AtomicU32>,
}

impl Notifier {
    /// Send `method` with `params`. After the runtime closes the program, the notifier
    /// drops the message.
    pub fn notify(&self, method: &str, mut params: Value) {
        wire::said_in(self.protocol.load(Ordering::SeqCst), method, &mut params);
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let _ = self.out.send(Some(frame::encode(&message)));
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
    Given(Vec<u8>),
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
    let (out, mut lines) = mpsc::unbounded_channel::<Option<Vec<u8>>>();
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
        let _ = out.send(Some(frame::encode(&message)));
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
                            let _ = out.send(Some(line.clone()));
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
    out: &mpsc::UnboundedSender<Option<Vec<u8>>>,
    key: String,
    id: &Value,
    answered: Result<Value, Error>,
    protocol: u32,
    method: &str,
) {
    let message = match answered {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": error.to_json(protocol, method::refuses(method)),
        }),
    };
    let line = frame::encode(&message);
    let times = {
        let mut memo = memo.lock().unwrap_or_else(|e| e.into_inner());
        match memo.calls.get_mut(&key) {
            Some(call) => {
                let times = match call.answer {
                    Answer::Owed { again } => again + 1,
                    Answer::Given(_) => 1,
                };
                call.answer = Answer::Given(line.clone());
                times
            }
            None => 1,
        }
    };
    for _ in 0..times {
        let _ = out.send(Some(line.clone()));
    }
}

fn bad_request(id: Value, why: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": BAD_REQUEST_CODE, "message": why } })
}
