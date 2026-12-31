//! The side of the runtime: start a program, speak to it, and end it (PROTOCOL.md §2).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::unix::pipe;
use tokio::sync::{mpsc, oneshot};

use crate::refusal::Outcome;
use crate::start::{AsyncChild, Command, Stdio};
use crate::{INVALID_CODE, REFUSED_CODE, UNKNOWN_CODE, frame, method, wire};

/// How long a program has after `shutdown` and its closed standard input before SIGTERM,
/// and after SIGTERM before it is killed.
const GRACE: Duration = Duration::from_secs(5);

/// A notification that a program sent.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub method: String,
    pub params: Value,
}

/// Why a call has no result.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The program refused: the outcome that it gave, or that its refusal of protocol 23, 24 or 25
    /// reads as ([`Outcome::read_23`]).
    #[error("refused: {}", .0.word)]
    Refused(Box<Outcome>),
    /// The program has no such method.
    #[error("unknown method")]
    Unknown,
    /// The program did not answer within the bound of the method.
    #[error("no answer in time")]
    Timeout,
    /// The standard input or output of the program closed.
    #[error("the program closed")]
    Closed,
    /// The program found the parameters invalid, or it gave an answer that does not match
    /// the result of the method.
    #[error("invalid: {0}")]
    Invalid(String),
    /// The program speaks no protocol that `initialize` offered: every version that it
    /// speaks (PROTOCOL.md §3).
    #[error("the program speaks none of the protocols offered: {:?}", .0.protocols)]
    NoCommonProtocol(wire::NoCommonProtocol),
    /// Any other JSON-RPC error.
    #[error("error {code}: {message}")]
    Remote { code: i64, message: String },
}

/// One caller waiting for an id's answer.
struct Waiter {
    serial: u64,
    answer: oneshot::Sender<Value>,
}

/// Every id still owed, by id; `None` once the program's output has ended.
type Pending = Arc<Mutex<Option<HashMap<String, Vec<Waiter>>>>>;

/// A running program.
pub struct Client {
    /// Locked only to kill it, or to wait for it once it is shut down.
    child: Mutex<AsyncChild>,
    stdin: tokio::sync::Mutex<Option<pipe::Sender>>,
    pending: Pending,
    notifications: Mutex<Option<mpsc::UnboundedReceiver<Notification>>>,
    next: AtomicU64,
    /// The protocol version the program picked in `initialize`.
    protocol: Arc<OnceLock<u32>>,
    /// What the program is, after it answered `initialize`.
    kind: OnceLock<wire::Kind>,
    /// For a driver on [`crate::METHODS`] or newer, each method that both sides declare, at
    /// the version that they agree on ([`method::agreed`]). Unset for an adapter and for an
    /// older pick: then each method of the version goes.
    methods: OnceLock<BTreeMap<String, u32>>,
    reader: tokio::task::JoinHandle<()>,
}

