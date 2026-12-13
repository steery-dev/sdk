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
//! sides read. [`refusal`] holds the only words that a program can refuse with. [`release`]
//! holds the manifest that publishes a release of programs. [`start`] starts a program with
//! the descriptors that it is given and no other, as the client starts each program.

#[cfg(unix)]
pub mod client;
mod frame;
pub mod listing;
pub mod osc7501;
pub mod release;
#[cfg(unix)]
pub mod start;
pub mod wire;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Each protocol version that this crate speaks, oldest first (PROTOCOL.md §10):
///
/// - 4 is 3 with `mcp/list`.
/// - 5 is 4 with needs (`setup/plan`'s `needs`, `needs/give`).
/// - 6 is 5 with `call_ended`'s `waited`.
/// - 7 is 6 with say ids (`say`'s `id`, `stop`'s `say`).
/// - 8 is 7 with `identity.call_meta`.
/// - 9 is 8 with a harness's `lines` and `hosted`.
/// - 10 is 9 with `sessions/list`'s `after`, `cursor` and `gone`.
/// - 11 is 10 without `recap`, which no supported runtime asks.
/// - 12 is 11 with touches (`facts.touches`, `sessions/touched`).
/// - 13 is 12 with a permission hook's `keeps`.
/// - 14 is 13 with the setup format `yaml`.
/// - 15 is 14 with a need asked again (`setup/plan`'s `ask`, `done`'s `unset`).
/// - 16 is 15 with a bare start (`start`'s `bare`, a harness's `bare`).
/// - 17 is 16 with Steery's words fitted to the harness (a hook's `room`, `setup`'s `skill`,
///   the hooks `sub_agent_end` and `compacting`, a moment's `forked_from`).
/// - 18 is 17 with when a harness last signed in (`models`' `signed_in_at`).
/// - 19 is 18 with a failed call's own words (`call_ended`'s `error`).
/// - 20 is 19 with opt-in tracking for sessions started outside Steery (`setup/plan`'s
///   `track_external`).
/// - 21 is 20 with a harness's own taste (a harness's `taste`).
/// - 22 is 21 with the load of a host and the quota of a harness's account (`host/status`,
///   `quota`).
/// - 23 is 22 with what an alias runs (a model's `runs`).
/// - 24 is 23 with whose road a harness reaches a model by (a model's `access`).
/// - 25 is 24 with OSC 7501 program status records (`LiveState.statuses`, `Welcome.program_status`,
///   and [`osc7501`]).
///
/// A program answers with the newest of these that the runtime offers.
pub const PROTOCOLS: &[u32] = &[
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
];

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

/// The first version in which `setup/plan` carries `track_external`: whether sessions started
/// outside Steery are tracked via global harness configuration (PROTOCOL.md §4.1). A driver
/// that picked an older version receives no `track_external`.
pub const TRACK_EXTERNAL: u32 = 20;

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

/// The version that a program answers `initialize` with: the newest of [`PROTOCOLS`] in
/// `offered`. None when the runtime offers none of them.
pub fn pick(offered: &[u32]) -> Option<u32> {
    PROTOCOLS
        .iter()
        .rev()
        .copied()
        .find(|version| offered.contains(version))
}

/// The words that a program refuses with (PROTOCOL.md §8). The runtime and the server
/// decide what each word means. An unknown word goes to the person.
pub mod refusal {
    /// A live writer is in the conversation.
    pub const HARNESS_BUSY: &str = "harness-busy";
    /// The store of the harness has no conversation with this id.
    pub const NOT_FOUND: &str = "not-found";
    /// The folder that the conversation ran in does not exist now.
    pub const NO_PLACE: &str = "no-place";
    /// A door did not accept a connection, or the whole line, in time.
    pub const NO_DOOR: &str = "no-door";
    /// The door accepted the words and did not send an answer.
    pub const NO_ANSWER: &str = "no-answer";
    /// The harness cannot apply a pick of model or thinking.
    pub const SELECTION_UNSUPPORTED: &str = "selection-unsupported";
    /// A picked model is not on the list of the harness on this machine.
    pub const MODEL_MISSING: &str = "model-missing";
    /// A writer that the runtime did not start is in the conversation, and it has no door.
    pub const HELD: &str = "held";
    /// The machine cannot be reached.
    pub const OFFLINE: &str = "offline";
    /// The harness refuses a folder that its person did not trust.
    pub const UNTRUSTED: &str = "untrusted";
    /// The harness is not on the machine.
    pub const NO_BINARY: &str = "no-binary";
    /// The process did not start, or the harness said something that no other word covers.
    pub const START_FAILED: &str = "start-failed";
    /// The turn ended, and its harness did not name a conversation.
    pub const NO_SESSION: &str = "no-session";
    /// A stop did not end what ran: something still runs.
    pub const NOT_STOPPED: &str = "not-stopped";
    /// A stop named a say, but the turn that runs did not start from that say, or the
    /// program could not tell. The program stopped nothing.
    pub const OTHER_TURN: &str = "other-turn";
    /// Any other reason.
    pub const REFUSED: &str = "refused";

