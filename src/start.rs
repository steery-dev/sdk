//! Starting a program, so that it gets the descriptors that it is given and no other.
//!
//! macOS makes a pipe, a socket or an accepted connection, then marks it close-on-exec, in two
//! steps. A program that another thread starts between them holds that descriptor for as long
//! as it runs: a reader of the pipe waits for an end that does not come, a writer to it never
//! hears that its reader is gone, and a connection stays open. Rust's own start passes each
//! descriptor that is not marked yet. So on macOS a [`Command`] starts its program with
//! `posix_spawn` and `POSIX_SPAWN_CLOEXEC_DEFAULT`: the program gets its standard input,
//! output and error, the descriptors that [`Command::keep`] names, and nothing else. Linux
//! makes each of those descriptors close-on-exec in the same step, so there a [`Command`]
//! starts its program as Rust's does.
//!
//! A [`Command`] reads as `std::process::Command` does. [`Command::spawn`] gives a [`Child`]
//! that a thread waits for, [`Command::spawn_async`] an [`AsyncChild`] that a task awaits. A
//! child that is dropped before it is waited for is reaped later, never left a zombie.

use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::ffi::CString;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
#[cfg(target_os = "macos")]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe;
use tokio::signal::unix::{SignalKind, signal};

/// What a program's standard input, output or error is.
#[derive(Debug)]
pub struct Stdio(Io);

#[derive(Debug)]
enum Io {
    Null,
    Inherit,
    Piped,
    Fd(OwnedFd),
}

impl Stdio {
    /// `/dev/null`.
    pub fn null() -> Self {
        Self(Io::Null)
    }

    /// This process's own.
    pub fn inherit() -> Self {
        Self(Io::Inherit)
    }

    /// A pipe, whose other end the child gives this process.
    pub fn piped() -> Self {
        Self(Io::Piped)
    }
}

impl From<File> for Stdio {
    fn from(file: File) -> Self {
        Self(Io::Fd(file.into()))
    }
}

impl From<OwnedFd> for Stdio {
    fn from(fd: OwnedFd) -> Self {
        Self(Io::Fd(fd))
    }
}

/// A program to start, and how.
#[derive(Debug)]
pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    /// Whether the program starts with no variable of this process's.
    env_clear: bool,
    /// Each variable set, or removed (`None`).
    env: BTreeMap<OsString, Option<OsString>>,
    dir: Option<PathBuf>,
    stdio: [Option<Stdio>; 3],
    group: Option<libc::pid_t>,
    session: bool,
    keep: Vec<OwnedFd>,
    kill_on_drop: bool,
}