impl Client {
    /// Start `command` with `args`. The client appends its standard error to `stderr_log`.
    /// Without `stderr_log`, the program uses the standard error of this process.
    pub async fn spawn(
        command: &Path,
        args: &[String],
        stderr_log: Option<&Path>,
    ) -> std::io::Result<Self> {
        let stderr = match stderr_log {
            Some(path) => Stdio::from(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)?,
            ),
            None => Stdio::inherit(),
        };
        // It gets its own input, output and error, and no other descriptor of this process's
        // (`start`).
        let mut child = Command::new(command)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .kill_on_drop(true)
            .spawn_async()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(std::io::Error::other("the program's stdio is not piped"));
        };
        let pending: Pending = Arc::new(Mutex::new(Some(HashMap::new())));
        let (notify, notifications) = mpsc::unbounded_channel();
        let protocol = Arc::new(OnceLock::new());
        let reader = tokio::spawn(read(stdout, pending.clone(), notify, protocol.clone()));
        Ok(Self {
            child: Mutex::new(child),
            stdin: tokio::sync::Mutex::new(Some(stdin)),
            pending,
            notifications: Mutex::new(Some(notifications)),
            next: AtomicU64::new(1),
            protocol,
            kind: OnceLock::new(),
            methods: OnceLock::new(),
            reader,
        })
    }

    /// Send `initialize`, and read what the program is. The result is
    /// [`CallError::NoCommonProtocol`] when the program speaks none of the versions that
    /// `params` offers, and [`CallError::Invalid`] when the program names a protocol version
    /// that `params` did not offer, or breaks a rule that [`wire::Initialized::check`] reads.
    /// Then [`Client::protocol`] is the version that the program names.
    pub async fn initialize(
        &self,
        params: &wire::InitializeParams,
    ) -> Result<wire::Initialized, CallError> {
        let initialized = self.ask::<method::Initialize>(params).await?;
        if !params.protocol.contains(&initialized.protocol) {
            return Err(CallError::Invalid(format!(
                "protocol {} was not offered",
                initialized.protocol
            )));
        }
        initialized.check().map_err(CallError::Invalid)?;
        let _ = self.protocol.set(initialized.protocol);
        let _ = self.kind.set(initialized.program.kind);
        if initialized.protocol >= crate::METHODS
            && let Some(harness) = &initialized.harness
        {
            let agreed = harness
                .methods
                .keys()
                .filter_map(|name| {
                    method::agreed(&harness.methods, params.methods.as_ref(), name)
                        .map(|version| (name.clone(), version))
                })
                .collect();
            let _ = self.methods.set(agreed);
        }
        Ok(initialized)
    }

    /// The protocol version that the program picked, after it answered `initialize`.
    pub fn protocol(&self) -> Option<u32> {
        self.protocol.get().copied()
    }

    /// The version of `method` (or of [`method::OUTCOME`]) that the runtime and the program
    /// agreed on: the lower of the two that they declare, from [`crate::METHODS`] on; else 1
    /// for each method of the version that it picked. None where either side does not declare
    /// it. Each side sends only the fields of that version.
    pub fn agreed(&self, method: &str) -> Option<u32> {
        match self.methods.get() {
            Some(methods) => methods.get(method).copied(),
            None => Some(1),
        }
    }

    /// Send the request `M` with `params`, wait at most its bound (PROTOCOL.md §9), and read
    /// the answer as its result. A request that the version that the program picked does not
    /// have, or that the two sides did not both declare, gives [`CallError::Unknown`]. The
    /// client does not send it. It sends `params` in the shape of the picked version
    /// ([`wire::said_in`]), and reads an answer with a field that the version has not as
    /// [`CallError::Invalid`] ([`wire::check_said`]).
    pub async fn ask<M: method::Method>(&self, params: &M::Params) -> Result<M::Result, CallError> {
        let unasked = self
            .protocol()
            .is_some_and(|picked| picked < M::SINCE || picked >= M::UNTIL);
        let undeclared = M::NAME != method::SHUTDOWN && self.agreed(M::NAME).is_none();
        if unasked || undeclared {
            return Err(CallError::Unknown);
        }
        let agreed = self.agreed(M::NAME).unwrap_or(1);
        let mut params =
            serde_json::to_value(params).map_err(|e| CallError::Invalid(e.to_string()))?;
        if let Some(picked) = self.protocol() {
            wire::said_in_method(picked, agreed, M::NAME, &mut params);
        }
        let answer = self.call(M::NAME, params, M::BOUND).await?;
        if let Some(picked) = self.protocol() {
            wire::check_said_method(picked, agreed, M::NAME, &answer)
                .map_err(CallError::Invalid)?;
        }
        serde_json::from_value(answer).map_err(|e| CallError::Invalid(e.to_string()))
    }

    /// Call `method` under a new id, and wait at most `within`.
    pub async fn call(
        &self,
        method: &str,
        params: Value,
        within: Duration,
    ) -> Result<Value, CallError> {
        let id = self.next.fetch_add(1, Ordering::Relaxed).to_string();
        self.call_as(&id, method, params, within).await
    }

    /// Call `method` under `id`. Wait at most `within` for the client to write the request
    /// and get the answer. When the same id comes again with the same method and parameters,
    /// the client answers it with the first result.
    ///
    /// When `within` or the caller stops the write of a request before it is complete, the
    /// client kills the program. Half a line is then on the input of the program. A program
    /// that no longer reads its input would hold back each later call. Each call in progress then
    /// gets [`CallError::Closed`], and the next start makes a new process.
    pub async fn call_as(
        &self,
        id: &str,
        method: &str,
        params: Value,
        within: Duration,
    ) -> Result<Value, CallError> {
        let deadline = tokio::time::Instant::now() + within;
        let serial = self.next.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            let Some(pending) = pending.as_mut() else {
                return Err(CallError::Closed);
            };
            pending
                .entry(id.to_owned())
                .or_default()
                .push(Waiter { serial, answer });
        }
        let line = frame::encode(
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
        );
        let written = match tokio::time::timeout_at(deadline, self.write(&line)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(CallError::Closed),
            Err(_) => Err(CallError::Timeout),
        };
        if let Err(error) = written {
            self.forget(id, serial);
            return Err(error);
        }
        match tokio::time::timeout_at(deadline, answered).await {
            Ok(Ok(message)) => self::answer(&message, self.protocol(), self.kind.get().copied()),
            Ok(Err(_)) => Err(CallError::Closed),
            Err(_) => {
                // A late answer is dropped.
                self.forget(id, serial);
                Err(CallError::Timeout)
            }
        }
    }

    /// The notifications of the program, in the order that it sent them. `Some` only the
    /// first time.
    pub fn notifications(&self) -> Option<mpsc::UnboundedReceiver<Notification>> {
        self.notifications
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// Send `shutdown`, wait for its answer, and close standard input. When the program
    /// still runs 5 s later, send SIGTERM. When it still runs 5 s after that, kill it.
    pub async fn shutdown(mut self) -> std::io::Result<std::process::ExitStatus> {
        let _ = self.ask::<method::Shutdown>(&wire::Empty {}).await;
        drop(self.stdin.lock().await.take());
        let child = self.child.get_mut().unwrap_or_else(|e| e.into_inner());
        if let Ok(status) = tokio::time::timeout(GRACE, child.wait()).await {
            self.reader.abort();
            return status;
        }
        if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
            // SAFETY: a signal to the child this client started and has not reaped.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            if let Ok(status) = tokio::time::timeout(GRACE, child.wait()).await {
                self.reader.abort();
                return status;
            }
        }
        child.start_kill()?;
        let status = child.wait().await;
        self.reader.abort();
        status
    }

    /// Write one whole line to the program's input. Waiting for the input is harmless to
    /// cut short; the line once begun is written whole or the program is killed ([`Torn`]).
    async fn write(&self, line: &[u8]) -> std::io::Result<()> {
        let mut stdin = self.stdin.lock().await;
        let Some(stdin) = stdin.as_mut() else {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        };
        let torn = Torn(self);
        stdin.write_all(line).await?;
        stdin.flush().await?;
        std::mem::forget(torn);
        Ok(())
    }

    /// End the program at once: its output closes, so every call in flight reads closed.
    fn kill(&self) {
        let _ = self
            .child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .start_kill();
    }

    fn forget(&self, id: &str, serial: u64) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pending) = pending.as_mut()
            && let Some(waiters) = pending.get_mut(id)
        {
            waiters.retain(|waiter| waiter.serial != serial);
            if waiters.is_empty() {
                pending.remove(id);
            }
        }
    }
}

/// A line being written: dropped before it is whole — its call's bound passed, its caller
/// went, or the write failed — it kills the program, whose input now holds a torn frame.
struct Torn<'a>(&'a Client);

impl Drop for Torn<'_> {
    fn drop(&mut self) {
        self.0.kill();
    }
}