    /// Each word above.
    pub const ALL: &[&str] = &[
        HARNESS_BUSY,
        NOT_FOUND,
        NO_PLACE,
        NO_DOOR,
        NO_ANSWER,
        SELECTION_UNSUPPORTED,
        MODEL_MISSING,
        HELD,
        OFFLINE,
        UNTRUSTED,
        NO_BINARY,
        START_FAILED,
        NO_SESSION,
        NOT_STOPPED,
        OTHER_TURN,
        REFUSED,
    ];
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
    /// A refusal: `word` is one of [`refusal`], and `line` is one line for a person.
    #[error("refused: {word}")]
    Refused { word: String, line: Option<String> },
    /// The program has no such method.
    #[error("unknown method")]
    Unknown,
    /// The parameters do not match the parameters of the method.
    #[error("invalid: {0}")]
    Invalid(String),
}

impl Error {
    /// A refusal with one line for a person. An empty line gives no line.
    pub fn refused(word: &'static str, line: impl Into<String>) -> Self {
        let line = line.into();
        Self::Refused {
            word: word.to_owned(),
            line: (!line.is_empty()).then_some(line),
        }
    }

    /// Parameters the program cannot read, and why.
    pub fn invalid(why: impl Into<String>) -> Self {
        Self::Invalid(why.into())
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Refused { word, line } => {
                let mut data = json!({ "refused": word });
                if let Some(line) = line {
                    data["line"] = json!(line);
                }
                json!({ "code": REFUSED_CODE, "message": self.to_string(), "data": data })
            }
            Self::Unknown => json!({ "code": UNKNOWN_CODE, "message": self.to_string() }),
            Self::Invalid(why) => json!({ "code": INVALID_CODE, "message": why }),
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

/// Sends the notifications of a program to the runtime, in order with its answers.
#[derive(Clone)]
pub struct Notifier {
    out: mpsc::UnboundedSender<Option<Vec<u8>>>,
    picked: Arc<OnceLock<u32>>,
}

impl Notifier {
    /// Send `method` with `params`. After the runtime closes the program, the notifier
    /// drops the message. Fields added after the picked protocol version are stripped.
    pub fn notify(&self, method: &str, mut params: Value) {
        if let Some(&protocol) = self.picked.get() {
            wire::said_in(protocol, method, &mut params);
        }
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let _ = self.out.send(Some(frame::encode(&message)));
    }
}

/// A driver or an adapter: what it is, and what it does when the runtime asks.
pub trait Program: Send + Sync + 'static {
    /// What the program is, for the `initialize` of the runtime. It names one version of
    /// `params.protocol`.
    fn initialize(&self, params: &wire::InitializeParams) -> Result<wire::Initialized, Error>;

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
    let picked_shared = Arc::new(OnceLock::new());
    let program = Arc::new(make(Notifier {
        out: out.clone(),
        picked: picked_shared.clone(),
    }));
    let memo = Arc::new(Mutex::new(Memo::default()));
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut line = Vec::new();
    // The version that the program picked, once it answered `initialize`.
    let mut picked = None;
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
            let answered = crate::params::<wire::InitializeParams>(params)
                .and_then(|params| program.initialize(&params))
                .and_then(|initialized| {
                    let said = initialized
                        .said()
                        .map_err(|e| Error::Invalid(e.to_string()))?;
                    picked = Some(initialized.protocol);
                    let _ = picked_shared.set(initialized.protocol);
                    Ok(said)
                });
            give(&memo, &out, key, &id, answered);
            continue;
        }
        let picked = picked.unwrap_or_default();
        let program = program.clone();
        let memo = memo.clone();
        let out = out.clone();
        calls.spawn(async move {
            let answered = match wire::check_said(picked, &method, &params) {
                Err(why) => Err(Error::Invalid(why)),
                Ok(()) => program.call(&method, params).await.map(|mut result| {
                    wire::said_in(picked, &method, &mut result);
                    result
                }),
            };
            give(&memo, &out, key, &id, answered);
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

/// Answer `id`, as many times as it was sent, and keep the answer for its next sending.
fn give(
    memo: &Mutex<Memo>,
    out: &mpsc::UnboundedSender<Option<Vec<u8>>>,
    key: String,
    id: &Value,
    answered: Result<Value, Error>,
) {
    let message = match answered {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error.to_json() }),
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