impl Command {
    /// `program`: a path, or a name found on the `PATH` that the program gets.
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            program: program.as_ref().to_owned(),
            args: Vec::new(),
            env_clear: false,
            env: BTreeMap::new(),
            dir: None,
            stdio: [None, None, None],
            group: None,
            session: false,
            keep: Vec::new(),
            kill_on_drop: false,
        }
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_owned()));
        self
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.env
            .insert(key.as_ref().to_owned(), Some(value.as_ref().to_owned()));
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        for (key, value) in vars {
            self.env(key, value);
        }
        self
    }

    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        self.env.insert(key.as_ref().to_owned(), None);
        self
    }

    /// The program gets no variable of this process's: only those set after.
    pub fn env_clear(&mut self) -> &mut Self {
        self.env_clear = true;
        self.env.clear();
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.dir = Some(dir.as_ref().to_owned());
        self
    }

    pub fn stdin(&mut self, stdio: impl Into<Stdio>) -> &mut Self {
        self.stdio[0] = Some(stdio.into());
        self
    }

    pub fn stdout(&mut self, stdio: impl Into<Stdio>) -> &mut Self {
        self.stdio[1] = Some(stdio.into());
        self
    }

    pub fn stderr(&mut self, stdio: impl Into<Stdio>) -> &mut Self {
        self.stdio[2] = Some(stdio.into());
        self
    }

    /// The program joins process group `group`; 0 starts a group of its own, which the
    /// program leads.
    pub fn process_group(&mut self, group: i32) -> &mut Self {
        self.group = Some(group);
        self
    }

    /// The program starts a session of its own, which it leads: no terminal, no group of
    /// this process's.
    pub fn session(&mut self) -> &mut Self {
        self.session = true;
        self
    }

    /// The program gets `fd` too, under the same number. The command owns it, so this
    /// process's copy closes once the command is dropped.
    pub fn keep(&mut self, fd: OwnedFd) -> &mut Self {
        self.keep.push(fd);
        self
    }

    /// A child that is dropped before it ended is killed first.
    pub fn kill_on_drop(&mut self, kill: bool) -> &mut Self {
        self.kill_on_drop = kill;
        self
    }

    /// Start the program. Its standard input, output and error are this process's where
    /// they are not set.
    pub fn spawn(&mut self) -> io::Result<Child> {
        let started = self.start(Io::Inherit, Io::Inherit, false)?;
        Ok(self.child(started))
    }

    fn child(&self, started: Started) -> Child {
        let [stdin, stdout, stderr] = started.stdio;
        Child {
            pid: started.pid,
            status: None,
            kill_on_drop: self.kill_on_drop,
            stdin: stdin.map(File::from),
            stdout: stdout.map(File::from),
            stderr: stderr.map(File::from),
        }
    }

    /// Start the program for a task to await. It must run inside a Tokio runtime with I/O
    /// and signals enabled.
    pub fn spawn_async(&mut self) -> io::Result<AsyncChild> {
        let started = self.start(Io::Inherit, Io::Inherit, false)?;
        self.async_child(started)
    }

    fn async_child(&self, started: Started) -> io::Result<AsyncChild> {
        let [stdin, stdout, stderr] = started.stdio;
        // Owned at once, so a refused pipe below leaves no child running unowned.
        let mut child = AsyncChild {
            pid: started.pid,
            status: None,
            kill_on_drop: self.kill_on_drop,
            stdin: None,
            stdout: None,
            stderr: None,
        };
        child.stdin = stdin.map(pipe::Sender::from_owned_fd).transpose()?;
        child.stdout = stdout.map(pipe::Receiver::from_owned_fd).transpose()?;
        child.stderr = stderr.map(pipe::Receiver::from_owned_fd).transpose()?;
        Ok(child)
    }

    /// Start the program and wait for it, with all it wrote. Its standard input is
    /// `/dev/null` and its output and error are piped where they are not set.
    pub fn output(&mut self) -> io::Result<Output> {
        let started = self.start(Io::Null, Io::Piped, false)?;
        self.child(started).wait_with_output()
    }

    /// Start the program and wait for it. Its standard input, output and error are this
    /// process's where they are not set.
    pub fn status(&mut self) -> io::Result<ExitStatus> {
        self.spawn()?.wait()
    }

    /// [`Command::output`] for a task to await: its standard input is `/dev/null` and its
    /// output and error are piped where they are not set. A task that stops awaiting it drops
    /// the child, which [`Command::kill_on_drop`] kills.
    pub async fn output_async(&mut self) -> io::Result<Output> {
        let started = self.start(Io::Null, Io::Piped, false)?;
        self.async_child(started)?.wait_with_output().await
    }

    /// [`Command::status`] for a task to await.
    pub async fn status_async(&mut self) -> io::Result<ExitStatus> {
        self.spawn_async()?.wait().await
    }

    /// Replace this process with the program, which keeps this process's pid. It returns
    /// only when it could not.
    pub fn exec(&mut self) -> io::Error {
        match self.start(Io::Inherit, Io::Inherit, true) {
            Ok(_) => io::Error::other("the program was started, but this process was not replaced"),
            Err(error) => error,
        }
    }

    /// The `[stdin, stdout, stderr]` set, else `input` for standard input and `output` for the
    /// other two.
    fn ios(&self, input: Io, output: Io) -> [&Io; 3] {
        static NULL: Io = Io::Null;
        static INHERIT: Io = Io::Inherit;
        static PIPED: Io = Io::Piped;
        let default = |io: &Io| match io {
            Io::Null => &NULL,
            Io::Inherit => &INHERIT,
            _ => &PIPED,
        };
        [
            self.stdio[0]
                .as_ref()
                .map_or(default(&input), |stdio| &stdio.0),
            self.stdio[1]
                .as_ref()
                .map_or(default(&output), |stdio| &stdio.0),
            self.stdio[2]
                .as_ref()
                .map_or(default(&output), |stdio| &stdio.0),
        ]
    }

    /// The environment that the program gets, as `KEY=VALUE`.
    #[cfg(target_os = "macos")]
    fn environment(&self) -> io::Result<Vec<CString>> {
        let mut vars: BTreeMap<OsString, OsString> = if self.env_clear {
            BTreeMap::new()
        } else {
            std::env::vars_os().collect()
        };
        for (key, value) in &self.env {
            match value {
                Some(value) => vars.insert(key.clone(), value.clone()),
                None => vars.remove(key),
            };
        }
        vars.into_iter()
            .map(|(key, value)| {
                let mut pair = key.into_vec();
                pair.push(b'=');
                pair.extend(value.into_vec());
                c_string(pair)
            })
            .collect()
    }

    /// The file that the program names: a path as it is, else the first executable of that
    /// name on the `PATH` that the program gets.
    #[cfg(target_os = "macos")]
    fn resolve(&self) -> io::Result<PathBuf> {
        let program = Path::new(&self.program);
        if self.program.as_bytes().contains(&b'/') {
            return Ok(program.to_owned());
        }
        let path = match self.env.get(OsStr::new("PATH")) {
            Some(path) => path.clone(),
            None if self.env_clear => None,
            None => std::env::var_os("PATH"),
        }
        .unwrap_or_else(|| OsString::from("/usr/bin:/bin"));
        // As `execvp` finds it: in the folder the program starts in, for a relative entry.
        let mut denied = false;
        for folder in std::env::split_paths(&path) {
            let folder = match &self.dir {
                Some(dir) if folder.is_relative() => dir.join(folder),
                _ => folder,
            };
            let candidate = folder.join(program);
            if !candidate.is_file() {
                continue;
            }
            let named = c_string(candidate.as_os_str().as_bytes().to_vec())?;
            // SAFETY: a NUL-terminated path that lives through the call.
            if unsafe { libc::access(named.as_ptr(), libc::X_OK) } == 0 {
                return Ok(candidate);
            }
            denied = true;
        }
        Err(io::Error::from_raw_os_error(if denied {
            libc::EACCES
        } else {
            libc::ENOENT
        }))
    }

    fn start(&self, input: Io, output: Io, exec: bool) -> io::Result<Started> {
        if self.session && self.group.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a program that leads its own session leads its own group too: set one of them",
            ));
        }
        reap_orphans();
        imp::start(self, self.ios(input, output), exec)
    }
}