/// Read the program's output until it ends: answers to their waiters, notifications to
/// their channel. A line that is no JSON, or over 16 MiB, is skipped.
async fn read(
    stdout: pipe::Receiver,
    pending: Pending,
    notify: mpsc::UnboundedSender<Notification>,
    protocol: Arc<OnceLock<u32>>,
) {
    let mut stdout = BufReader::new(stdout);
    let mut line = Vec::new();
    while let Ok(Some(read)) = frame::next(&mut stdout, &mut line).await {
        if !matches!(read, frame::Read::Line) {
            continue;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let id = message.get("id").filter(|id| !id.is_null());
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            // A program sends no requests in this version.
            if id.is_none() {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                if let Some(&picked) = protocol.get()
                    && wire::check_said(picked, method, &params).is_err()
                {
                    continue;
                }
                let _ = notify.send(Notification {
                    method: method.to_owned(),
                    params,
                });
            }
            continue;
        }
        let Some(id) = id else {
            continue;
        };
        let key = match id {
            Value::String(id) => id.clone(),
            other => other.to_string(),
        };
        let waiters = {
            let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.as_mut().and_then(|pending| pending.remove(&key))
        };
        for waiter in waiters.into_iter().flatten() {
            let _ = waiter.answer.send(message.clone());
        }
    }
    // Every waiter's sender is dropped with the map: each reads as closed.
    pending.lock().unwrap_or_else(|e| e.into_inner()).take();
}

