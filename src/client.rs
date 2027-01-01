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
            Ok(Ok(message)) => self::answer(message, self.protocol(), self.kind.get().copied()),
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
        if let Some(waiters) = waiters {
            deliver(waiters, message);
        }
    }
    // Every waiter's sender is dropped with the map: each reads as closed.
    pending.lock().unwrap_or_else(|e| e.into_inner()).take();
}

/// Send in registration order. The last (usually only) waiter owns the original.
fn deliver(mut waiters: Vec<Waiter>, message: Value) {
    if let Some(last) = waiters.pop() {
        for waiter in waiters {
            let _ = waiter.answer.send(message.clone());
        }
        let _ = last.answer.send(message);
    }
}

/// What one answer says, from a program that picked `protocol` and is of `kind` (both unknown
/// on the host channel). A refusal is read by its shape: an outcome (`word`) is protocol 26's,
/// and `{refused, line?}` is 23's and 24's. A program that picked a version says its own shape
/// only; on the host channel, a `host/call` carries the refusal of whichever program answered.
/// An outcome reads as its program may say it ([`Outcome::from_program`]).
fn answer(
    mut message: Value,
    protocol: Option<u32>,
    kind: Option<wire::Kind>,
) -> Result<Value, CallError> {
    let Some(error) = message.get("error") else {
        return Ok(message
            .get_mut("result")
            .map(Value::take)
            .unwrap_or(Value::Null));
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
