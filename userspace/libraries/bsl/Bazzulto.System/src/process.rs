//! Processes: fork, exec, spawn, wait, signals, pipes.

use alloc::string::String;
use alloc::vec::Vec;
use crate::{c_string, check, raw};

/// A pipe: `read_fd` receives what is written to `write_fd`.
///
/// Dropping a `Pipe` closes both ends; take them with [`Pipe::into_raw`] to
/// keep them open.
///
/// Thread safety: `Send`. Stability: stable.
pub struct Pipe {
    /// Read end.
    pub read_fd: i32,
    /// Write end.
    pub write_fd: i32,
}

impl Pipe {
    /// Create a pipe.
    ///
    /// Errors: `-EMFILE`/`-ENOMEM` from the kernel. Stability: stable.
    pub fn new() -> Result<Pipe, i32> {
        let mut fd_pair = [0i32; 2];
        check(raw::raw_pipe(fd_pair.as_mut_ptr()))?;
        Ok(Pipe { read_fd: fd_pair[0], write_fd: fd_pair[1] })
    }

    /// Give up ownership of both ends without closing them: `(read, write)`.
    ///
    /// Stability: stable.
    pub fn into_raw(self) -> (i32, i32) {
        let pair = (self.read_fd, self.write_fd);
        core::mem::forget(self);
        pair
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        raw::raw_close(self.read_fd);
        raw::raw_close(self.write_fd);
    }
}

/// Builder for a child process: program, arguments, environment, standard
/// descriptors. Created by [`Process::spawn`].
///
/// The child inherits the current environment (including changes made with
/// `Environment::set`) plus the variables given to [`ProcessBuilder::env`].
///
/// Thread safety: `Send`. Stability: stable.
pub struct ProcessBuilder {
    path: String,
    arguments: Vec<String>,
    environment_overrides: Vec<(String, String)>,
    stdin_fd: Option<i32>,
    stdout_fd: Option<i32>,
    stderr_fd: Option<i32>,
}

impl ProcessBuilder {
    /// Add an argument after the ones already given. Stability: stable.
    pub fn arg(mut self, argument: &str) -> Self {
        self.arguments.push(String::from(argument));
        self
    }

    /// Set `key=value` in the child's environment. Stability: stable.
    pub fn env(mut self, key: &str, value: &str) -> Self {
        self.environment_overrides.push((String::from(key), String::from(value)));
        self
    }

    /// Make `fd` the child's standard input. The builder takes ownership:
    /// `run` closes `fd` in the parent. Stability: stable.
    pub fn stdin(mut self, fd: i32) -> Self {
        self.stdin_fd = Some(fd);
        self
    }

    /// Make `fd` the child's standard output; ownership as for
    /// [`ProcessBuilder::stdin`]. Stability: stable.
    pub fn stdout(mut self, fd: i32) -> Self {
        self.stdout_fd = Some(fd);
        self
    }

    /// Make `fd` the child's standard error; ownership as for
    /// [`ProcessBuilder::stdin`]. Stability: stable.
    pub fn stderr(mut self, fd: i32) -> Self {
        self.stderr_fd = Some(fd);
        self
    }

    /// Fork, redirect the standard descriptors, and exec the program.
    ///
    /// A child that cannot exec exits with status 127.
    ///
    /// Errors: `-EINVAL` for a NUL inside the path, an argument or a
    /// variable; fork errors from the kernel.
    /// Thread safety: call from a single-threaded process (fork copies only
    /// the calling thread). Stability: stable.
    pub fn run(self) -> Result<SpawnedProcess, i32> {
        let mut environment = crate::environment::Environment::all();
        for (key, value) in &self.environment_overrides {
            environment.insert(key.clone(), value.clone());
        }
        let image = ExecImage::new(&self.path, &self.arguments, environment.iter())?;

        let pid = fork()?;
        if pid == 0 {
            for (fd, target) in [(self.stdin_fd, 0), (self.stdout_fd, 1), (self.stderr_fd, 2)] {
                if let Some(fd) = fd {
                    if fd != target {
                        raw::raw_dup2(fd, target);
                        raw::raw_close(fd);
                    }
                }
            }
            image.exec();
            raw::raw_exit(127);
        }
        for fd in [self.stdin_fd, self.stdout_fd, self.stderr_fd].into_iter().flatten() {
            raw::raw_close(fd);
        }
        Ok(SpawnedProcess { pid })
    }
}

/// NUL-terminated program path, argv and envp, ready for `execve`.
struct ExecImage {
    path: Vec<u8>,
    strings: Vec<Vec<u8>>,
    argument_count: usize,
}

impl ExecImage {
    fn new<'a>(
        path: &str,
        arguments: &[String],
        environment: impl Iterator<Item = (&'a String, &'a String)>,
    ) -> Result<ExecImage, i32> {
        let mut strings = Vec::new();
        strings.push(c_string(path)?);
        for argument in arguments {
            strings.push(c_string(argument)?);
        }
        let argument_count = strings.len();
        for (key, value) in environment {
            let mut entry = String::from(key.as_str());
            entry.push('=');
            entry.push_str(value);
            strings.push(c_string(&entry)?);
        }
        Ok(ExecImage { path: c_string(path)?, strings, argument_count })
    }

    /// Returns the kernel error; on success it does not return.
    fn exec(&self) -> i32 {
        let mut argv: Vec<*const u8> = self.strings[..self.argument_count].iter().map(|s| s.as_ptr()).collect();
        argv.push(core::ptr::null());
        let mut envp: Vec<*const u8> = self.strings[self.argument_count..].iter().map(|s| s.as_ptr()).collect();
        envp.push(core::ptr::null());
        raw::raw_exec(self.path.as_ptr(), argv.as_ptr(), envp.as_ptr()) as i32
    }
}