/// What one answer says, from a program that picked `protocol` and is of `kind` (both unknown
/// on the host channel). A refusal is read by its shape: an outcome (`word`) is protocol 26's,
/// and `{refused, line?}` is 23's and 24's. A program that picked a version says its own shape
/// only; on the host channel, a `host/call` carries the refusal of whichever program answered.
/// An outcome reads as its program may say it ([`Outcome::from_program`]).
fn answer(
    message: &Value,
    protocol: Option<u32>,
    kind: Option<wire::Kind>,
) -> Result<Value, CallError> {
    let Some(error) = message.get("error") else {
        return Ok(message.get("result").cloned().unwrap_or(Value::Null));
    };
    let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
    fn text(value: Option<&Value>) -> Option<&str> {
        value.and_then(Value::as_str)
    }
    let message = text(error.get("message")).unwrap_or_default().to_owned();
    let outcomes = protocol.map(|picked| picked >= crate::OUTCOMES);
    Err(match code {
        REFUSED_CODE => match error.get("data") {
            Some(data) if data.get("word").is_some() => match outcomes {
                Some(false) => CallError::Invalid(
                    "a refusal of protocol 23, 24 or 25 that is an outcome".into(),
                ),
                _ => match Outcome::deserialize(data) {
                    Ok(outcome) => CallError::Refused(Box::new(outcome.from_program(kind))),
                    Err(e) => CallError::Invalid(format!("a refusal that is no outcome: {e}")),
                },
            },
            _ if outcomes == Some(true) => {
                CallError::Invalid("a refusal of protocol 27 that is no outcome".into())
            }
            data => CallError::Refused(Box::new(
                Outcome::read_23(
                    text(data.and_then(|data| data.get("refused"))),
                    text(data.and_then(|data| data.get("line"))).map(str::to_owned),
                )
                .from_program(kind),
            )),
        },
        UNKNOWN_CODE => CallError::Unknown,
        INVALID_CODE => match error
            .get("data")
            .and_then(|data| wire::NoCommonProtocol::deserialize(data).ok())
        {
            Some(speaks) => CallError::NoCommonProtocol(speaks),
            None => CallError::Invalid(message),
        },
        code => CallError::Remote { code, message },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that stops reading its input: a line over the pipe's buffer cannot be
    /// written whole. Each call still answers within its own bound, a call queued behind
    /// the stuck one included, and the program is killed, so the next call reads it closed
    /// and its runtime starts a fresh one.
    #[tokio::test]
    async fn a_program_that_stops_reading_answers_each_call_in_its_bound_and_is_killed() {
        let client = Client::spawn(
            Path::new("sh"),
            &["-c".to_owned(), "exec sleep 30".to_owned()],
            None,
        )
        .await
        .unwrap();
        let big = json!({ "bytes": "x".repeat(1 << 20) });
        let began = std::time::Instant::now();
        let (stuck, queued) = tokio::join!(
            client.call("host/fs/write", big, Duration::from_millis(600)),
            async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                client
                    .call("process/list", json!({}), Duration::from_millis(300))
                    .await
            },
        );
        assert!(matches!(stuck, Err(CallError::Timeout)), "{stuck:?}");
        assert!(matches!(queued, Err(CallError::Timeout)), "{queued:?}");
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "{:?}",
            began.elapsed()
        );

        let next = client
            .call("process/list", json!({}), Duration::from_secs(5))
            .await;
        assert!(matches!(next, Err(CallError::Closed)), "{next:?}");
        // The kill is a signal: the program's input closes before the system reports its
        // exit, so the exit is waited for, not read once.
        let mut exited = None;
        for _ in 0..200 {
            exited = client
                .child
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .try_wait()
                .unwrap();
            if exited.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            exited.is_some(),
            "the program that held a torn line is killed"
        );
    }

    /// The test that is the program the next test runs: this test binary, run again with
    /// [`PROGRAM`] set, serves [`Lister`] on its standard input and output.
    const PROGRAM: &str = "STEERY_SDK_TEST_PROGRAM";

    /// The URLs [`Lister`]'s harness names its servers by, as its configuration spells
    /// them; each `hunter2` is a secret.
    const URLS: &[(&str, Option<&str>)] = &[
        (
            "tracker",
            Some("https://bot:hunter2@mcp.example.com:8443/v1/mcp?token=hunter2#hunter2"),
        ),
        ("socket", Some("wss://hunter2@mcp.example.com/ws")),
        ("slash", Some("https://bot:hunter2/x@mcp.example.com/mcp")),
        (
            "question",
            Some("https://bot:hunter2?x@mcp.example.com/mcp"),
        ),
        (
            "token-question",
            Some("https://sk_live_hunter2?x@mcp.example.com/mcp"),
        ),
        ("token-hash", Some("https://hunter2#x@mcp.example.com/mcp")),
        (
            "digits-question",
            Some("https://bot:1234?x@mcp.example.com/mcp"),
        ),
        (
            "at-question",
            Some("https://bot:foo@hunter2?x@mcp.example.com/mcp"),
        ),
        (
            "at-slash",
            Some("https://bot:foo@hunter2/x@mcp.example.com/mcp"),
        ),
        (
            "digits",
            Some("https://bot:2222/hunter2@mcp.example.com/mcp"),
        ),
        ("loopback", Some("http://[::1]:7000/mcp")),
        ("files", None),
    ];

    /// A driver whose harness loads the servers [`URLS`] names, and in a folder one more;
    /// and whose conversations change after its first listing ([`Lister::conversations`]).
    #[derive(Default)]
    struct Lister {
        listed: std::sync::atomic::AtomicUsize,
        changes: crate::listing::Changes,
    }

    impl Lister {
        /// Its conversations at its `n`th listing: `a` and `b` first; from then on `a`
        /// changed, `b` gone, `c` new and `x` excluded.
        fn conversations(n: usize) -> wire::harness::Listed {
            let session = |id: &str, updated_at: u64| wire::harness::Session {
                external_id: id.into(),
                cwd: None,
                title: None,
                created_at: None,
                updated_at,
                transcripts: vec![format!("/home/a/.lister/{id}.jsonl").into()],
                parent: None,
                app: false,
                sub_agents: Vec::new(),
            };
            let (sessions, excluded) = match n {
                0 => (vec![session("a", 1), session("b", 1)], Vec::new()),
                _ => (vec![session("a", 2), session("c", 2)], vec!["x".into()]),
            };
            wire::harness::Listed {
                sessions,
                excluded,
                complete: true,
                cursor: None,
                after: None,
                gone: Vec::new(),
            }
        }

        /// The quota that it says.
        fn quota() -> wire::harness::Quota {
            use wire::harness::{Quota, QuotaGroup, QuotaState, QuotaWindow};
            Quota {
                groups: vec![
                    QuotaGroup {
                        group: "gemini".into(),
                        models: vec!["gemini-3-pro".into()],
                        account: Some("ab".repeat(32)),
                        state: QuotaState::Low,
                        windows: vec![
                            QuotaWindow {
                                id: "5h".into(),
                                left_pct: 12,
                                resets_at: Some(1_790_000_000_000),
                            },
                            QuotaWindow {
                                id: "weekly".into(),
                                left_pct: 64,
                                resets_at: None,
                            },
                        ],
                        retry_at: None,
                    },
                    QuotaGroup {
                        group: "3p".into(),
                        models: vec!["claude-opus".into()],
                        account: None,
                        state: QuotaState::Exhausted,
                        windows: Vec::new(),
                        retry_at: Some(1_790_000_600_000),
                    },
                    QuotaGroup {
                        group: "local".into(),
                        models: Vec::new(),
                        account: None,
                        state: QuotaState::SignedOut,
                        windows: Vec::new(),
                        retry_at: None,
                    },
                ],
            }
        }

        /// The capacity that it says.
        fn capacity() -> wire::capacity::Capacity {
            use wire::capacity::{
                Account, AccountKind, Bucket, BucketModels, BucketState, Capacity, Identity, Model,
                Reach, SignedIn, Window,
            };
            Capacity {
                models: vec![Model {
                    model: "pro".into(),
                    label: Some("Gemini 3 Pro".into()),
                    vendor: Some("google".into()),
                    vendor_model: Some("gemini-3-pro".into()),
                    levels: vec!["high".into()],
                    runs: Vec::new(),
                    cost: None,
                    access: Some(wire::harness::Access::Maker),
                    reach: Some(Reach::Unreached {
                        why: "connection failed at http://127.0.0.1:8317".into(),
                    }),
                }],
                identities: vec![
                    Identity {
                        vendor: "google".into(),
                        account: Some(Account::of("google", "org-7", AccountKind::Org).unwrap()),
                        signed_in: SignedIn::Yes,
                        signed_in_at: Some(1_790_000_000_000),
                        buckets: vec![
                            Bucket {
                                bucket: "google:pro".into(),
                                models: BucketModels::Models(vec!["gemini-3-pro".into()]),
                                state: BucketState::Low,
                                windows: vec![Window {
                                    id: "5h".into(),
                                    left_pct: 12,
                                    resets_at: Some(1_790_000_600_000),
                                }],
                                vendor_said: false,
                                retry_at: None,
                            },
                            Bucket {
                                bucket: "google:daily".into(),
                                models: BucketModels::All,
                                state: BucketState::Unknown,
                                windows: Vec::new(),
                                vendor_said: false,
                                retry_at: None,
                            },
                        ],
                    },
                    Identity {
                        vendor: "anthropic".into(),
                        account: None,
                        signed_in: SignedIn::Unknown,
                        signed_in_at: None,
                        buckets: Vec::new(),
                    },
                ],
                watch: Vec::new(),
            }
        }

        /// The models that it says, at every pick: `runs` and `access` too
        /// ([`crate::serve`] drops what the pick has not).
        fn models() -> wire::harness::Models {
            use wire::harness::{Access, Model, Models};
            let model = |provider: &str, model: &str, runs: &[&str], access| Model {
                provider: Some(provider.into()),
                model: model.into(),
                label: None,
                thinking: Vec::new(),
                cost: None,
                runs: runs.iter().map(|&run| run.into()).collect(),
                access: Some(access),
            };
            Models {
                models: vec![
                    model("anthropic", "opusplan", &["opus", "sonnet"], Access::Maker),
                    model("copilot", "claude-opus-4.5", &[], Access::ThirdParty),
                    model("gateway", "opus", &[], Access::Configured),
                ],
                unlisted: None,
                watch: Vec::new(),
                signed_in: None,
                signed_in_at: None,
            }
        }
    }

    impl crate::Program for Lister {
        fn initialize(
            &self,
            _params: &wire::InitializeParams,
            protocol: u32,
        ) -> Result<wire::Initialized, crate::Error> {
            Ok(wire::Initialized {
                protocol,
                program: wire::ProgramInfo {
                    id: "lister".parse().map_err(crate::Error::invalid)?,
                    kind: wire::Kind::Harness,
                    release: "1.0.0".into(),
                    label: "Lister".into(),
                    short: "L".into(),
                    tint: None,
                    mark: None,
                },
                harness: Some(Box::new(wire::HarnessInfo {
                    levels: vec![wire::Level::Observe],
                    minimum: None,
                    sign_in: None,
                    knowing: "It has no conversations.".into(),
                    taste: None,
                    lines: wire::Lines::Agent,
                    hosted: Default::default(),
                    transcript: None,
                    identity: wire::Identity {
                        executables: vec!["lister".into()],
                        package: None,
                        session_variable: None,
                        call_meta: None,
                    },
                    setup: wire::SetupFacts {
                        skill: wire::SkillAt::Listed,
                        cuts_tool_text: false,
                        call_bound: None,
                    },
                    reader: None,
                    facts: wire::HarnessFacts {
                        by_file: false,
                        resumes_in_place: false,
                        forks_beside: false,
                        keeps: wire::Keeps {
                            model: false,
                            thinking: false,
                        },
                        door: None,
                        checks_idle: false,
                        worktrees: false,
                        acts: Vec::new(),
                        touches: false,
                    },
                    hooks: Vec::new(),
                    bare: false,
                    bare_tools: false,
                    preset: false,
                    methods: [
                        method::OUTCOME,
                        method::SETUP_PLAN,
                        method::SESSIONS_LIST,
                        method::SESSIONS_LOCATE,
                        method::MCP_LIST,
                        method::CAPACITY,
                    ]
                    .into_iter()
                    .map(|method| (method.to_owned(), 1))
                    .collect(),
                })),
                machine: None,
                settings: Vec::new(),
            })
        }

        async fn call(&self, method: &str, params: Value) -> Result<Value, crate::Error> {
            // The test reads this log: what a program was asked, in order.
            eprintln!("asked {method}");
            if method == method::QUOTA {
                let _: wire::Empty = crate::params(params)?;
                return crate::result(Self::quota());
            }
            if method == method::MODELS {
                let _: wire::Empty = crate::params(params)?;
                return crate::result(Self::models());
            }
            if method == method::CAPACITY {
                let _: wire::Empty = crate::params(params)?;
                return crate::result(Self::capacity());
            }
            if method == method::SESSIONS_LOCATE {
                let asked: wire::harness::Locate = crate::params(params)?;
                let word = match asked.external_id.as_str() {
                    "gone" => crate::refusal::Word::Gone,
                    _ => crate::refusal::Word::Unknown("cosmic-ray".into()),
                };
                return Err(crate::Error::refused(word, "no such conversation"));
            }
            if method == method::SESSIONS_LIST {
                let asked: wire::harness::List = crate::params(params)?;
                let whole = Self::conversations(self.listed.fetch_add(1, Ordering::SeqCst));
                let answer = self.changes.answer(asked.after.as_deref(), whole);
                return crate::result(answer);
            }
            if method != method::MCP_LIST {
                return Err(crate::Error::Unknown);
            }
            let asked: wire::harness::McpList = crate::params(params)?;
            let mut servers: Vec<_> = URLS
                .iter()
                .map(|(server, url)| wire::harness::McpServer::new(*server, *url))
                .collect();
            if let Some(cwd) = asked.cwd {
                servers.push(wire::harness::McpServer::new(
                    cwd.display().to_string(),
                    None,
                ));
            }
            crate::result(wire::harness::McpServers {
                servers,
                ambient: Vec::new(),
                complete: true,
                watch: vec!["/home/a/.lister/mcp.json".into()],
            })
        }
    }

    /// The runtime offers 23, 24, 25 and 26: a program on this crate picks 26 and answers `mcp/list`
    /// with each server's name and its URL bare, or no URL where its host cannot be told
    /// from a password. Offered 23 alone it picks 23, and the client never sends `capacity`
    /// to it; offered neither, it is refused. It names each listing, and given a listing's
    /// cursor it answers only what changed since: the whole listing read back from that is
    /// the one it would give whole. Its skill reads `listed` at every version.
    #[tokio::test]
    async fn a_program_answers_what_its_version_has_and_is_never_asked_what_it_has_not() {
        if std::env::var_os(PROGRAM).is_some() {
            let served = crate::serve(|_notifier| Lister::default()).await;
            std::process::exit(i32::from(served.is_err()));
        }
        let start = || async {
            let program = std::env::current_exe().unwrap();
            let this = "client::tests::a_program_answers_what_its_version_has_and_is_never_asked_what_it_has_not";
            Client::spawn(
                Path::new("env"),
                &[
                    format!("{PROGRAM}=1"),
                    program.display().to_string(),
                    "--exact".into(),
                    this.into(),
                    "--nocapture".into(),
                ],
                None,
            )
            .await
            .unwrap()
        };
        let offer = |protocol: Vec<u32>| wire::InitializeParams {
            methods: (!protocol.iter().any(|v| *v < crate::METHODS)).then(method::spoken),
            protocol,
            runtime: wire::Runtime {
                release: "7.0.0".into(),
                os: "linux".into(),
                arch: "x86_64".into(),
            },
            home: "/home/a".into(),
            config: "/home/a/.config/steery".into(),
            settings: Default::default(),
        };

        let new = start().await;
        assert_eq!(new.protocol(), None);
        let initialized = new
            .initialize(&offer(crate::PROTOCOLS.to_vec()))
            .await
            .unwrap();
        assert_eq!(initialized.protocol, 28);
        assert_eq!(new.protocol(), Some(28));
        let skill = |initialized: &wire::Initialized| {
            initialized
                .harness
                .as_ref()
                .map(|harness| harness.setup.skill)
        };
        assert_eq!(skill(&initialized), Some(wire::SkillAt::Listed));
        let raw = new
            .call(method::MCP_LIST, json!({}), Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(
            raw,
            json!({
                "servers": [
                    {"server": "tracker", "url": "https://mcp.example.com:8443/v1/mcp"},
                    {"server": "socket", "url": "wss://mcp.example.com/ws"},
                    {"server": "slash"},
                    {"server": "question"},
                    {"server": "token-question"},
                    {"server": "token-hash"},
                    {"server": "digits-question"},
                    {"server": "at-question"},
                    {"server": "at-slash"},
                    {"server": "digits"},
                    {"server": "loopback", "url": "http://[::1]:7000/mcp"},
                    {"server": "files"},
                ],
                "complete": true,
                "watch": ["/home/a/.lister/mcp.json"],
            })
        );
        assert!(!raw.to_string().contains("hunter2"), "{raw}");
        assert!(!raw.to_string().contains("sk_live"), "{raw}");
        assert!(!raw.to_string().contains("1234"), "{raw}");
        let unknown = new
            .call(
                method::MCP_LIST,
                json!({"folder": "/home/a"}),
                Duration::from_secs(30),
            )
            .await;
        assert!(matches!(unknown, Err(CallError::Invalid(_))), "{unknown:?}");
        let in_folder = new
            .ask::<method::McpList>(&wire::harness::McpList {
                cwd: Some("/home/a/work".into()),
            })
            .await
            .unwrap();
        assert_eq!(
            in_folder.servers.last(),
            Some(&wire::harness::McpServer {
                server: "/home/a/work".into(),
                url: None,
            })
        );
        new.shutdown().await.unwrap();

        let lists = start().await;
        let initialized = lists
            .initialize(&offer(crate::PROTOCOLS.to_vec()))
            .await
            .unwrap();
        assert_eq!(Some(&initialized.protocol), crate::PROTOCOLS.last());
        assert_eq!(skill(&initialized), Some(wire::SkillAt::Listed));
        let first = lists
            .ask::<method::SessionsList>(&wire::harness::List::default())
            .await
            .unwrap();
        assert_eq!(first.after, None);
        let ids = |listed: &wire::harness::Listed| -> Vec<(String, u64)> {
            listed
                .sessions
                .iter()
                .map(|session| (session.external_id.clone(), session.updated_at))
                .collect()
        };
        assert_eq!(ids(&first), [("a".into(), 1), ("b".into(), 1)]);
        let changed = lists
            .ask::<method::SessionsList>(&wire::harness::List {
                after: first.cursor.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(first.cursor.is_some());
        assert_eq!(changed.after, first.cursor);
        assert_eq!(ids(&changed), [("a".into(), 2), ("c".into(), 2)]);
        assert_eq!(changed.excluded, ["x"]);
        assert_eq!(changed.gone, ["b"]);
        let read_back = first.clone().then(changed.clone()).unwrap();
        let whole = Lister::conversations(1);
        assert_eq!(
            (ids(&read_back), &read_back.excluded, read_back.complete),
            (ids(&whole), &whole.excluded, whole.complete)
        );
        assert_eq!(read_back.cursor, changed.cursor);
        // Changes since the newest listing: none.
        let same = lists
            .ask::<method::SessionsList>(&wire::harness::List {
                after: changed.cursor.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            (same.sessions.len(), same.excluded.len(), same.gone.len()),
            (0, 0, 0)
        );
        assert_eq!(
            read_back.clone().then(same).unwrap().sessions,
            read_back.sessions
        );
        // A cursor it never gave: whole, and never read onto another listing.
        let unknown = lists
            .ask::<method::SessionsList>(&wire::harness::List {
                after: Some("another-process-7".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(unknown.after, None);
        assert_eq!(ids(&unknown), ids(&whole));
        assert_eq!(
            first.then(changed.clone()).map(|l| l.cursor),
            Some(changed.cursor)
        );
        lists.shutdown().await.unwrap();

        let old = start().await;
        let initialized = old.initialize(&offer(vec![25])).await.unwrap();
        assert_eq!(initialized.protocol, 25);
        assert!(initialized.harness.as_ref().unwrap().methods.is_empty());
        let asked = old.ask::<method::Capacity>(&wire::Empty {}).await;
        assert!(matches!(asked, Err(CallError::Unknown)), "{asked:?}");
        old.ask::<method::McpList>(&wire::harness::McpList { cwd: None })
            .await
            .unwrap();
        old.shutdown().await.unwrap();

        let none = start().await;
        let refused = none.initialize(&offer(vec![3, 24])).await;
        let Err(CallError::NoCommonProtocol(speaks)) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(speaks.protocols, crate::PROTOCOLS);
        assert_eq!(none.protocol(), None);
        none.shutdown().await.unwrap();
    }

    /// A driver that picked 26 is asked `capacity`, never `models` or `quota`, and never a
    /// method that it does not declare. One that picked 23, 24 or 25 is asked `models`, `quota`
    /// and `host/status`, never `capacity`. The driver's own log shows what arrived. The
    /// driver writes one `models` for every version: a model's `access` reaches the runtime at
    /// 24, and `serve` leaves it out at 23, where the client reads it as invalid. `capacity`
    /// is the same shape in each direction: states in snake case, `"all"` or a list of
    /// models, an account that is `null` where unknown, the model's `access` kept. A refusal
    /// is an outcome at 26, with an unknown word kept verbatim at layer `unknown`; at 23, 24
    /// and 25 it is `{refused, line}`, with `gone` said as 23's `not-found`, and each reads back
    /// as the same line.
    #[tokio::test]
    async fn a_driver_is_asked_what_its_version_has_and_refuses_in_its_shape() {
        use crate::refusal::{Layer, Word};
        if std::env::var_os(PROGRAM).is_some() {
            let served = crate::serve(|_notifier| Lister::default()).await;
            std::process::exit(i32::from(served.is_err()));
        }
        let offer = |protocol: Vec<u32>| wire::InitializeParams {
            methods: (!protocol.iter().any(|v| *v < crate::METHODS)).then(method::spoken),
            protocol,
            runtime: wire::Runtime {
                release: "7.0.0".into(),
                os: "linux".into(),
                arch: "x86_64".into(),
            },
            home: "/home/a".into(),
            config: "/home/a/.config/steery".into(),
            settings: Default::default(),
        };
        let dir = std::env::temp_dir().join(format!("steery-sdk-capacity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let every = crate::result(Lister::models()).unwrap();
        // Offered 27 alone, the runtime declares its methods too; 25 and 26 still speak `models`.
        // Older offers below the floor (3-24) are rejected.
        assert_eq!(crate::pick(crate::PROTOCOLS, &[3, 21, 22, 23, 24]), None);
        for (offered, picked) in [(vec![27], 27), (vec![26], 26), (vec![25], 25)] {
            let new = picked >= crate::CAPACITY;
            let log = dir.join(format!("{picked}.log"));
            let program = std::env::current_exe().unwrap();
            let this =
                "client::tests::a_driver_is_asked_what_its_version_has_and_refuses_in_its_shape";
            let client = Client::spawn(
                Path::new("env"),
                &[
                    format!("{PROGRAM}=1"),
                    program.display().to_string(),
                    "--exact".into(),
                    this.into(),
                    "--nocapture".into(),
                ],
                Some(&log),
            )
            .await
            .unwrap();
            let initialized = client.initialize(&offer(offered)).await.unwrap();
            assert_eq!(initialized.protocol, picked);

            let capacity = client.ask::<method::Capacity>(&wire::Empty {}).await;
            if !new {
                let said = json!({"models": [
                    {"provider": "anthropic", "model": "opusplan", "thinking": [],
                        "runs": ["opus", "sonnet"], "access": "maker"},
                    {"provider": "copilot", "model": "claude-opus-4.5", "thinking": [],
                        "access": "third_party"},
                    {"provider": "gateway", "model": "opus", "thinking": [],
                        "access": "configured"},
                ], "watch": []});
                let raw = client
                    .call(method::MODELS, json!({}), Duration::from_secs(30))
                    .await
                    .unwrap();
                assert_eq!(raw, said);
                let models = client.ask::<method::Models>(&wire::Empty {}).await.unwrap();
                assert_eq!(serde_json::to_value(models).unwrap(), said);
                assert_eq!(wire::check_said(picked, method::MODELS, &every), Ok(()));
            }
            let quota = client.ask::<method::Quota>(&wire::Empty {}).await;
            let models = client.ask::<method::Models>(&wire::Empty {}).await;
            let host_status = client.ask::<method::HostStatus>(&wire::Empty {}).await;
            // The Lister has no `host/status`: at 23, 24 and 25 it is sent and not found; at 26 it
            // is not declared, so it is not sent.
            assert!(
                matches!(host_status, Err(CallError::Unknown)),
                "{host_status:?}"
            );
            let gone = client
                .ask::<method::SessionsLocate>(&wire::harness::Locate {
                    external_id: "gone".into(),
                })
                .await;
            let odd = client
                .ask::<method::SessionsLocate>(&wire::harness::Locate {
                    external_id: "x".into(),
                })
                .await;
            let Err(CallError::Refused(gone)) = gone else {
                panic!("{gone:?}");
            };
            let Err(CallError::Refused(odd)) = odd else {
                panic!("{odd:?}");
            };
            assert_eq!(gone.evidence.line, "no such conversation");
            // A word that the reader does not know stays verbatim from OUTCOMES on; at 25 and 26
            // it goes out as `refused` and decodes as `Word::Unclassified`.
            let odd_word = if picked >= crate::OUTCOMES {
                Word::Unknown("cosmic-ray".into())
            } else {
                Word::Unclassified
            };
            assert_eq!(odd.word, odd_word);
            assert_eq!(odd.layer, Layer::Unknown);
            assert_eq!(client.agreed(method::SESSIONS_READ).is_some(), !new);
            if new {
                assert_eq!(capacity.unwrap(), Lister::capacity());
                assert!(matches!(quota, Err(CallError::Unknown)), "{quota:?}");
                assert!(matches!(models, Err(CallError::Unknown)), "{models:?}");
                assert_eq!((&gone.word, gone.layer), (&Word::Gone, Layer::Session));
                let raw = client
                    .call(method::CAPACITY, json!({}), Duration::from_secs(30))
                    .await
                    .unwrap();
                let hash = wire::capacity::Account::of(
                    "google",
                    "org-7",
                    wire::capacity::AccountKind::Org,
                )
                .unwrap()
                .hash;
                assert_eq!(
                    raw,
                    json!({
                        "models": [{"model": "pro", "label": "Gemini 3 Pro", "vendor": "google",
                                    "vendor_model": "gemini-3-pro", "levels": ["high"],
                                    "access": "maker",
                                    "reach": {"unreached": {
                                        "why": "connection failed at http://127.0.0.1:8317"}}}],
                        "identities": [
                            {
                                "vendor": "google",
                                "account": {"hash": hash, "kind": "org"},
                                "signed_in": "yes",
                                "signed_in_at": 1_790_000_000_000_u64,
                                "buckets": [
                                    {"bucket": "google:pro", "models": ["gemini-3-pro"],
                                     "state": "low",
                                     "windows": [{"id": "5h", "left_pct": 12,
                                                  "resets_at": 1_790_000_600_000_u64}]},
                                    {"bucket": "google:daily", "models": "all",
                                     "state": "unknown", "windows": []},
                                ],
                            },
                            {"vendor": "anthropic", "account": null, "signed_in": "unknown",
                             "buckets": []},
                        ],
                        "watch": [],
                    })
                );
                for bad in [json!({"all": true}), json!({"models": []})] {
                    let refused = client
                        .call(method::CAPACITY, bad, Duration::from_secs(30))
                        .await;
                    assert!(matches!(refused, Err(CallError::Invalid(_))), "{refused:?}");
                }
            } else {
                assert!(matches!(capacity, Err(CallError::Unknown)), "{capacity:?}");
                assert_eq!(quota.unwrap(), Lister::quota());
                assert!(models.is_ok(), "{models:?}");
                assert_eq!((&gone.word, gone.layer), (&Word::Gone, Layer::Session));
            }
            client.shutdown().await.unwrap();
            let seen = std::fs::read_to_string(&log).unwrap();
            assert!(seen.contains("asked sessions/locate"), "{seen}");
            assert_eq!(seen.contains("asked capacity"), new, "{seen}");
            assert_eq!(seen.contains("asked quota"), !new, "{seen}");
            assert_eq!(seen.contains("asked models"), !new, "{seen}");
            assert_eq!(seen.contains("asked host/status"), !new, "{seen}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn mcp_list_ambient_negotiates_v2_and_folds_on_v1() {
        const SPLIT_PROGRAM: &str = "STEERY_SDK_TEST_MCP_SPLIT";

        struct SplitLister;
        impl crate::Program for SplitLister {
            fn initialize(
                &self,
                _params: &wire::InitializeParams,
                picked: u32,
            ) -> Result<wire::Initialized, crate::Error> {
                Ok(wire::Initialized {
                    protocol: picked,
                    program: wire::ProgramInfo {
                        id: "splitter".parse().unwrap(),
                        kind: wire::Kind::Harness,
                        label: "Splitter".into(),
                        short: "Sp".into(),
                        release: "0.1.0".into(),
                        tint: None,
                        mark: None,
                    },
                    harness: Some(Box::new(wire::HarnessInfo {
                        levels: vec![wire::Level::Observe],
                        minimum: None,
                        sign_in: None,
                        knowing: "Splitter".into(),
                        taste: None,
                        lines: wire::Lines::Agent,
                        hosted: Default::default(),
                        transcript: None,
                        identity: wire::Identity {
                            executables: vec!["splitter".into()],
                            package: None,
                            session_variable: None,
                            call_meta: None,
                        },
                        setup: wire::SetupFacts {
                            skill: wire::SkillAt::Listed,
                            cuts_tool_text: false,
                            call_bound: None,
                        },
                        reader: None,
                        facts: wire::HarnessFacts {
                            by_file: false,
                            resumes_in_place: false,
                            forks_beside: false,
                            keeps: wire::Keeps {
                                model: false,
                                thinking: false,
                            },
                            door: None,
                            checks_idle: false,
                            worktrees: false,
                            acts: Vec::new(),
                            touches: false,
                        },
                        hooks: Vec::new(),
                        bare: true,
                        bare_tools: true,
                        preset: false,
                        methods: [
                            method::OUTCOME,
                            method::SETUP_PLAN,
                            method::SESSIONS_LIST,
                            method::SESSIONS_LOCATE,
                            method::MCP_LIST,
                        ]
                        .into_iter()
                        .map(|name| (name.to_owned(), method::version(name)))
                        .collect(),
                    })),
                    machine: None,
                    settings: Vec::new(),
                })
            }

            async fn call(&self, method: &str, params: Value) -> Result<Value, crate::Error> {
                if method != method::MCP_LIST {
                    return Err(crate::Error::Unknown);
                }
                let _: wire::harness::McpList = crate::params(params)?;
                crate::result(wire::harness::McpServers {
                    servers: vec![wire::harness::McpServer::new(
                        "steery",
                        Some("https://steery.dev/mcp"),
                    )],
                    ambient: vec![wire::harness::McpServer::new(
                        "github",
                        Some("https://api.githubcopilot.com/mcp"),
                    )],
                    complete: false,
                    watch: vec!["/home/a/.splitter/mcp.json".into()],
                })
            }
        }

        if std::env::var_os(SPLIT_PROGRAM).is_some() {
            let served = crate::serve(|_| SplitLister).await;
            std::process::exit(i32::from(served.is_err()));
        }

        let spawn_splitter = || async {
            let program = std::env::current_exe().unwrap();
            let this = "client::tests::mcp_list_ambient_negotiates_v2_and_folds_on_v1";
            Client::spawn(
                Path::new("env"),
                &[
                    format!("{SPLIT_PROGRAM}=1"),
                    program.display().to_string(),
                    "--exact".into(),
                    this.into(),
                    "--nocapture".into(),
                ],
                None,
            )
            .await
            .unwrap()
        };

        // 1. Runtime declaring `method::spoken()` (mcp/list v2): receives split servers + ambient.
        let v2_client = spawn_splitter().await;
        v2_client
            .initialize(&wire::InitializeParams {
                protocol: vec![crate::METHODS],
                runtime: wire::Runtime {
                    release: "7.1.0".into(),
                    os: "linux".into(),
                    arch: "x86_64".into(),
                },
                home: "/home/a".into(),
                config: "/home/a/.config/steery".into(),
                settings: Default::default(),
                methods: Some(method::spoken()),
            })
            .await
            .unwrap();
        assert_eq!(
            v2_client.agreed(method::MCP_LIST),
            Some(method::MCP_LIST_AMBIENT)
        );
        let split = v2_client
            .ask::<method::McpList>(&wire::harness::McpList { cwd: None })
            .await
            .unwrap();
        assert_eq!(split.servers.len(), 1);
        assert_eq!(split.servers[0].server, "steery");
        assert_eq!(split.ambient.len(), 1);
        assert_eq!(split.ambient[0].server, "github");
        v2_client.shutdown().await.unwrap();

        // 2. Older runtime declaring mcp/list v1: `serve` folds `ambient` into `servers` and omits `ambient`.
        let mut v1_methods = method::spoken();
        v1_methods.insert(method::MCP_LIST.to_owned(), 1);
        let v1_client = spawn_splitter().await;
        v1_client
            .initialize(&wire::InitializeParams {
                protocol: vec![crate::METHODS],
                runtime: wire::Runtime {
                    release: "7.0.0".into(),
                    os: "linux".into(),
                    arch: "x86_64".into(),
                },
                home: "/home/a".into(),
                config: "/home/a/.config/steery".into(),
                settings: Default::default(),
                methods: Some(v1_methods),
            })
            .await
            .unwrap();
        assert_eq!(v1_client.agreed(method::MCP_LIST), Some(1));
        let raw_v1 = v1_client
            .call(method::MCP_LIST, json!({}), Duration::from_secs(30))
            .await
            .unwrap();
        assert!(
            raw_v1.get("ambient").is_none(),
            "v1 must omit ambient: {raw_v1}"
        );
        let folded = v1_client
            .ask::<method::McpList>(&wire::harness::McpList { cwd: None })
            .await
            .unwrap();
        assert_eq!(folded.servers.len(), 2);
        assert_eq!(folded.servers[0].server, "steery");
        assert_eq!(folded.servers[1].server, "github");
        assert!(folded.ambient.is_empty());
        v1_client.shutdown().await.unwrap();
    }
}