/// A program started: its pid, and this process's end of each pipe it was given.
struct Started {
    pid: libc::pid_t,
    stdio: [Option<OwnedFd>; 3],
}

/// Each end of a new pipe, both close-on-exec: `(read, write)`. Linux marks them as it makes
/// them; macOS cannot, so a program that Rust's own start starts meanwhile can take them.
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    #[cfg(target_os = "macos")]
    // SAFETY: `fds` holds the two descriptors that `pipe` writes.
    let made = unsafe { libc::pipe(fds.as_mut_ptr()) };
    #[cfg(not(target_os = "macos"))]
    // SAFETY: `fds` holds the two descriptors that `pipe2` writes.
    let made = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    if made == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call opened both, and nothing else owns them.
    let ends = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    #[cfg(target_os = "macos")]
    for end in [&ends.0, &ends.1] {
        // SAFETY: a flag on an open descriptor that `ends` owns.
        if unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(ends)
}

#[cfg(target_os = "macos")]
fn c_string(bytes: Vec<u8>) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "a program, argument, folder or variable holds a NUL",
        )
    })
}

/// For each of standard input, output and error that is piped, its two ends:
/// `(the child's, this process's)`.
fn pipes(ios: [&Io; 3]) -> io::Result<[Option<(OwnedFd, OwnedFd)>; 3]> {
    let mut ends = [None, None, None];
    for (index, io) in ios.into_iter().enumerate() {
        if matches!(io, Io::Piped) {
            let (read, write) = pipe()?;
            ends[index] = Some(if index == 0 {
                (read, write)
            } else {
                (write, read)
            });
        }
    }
    Ok(ends)
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    // In libSystem since macOS 10.15; named here so an older `libc` crate is no matter.
    unsafe extern "C" {
        fn posix_spawn_file_actions_addinherit_np(
            actions: *mut libc::posix_spawn_file_actions_t,
            fd: libc::c_int,
        ) -> libc::c_int;
        fn posix_spawn_file_actions_addchdir_np(
            actions: *mut libc::posix_spawn_file_actions_t,
            path: *const libc::c_char,
        ) -> libc::c_int;
    }

    /// `<sys/spawn.h>`'s: the program leads a session of its own.
    const POSIX_SPAWN_SETSID: libc::c_int = 0x0400;

    fn checked(code: libc::c_int) -> io::Result<()> {
        match code {
            0 => Ok(()),
            code => Err(io::Error::from_raw_os_error(code)),
        }
    }

    struct Actions(libc::posix_spawn_file_actions_t);

    impl Drop for Actions {
        fn drop(&mut self) {
            // SAFETY: initialized in `start`, destroyed once here.
            unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
        }
    }

    struct Attributes(libc::posix_spawnattr_t);

    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: initialized in `start`, destroyed once here.
            unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
        }
    }

    /// `fd`, at a number above standard error: a `dup2` onto 0, 1 or 2 must never overwrite
    /// a descriptor that a later `dup2` reads. Its copy, where one is made, is `held`.
    fn above_stdio(fd: RawFd, held: &mut Vec<OwnedFd>) -> io::Result<RawFd> {
        if fd > 2 {
            return Ok(fd);
        }
        // SAFETY: a copy of an open descriptor at 3 or above, owned by `held`.
        let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
        if copy == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fcntl` opened it, and nothing else owns it.
        held.push(unsafe { OwnedFd::from_raw_fd(copy) });
        Ok(copy)
    }

    /// Whether `fd` is open in this process and passed on at a start: never one of this
    /// process's own close-on-exec descriptors that took a closed standard number.
    fn inheritable(fd: RawFd) -> bool {
        // SAFETY: a flag read; a closed descriptor answers EBADF.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        flags != -1 && flags & libc::FD_CLOEXEC == 0
    }

    pub(super) fn start(command: &Command, ios: [&Io; 3], exec: bool) -> io::Result<Started> {
        let path = c_string(command.resolve()?.into_os_string().into_vec())?;
        let mut argv = vec![c_string(command.program.clone().into_vec())?];
        for arg in &command.args {
            argv.push(c_string(arg.clone().into_vec())?);
        }
        let envp = command.environment()?;
        let dir = command
            .dir
            .as_ref()
            .map(|dir| c_string(dir.clone().into_os_string().into_vec()))
            .transpose()?;
        let mut ends = pipes(ios)?;
        let mut held = Vec::new();

        // SAFETY: every action and attribute is set on an initialized value before
        // `posix_spawn` reads it, and every pointer outlives the call.
        unsafe {
            let mut actions = Actions(std::ptr::null_mut());
            checked(libc::posix_spawn_file_actions_init(&mut actions.0))?;
            let mut attributes = Attributes(std::ptr::null_mut());
            checked(libc::posix_spawnattr_init(&mut attributes.0))?;

            let mut sources = [None; 3];
            for (target, io) in ios.into_iter().enumerate() {
                sources[target] = match io {
                    Io::Piped => {
                        let (child, _) = ends[target].as_ref().expect("a pipe for each piped");
                        Some(above_stdio(child.as_raw_fd(), &mut held)?)
                    }
                    Io::Fd(fd) if fd.as_raw_fd() != target as RawFd => {
                        Some(above_stdio(fd.as_raw_fd(), &mut held)?)
                    }
                    _ => None,
                };
            }
            for (target, io) in ios.into_iter().enumerate() {
                let target = target as libc::c_int;
                match (io, sources[target as usize]) {
                    (Io::Null, _) => checked(libc::posix_spawn_file_actions_addopen(
                        &mut actions.0,
                        target,
                        c"/dev/null".as_ptr(),
                        if target == 0 {
                            libc::O_RDONLY
                        } else {
                            libc::O_WRONLY
                        },
                        0,
                    ))?,
                    (_, Some(source)) => checked(libc::posix_spawn_file_actions_adddup2(
                        &mut actions.0,
                        source,
                        target,
                    ))?,
                    // This process's own, or a descriptor already at its number: kept where
                    // this process passes it on, closed in the program otherwise.
                    (Io::Inherit | Io::Fd(_), None) if inheritable(target) => checked(
                        posix_spawn_file_actions_addinherit_np(&mut actions.0, target),
                    )?,
                    _ => {}
                }
            }
            for fd in &command.keep {
                checked(posix_spawn_file_actions_addinherit_np(
                    &mut actions.0,
                    fd.as_raw_fd(),
                ))?;
            }
            if let Some(dir) = &dir {
                checked(posix_spawn_file_actions_addchdir_np(
                    &mut actions.0,
                    dir.as_ptr(),
                ))?;
            }

            // The program starts with no signal blocked, and SIGPIPE as the system sets it:
            // Rust ignores SIGPIPE in this process.
            let mut flags = libc::POSIX_SPAWN_CLOEXEC_DEFAULT
                | libc::POSIX_SPAWN_SETSIGMASK
                | libc::POSIX_SPAWN_SETSIGDEF;
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            checked(libc::posix_spawnattr_setsigmask(&mut attributes.0, &none))?;
            let mut pipe_signal: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut pipe_signal);
            libc::sigaddset(&mut pipe_signal, libc::SIGPIPE);
            checked(libc::posix_spawnattr_setsigdefault(
                &mut attributes.0,
                &pipe_signal,
            ))?;
            if let Some(group) = command.group {
                flags |= libc::POSIX_SPAWN_SETPGROUP;
                checked(libc::posix_spawnattr_setpgroup(&mut attributes.0, group))?;
            }
            if command.session {
                flags |= POSIX_SPAWN_SETSID;
            }
            if exec {
                flags |= libc::POSIX_SPAWN_SETEXEC;
            }
            checked(libc::posix_spawnattr_setflags(
                &mut attributes.0,
                flags as libc::c_short,
            ))?;

            let mut argv_pointers: Vec<*mut libc::c_char> =
                argv.iter().map(|arg| arg.as_ptr().cast_mut()).collect();
            argv_pointers.push(std::ptr::null_mut());
            let mut envp_pointers: Vec<*mut libc::c_char> =
                envp.iter().map(|var| var.as_ptr().cast_mut()).collect();
            envp_pointers.push(std::ptr::null_mut());
            let mut pid: libc::pid_t = 0;
            checked(libc::posix_spawn(
                &mut pid,
                path.as_ptr(),
                &actions.0,
                &attributes.0,
                argv_pointers.as_ptr(),
                envp_pointers.as_ptr(),
            ))?;
            Ok(Started {
                pid,
                stdio: ends
                    .each_mut()
                    .map(|ends| ends.take().map(|(_, ours)| ours)),
            })
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::os::unix::process::CommandExt;

    use super::*;

    pub(super) fn start(command: &Command, ios: [&Io; 3], exec: bool) -> io::Result<Started> {
        let mut run = std::process::Command::new(&command.program);
        run.args(&command.args);
        if command.env_clear {
            run.env_clear();
        }
        for (key, value) in &command.env {
            match value {
                Some(value) => run.env(key, value),
                None => run.env_remove(key),
            };
        }
        if let Some(dir) = &command.dir {
            run.current_dir(dir);
        }
        let mut ends = pipes(ios)?;
        for (index, io) in ios.into_iter().enumerate() {
            let stdio = match io {
                Io::Null => std::process::Stdio::null(),
                Io::Inherit => std::process::Stdio::inherit(),
                Io::Piped => {
                    let (child, _) = ends[index].as_ref().expect("a pipe for each piped");
                    std::process::Stdio::from(child.try_clone()?)
                }
                Io::Fd(fd) => std::process::Stdio::from(fd.try_clone()?),
            };
            match index {
                0 => run.stdin(stdio),
                1 => run.stdout(stdio),
                _ => run.stderr(stdio),
            };
        }
        if let Some(group) = command.group {
            run.process_group(group);
        }
        if command.session || !command.keep.is_empty() {
            let session = command.session;
            let keep: Vec<RawFd> = command.keep.iter().map(AsRawFd::as_raw_fd).collect();
            // SAFETY: `setsid` and `fcntl` are async-signal-safe, and touch only the child.
            unsafe {
                run.pre_exec(move || {
                    if session && libc::setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    for &fd in &keep {
                        if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
        }
        if exec {
            return Err(run.exec());
        }
        let child = run.spawn()?;
        let pid = libc::pid_t::try_from(child.id()).map_err(io::Error::other)?;
        // Rust's handle neither waits for nor kills its child when dropped: the pid is ours.
        drop(child);
        Ok(Started {
            pid,
            stdio: ends
                .each_mut()
                .map(|ends| ends.take().map(|(_, ours)| ours)),
        })
    }
}

/// The children dropped before they were reaped: each is reaped once it ended.
static ORPHANS: Mutex<Vec<libc::pid_t>> = Mutex::new(Vec::new());

/// Reap each orphan that ended.
fn reap_orphans() {
    let mut orphans = ORPHANS.lock().unwrap_or_else(|e| e.into_inner());
    orphans.retain(|&pid| matches!(reaped(pid, false), Ok(None)));
}

/// `pid`'s status once it ended, reaped; `None` while it runs, unless `block`.
fn reaped(pid: libc::pid_t, block: bool) -> io::Result<Option<ExitStatus>> {
    let mut status = 0;
    loop {
        // SAFETY: `status` is written by `waitpid` alone.
        let waited =
            unsafe { libc::waitpid(pid, &mut status, if block { 0 } else { libc::WNOHANG }) };
        match waited {
            0 => return Ok(None),
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
            _ => return Ok(Some(ExitStatus::from_raw(status))),
        }
    }
}

/// End `pid` at once.
fn kill(pid: libc::pid_t) -> io::Result<()> {
    // SAFETY: a signal to a child this process started and has not reaped.
    if unsafe { libc::kill(pid, libc::SIGKILL) } == -1 {
        let error = io::Error::last_os_error();
        // ESRCH: another wait reaped it, so it ended.
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error);
        }
    }
    Ok(())
}

/// A child dropped before it was reaped: killed where it is to be, and reaped now or once it
/// ended.
fn orphaned(pid: libc::pid_t, kill_on_drop: bool) {
    if kill_on_drop {
        let _ = kill(pid);
    }
    if matches!(reaped(pid, false), Ok(None)) {
        ORPHANS.lock().unwrap_or_else(|e| e.into_inner()).push(pid);
        reap_later();
    }
}

/// Whether a task reaps the orphans as each SIGCHLD comes.
static REAPING: AtomicBool = AtomicBool::new(false);

/// Reap the orphans as they end, on a task of the runtime this runs in. Outside one, each
/// start and each look at a child reaps them.
fn reap_later() {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    if REAPING.swap(true, Ordering::AcqRel) {
        return;
    }
    runtime.spawn(async {
        let mut children = signal(SignalKind::child()).ok();
        loop {
            reap_orphans();
            if no_orphans() {
                REAPING.store(false, Ordering::Release);
                // An orphan that came after the look, and found this task still reaping.
                if no_orphans() || REAPING.swap(true, Ordering::AcqRel) {
                    return;
                }
                continue;
            }
            let heard = match children.as_mut() {
                Some(children) => children.recv().await.is_some(),
                None => false,
            };
            if !heard {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    });
}

fn no_orphans() -> bool {
    ORPHANS.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

/// A started program that a thread waits for.
#[derive(Debug)]
pub struct Child {
    pid: libc::pid_t,
    status: Option<ExitStatus>,
    kill_on_drop: bool,
    pub stdin: Option<File>,
    pub stdout: Option<File>,
    pub stderr: Option<File>,
}

impl Child {
    pub fn id(&self) -> u32 {
        self.pid as u32
    }

    /// Wait for it to end. Its standard input closes first, so it does not wait on it.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.stdin.take());
        if let Some(status) = self.status {
            return Ok(status);
        }
        reap_orphans();
        let status = reaped(self.pid, true)?.expect("a blocking wait gives a status");
        self.status = Some(status);
        Ok(status)
    }

    /// Its status once it ended, without waiting.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_none() {
            reap_orphans();
            self.status = reaped(self.pid, false)?;
        }
        Ok(self.status)
    }

    /// End it at once, with SIGKILL.
    pub fn kill(&mut self) -> io::Result<()> {
        if self.status.is_some() {
            return Ok(());
        }
        kill(self.pid)
    }

    /// Wait for it to end, with all that it wrote on its piped output and error.
    pub fn wait_with_output(mut self) -> io::Result<Output> {
        drop(self.stdin.take());
        let (stdout, stderr) = read_both(self.stdout.take(), self.stderr.take())?;
        Ok(Output {
            status: self.wait()?,
            stdout,
            stderr,
        })
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if self.status.is_none() {
            orphaned(self.pid, self.kill_on_drop);
        }
    }
}

/// Read `stdout` and `stderr` to their ends at once, so neither fills while the other waits.
fn read_both(stdout: Option<File>, stderr: Option<File>) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut streams = [stdout, stderr];
    let mut read = [Vec::new(), Vec::new()];
    for stream in streams.iter().flatten() {
        // SAFETY: flags on an open descriptor that `streams` owns.
        let flags = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_GETFL) };
        // SAFETY: as above.
        if flags == -1
            || unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) }
                == -1
        {
            return Err(io::Error::last_os_error());
        }
    }
    while streams.iter().any(Option::is_some) {
        let mut polled = streams.each_ref().map(|stream| libc::pollfd {
            fd: stream.as_ref().map_or(-1, AsRawFd::as_raw_fd),
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: two `pollfd`s that live through the call; a negative fd is skipped.
        if unsafe { libc::poll(polled.as_mut_ptr(), 2, -1) } == -1 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        for (index, stream) in streams.iter_mut().enumerate() {
            let Some(from) = stream.as_mut() else {
                continue;
            };
            if polled[index].revents == 0 {
                continue;
            }
            match from.read_to_end(&mut read[index]) {
                Ok(_) => *stream = None,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
    let [out, err] = read;
    Ok((out, err))
}

/// A started program that a task awaits.
#[derive(Debug)]
pub struct AsyncChild {
    pid: libc::pid_t,
    status: Option<ExitStatus>,
    kill_on_drop: bool,
    pub stdin: Option<pipe::Sender>,
    pub stdout: Option<pipe::Receiver>,
    pub stderr: Option<pipe::Receiver>,
}

impl AsyncChild {
    /// Its pid while it was not reaped; `None` after.
    pub fn id(&self) -> Option<u32> {
        self.status.is_none().then_some(self.pid as u32)
    }

    /// Wait for it to end. Its standard input closes first, so it does not wait on it.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.stdin.take());
        // Heard before the first look: a child that ends after the look is heard.
        let mut children = signal(SignalKind::child())?;
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            if children.recv().await.is_none() {
                return Err(io::Error::other("this process no longer hears SIGCHLD"));
            }
        }
    }

    /// Its status once it ended, without waiting.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_none() {
            reap_orphans();
            self.status = reaped(self.pid, false)?;
        }
        Ok(self.status)
    }

    /// Send it SIGKILL, and return without waiting.
    pub fn start_kill(&mut self) -> io::Result<()> {
        if self.status.is_some() {
            return Ok(());
        }
        kill(self.pid)
    }

    /// End it with SIGKILL, and wait for it.
    pub async fn kill(&mut self) -> io::Result<()> {
        self.start_kill()?;
        self.wait().await.map(|_| ())
    }

    /// Wait for it to end, with all that it wrote on its piped output and error.
    pub async fn wait_with_output(mut self) -> io::Result<Output> {
        drop(self.stdin.take());
        let read = |from: Option<pipe::Receiver>| async move {
            let mut bytes = Vec::new();
            if let Some(mut from) = from {
                from.read_to_end(&mut bytes).await?;
            }
            io::Result::Ok(bytes)
        };
        let (stdout, stderr) =
            tokio::try_join!(read(self.stdout.take()), read(self.stderr.take()))?;
        Ok(Output {
            status: self.wait().await?,
            stdout,
            stderr,
        })
    }
}

impl Drop for AsyncChild {
    fn drop(&mut self) {
        if self.status.is_none() {
            orphaned(self.pid, self.kill_on_drop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether descriptor `fd` is open in a shell that the command starts.
    #[cfg(target_os = "macos")]
    fn sees(command: &mut Command, fd: RawFd) -> String {
        let out = command
            .args([
                "-c",
                &format!("if (: >&{fd}) 2>/dev/null; then echo open; else echo closed; fi"),
            ])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// A descriptor that a thread made and has not marked yet: the program does not get it,
    /// unless [`Command::keep`] names it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_program_gets_only_what_it_is_given() {
        let mut fds = [0; 2];
        // SAFETY: a pipe of this test's own, left unmarked as a racing thread's would be.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: `pipe` opened both, and nothing else owns them.
        let (read, _write) =
            unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        assert_eq!(sees(&mut Command::new("sh"), read.as_raw_fd()), "closed");
        let kept = read.try_clone().unwrap();
        let number = kept.as_raw_fd();
        assert_eq!(sees(Command::new("sh").keep(kept), number), "open");
        let out = std::process::Command::new("sh")
            .args([
                "-c",
                &format!(
                    "if (: >&{}) 2>/dev/null; then echo open; else echo closed; fi",
                    read.as_raw_fd()
                ),
            ])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "open",
            "Rust's own start passes it"
        );
    }

    #[test]
    fn output_status_env_folder_and_a_missing_program() {
        let out = Command::new("sh")
            .args(["-c", "pwd; echo \"$A:$B\"; echo err >&2; exit 3"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("A", "a")
            .current_dir("/")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(3));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "/\na:\n");
        assert_eq!(String::from_utf8(out.stderr).unwrap(), "err\n");

        let missing = Command::new("no-such-program-anywhere")
            .output()
            .unwrap_err();
        assert_eq!(missing.raw_os_error(), Some(libc::ENOENT), "{missing}");

        let removed = Command::new("sh")
            .args(["-c", "echo \"${HOME:-none}\""])
            .env_remove("HOME")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(removed.stdout).unwrap(), "none\n");
    }

    #[test]
    fn a_group_and_a_session_of_its_own() {
        let out = Command::new("sh")
            .args(["-c", "ps -o pid= -o pgid= -p $$"])
            .process_group(0)
            .output()
            .unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        let fields: Vec<&str> = said.split_whitespace().collect();
        assert_eq!(fields[0], fields[1], "it leads its group: {said}");
        let both = Command::new("true")
            .process_group(0)
            .session()
            .spawn()
            .unwrap_err();
        assert_eq!(both.kind(), io::ErrorKind::InvalidInput, "{both}");

        let mut child = Command::new("sleep").arg("5").session().spawn().unwrap();
        // SAFETY: plain reads of a child's ids.
        let (group, session) = unsafe {
            (
                libc::getpgid(child.id() as libc::pid_t),
                libc::getsid(child.id() as libc::pid_t),
            )
        };
        assert_eq!((group, session), (child.id() as i32, child.id() as i32));
        child.kill().unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
    }

    #[tokio::test]
    async fn a_task_awaits_its_child() {
        let mut child = Command::new("sh")
            .args(["-c", "read line; echo \"got $line\"; exit 7"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn_async()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        tokio::io::AsyncWriteExt::write_all(&mut stdin, b"x\n")
            .await
            .unwrap();
        drop(stdin);
        let out = child.wait_with_output().await.unwrap();
        assert_eq!(out.status.code(), Some(7));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "got x\n");

        let mut sleeping = Command::new("sleep").arg("30").spawn_async().unwrap();
        assert!(sleeping.try_wait().unwrap().is_none());
        sleeping.kill().await.unwrap();
        assert_eq!(sleeping.id(), None);

        let out = Command::new("sh")
            .args(["-c", "echo out; echo err >&2; exit 2"])
            .output_async()
            .await
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "out\n");
        assert_eq!(String::from_utf8(out.stderr).unwrap(), "err\n");
        let status = Command::new("true").status_async().await.unwrap();
        assert!(status.success());
    }

    /// A child dropped while it runs is killed where it is to be, and reaped as it ends with
    /// nothing else started or waited for: no zombie.
    #[tokio::test]
    async fn a_dropped_child_is_reaped() {
        let child = Command::new("sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn_async()
            .unwrap();
        let pid = child.pid;
        drop(child);
        // SAFETY: a signal 0 asks only whether `pid` is still a process, a zombie too.
        let alive = || unsafe { libc::kill(pid, 0) } == 0;
        for _ in 0..200 {
            if !alive() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(!alive(), "reaped");
    }
}