/// A child process started by [`ProcessBuilder::run`].
///
/// Thread safety: `Send`. Stability: stable.
pub struct SpawnedProcess {
    /// Process ID of the child.
    pub pid: i32,
}

impl SpawnedProcess {
    /// Process ID of the child. Stability: stable.
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// Wait for the child to exit and return its POSIX-encoded wait status
    /// (decode with [`exit_code`] and [`termination_signal`]).
    ///
    /// Errors: `-ECHILD` if it was already waited for, `-EINTR`.
    /// Stability: stable.
    pub fn wait(&self) -> Result<i32, i32> {
        wait(self.pid).map(|(_, status)| status)
    }

    /// Send signal `signal_number` to the child. Stability: stable.
    pub fn kill(&self, signal_number: i32) -> Result<(), i32> {
        kill(self.pid, signal_number)
    }
}

/// Process operations.
///
/// Stability: stable.
pub struct Process;

impl Process {
    /// Start building a child that runs the program at `path` with
    /// `arguments` (not including `argv[0]`, which is `path`).
    ///
    /// Stability: stable.
    pub fn spawn(path: &str, arguments: &[&str]) -> ProcessBuilder {
        ProcessBuilder {
            path: String::from(path),
            arguments: arguments.iter().map(|argument| String::from(*argument)).collect(),
            environment_overrides: Vec::new(),
            stdin_fd: None,
            stdout_fd: None,
            stderr_fd: None,
        }
    }

    /// Process ID of the caller. Stability: stable.
    pub fn id() -> i32 {
        getpid()
    }

    /// Process ID of the caller's parent. Stability: stable.
    pub fn parent_id() -> i32 {
        getppid()
    }

    /// End the process with `code` (low 8 bits reach the parent). Never
    /// returns. Stability: stable.
    pub fn exit(code: i32) -> ! {
        exit(code)
    }
}

/// End the calling thread with `code`; from the main thread, the process.
///
/// Stability: stable.
#[inline]
pub fn exit(code: i32) -> ! {
    raw::raw_exit(code)
}

/// Process ID of the caller. Stability: stable.
#[inline]
pub fn getpid() -> i32 {
    raw::raw_getpid() as i32
}

/// Process ID of the caller's parent. Stability: stable.
#[inline]
pub fn getppid() -> i32 {
    raw::raw_getppid() as i32
}

/// Fork the process: `Ok(0)` in the child, `Ok(child_pid)` in the parent.
///
/// Errors: `-ENOMEM`. Thread safety: only the calling thread is copied.
/// Stability: stable.
#[inline]
pub fn fork() -> Result<i32, i32> {
    check(raw::raw_fork()).map(|pid| pid as i32)
}

/// Replace the process image with the program at `path`, passing `path` and
/// `arguments` as argv and the current environment.
///
/// Errors (it returns only on failure): `-ENOENT`, `-EACCES`, `-EINVAL` for
/// a NUL inside a string. Stability: stable.
pub fn exec(path: &str, arguments: &[&str]) -> Result<!, i32> {
    let arguments: Vec<String> = arguments.iter().map(|argument| String::from(*argument)).collect();
    let environment = crate::environment::Environment::all();
    let image = ExecImage::new(path, &arguments, environment.iter())?;
    Err(image.exec())
}

/// Start the program at `path` as a child with no arguments, through the
/// kernel's `spawn` call (no fork). Returns the child PID.
///
/// Errors: `-ENOENT`, `-EACCES`, `-EINVAL`. Stability: stable.
pub fn spawn(path: &str) -> Result<i32, i32> {
    let path = c_string(path)?;
    check(raw::raw_spawn(path.as_ptr())).map(|pid| pid as i32)
}

/// Wait for child `pid` (-1: any child) to exit: `(pid, wait_status)`.
///
/// Errors: `-ECHILD`, `-EINTR`. Stability: stable.
pub fn wait(pid: i32) -> Result<(i32, i32), i32> {
    let mut status: i32 = 0;
    let result = check(raw::raw_wait(pid, &mut status, 0))?;
    Ok((result as i32, status))
}

/// Send signal `signal_number` to process `pid`.
///
/// Errors: `-ESRCH`, `-EPERM`, `-EINVAL`. Stability: stable.
pub fn kill(pid: i32, signal_number: i32) -> Result<(), i32> {
    check(raw::raw_kill(pid, signal_number)).map(|_| ())
}

/// Exit code of a wait status, or `None` if the process died by a signal.
///
/// Stability: stable.
pub fn exit_code(status: i32) -> Option<i32> {
    if status & 0x7f == 0 { Some((status >> 8) & 0xff) } else { None }
}

/// Signal that ended the process, or `None` if it exited normally.
///
/// Stability: stable.
pub fn termination_signal(status: i32) -> Option<i32> {
    let signal = status & 0x7f;
    if signal != 0 && signal != 0x7f { Some(signal) } else { None }
}
