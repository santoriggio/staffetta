//! Starts programs the same way on every system.
//!
//! A program is always a name plus arguments, never a shell line. Stopping it
//! stops everything it started: through a job object on Windows, and through
//! its process group and its descendants on Unix.

use std::collections::VecDeque;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use process_wrap::tokio::{ChildWrapper, CommandWrap};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::task::JoinHandle;

/// How much of the end of standard error is kept for error messages.
const STDERR_TAIL: usize = 8 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    #[error("cannot find \"{command}\": is it installed and on your PATH?")]
    NotFound { command: String },
    #[error("cannot start \"{command}\": {source}")]
    Start { command: String, source: io::Error },
}

/// Which environment variables to hide from a program, besides anything that
/// ends in `_API_KEY`. Names are compared without case, as Windows does.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnvRules {
    pub strip_prefixes: &'static [&'static str],
    pub strip: &'static [&'static str],
    /// Exceptions to the prefixes.
    pub allow: &'static [&'static str],
}

impl EnvRules {
    /// Whether a variable is hidden. `keep` holds the names the user lets through.
    pub fn hides(&self, name: &str, keep: &[String]) -> bool {
        if keep.iter().any(|k| k.eq_ignore_ascii_case(name)) {
            return false;
        }
        let name = name.to_ascii_uppercase();
        if name.ends_with("_API_KEY") || self.strip.contains(&name.as_str()) {
            return true;
        }
        self.strip_prefixes.iter().any(|p| name.starts_with(p))
            && !self.allow.contains(&name.as_str())
    }
}

/// A program to start.
#[derive(Debug, Clone)]
pub struct ProcessSpec {
    command: String,
    args: Vec<OsString>,
    cwd: PathBuf,
    env: Vec<(String, OsString)>,
    env_rules: EnvRules,
    keep_env: Vec<String>,
}

impl ProcessSpec {
    pub fn new(command: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            command: command.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            env: Vec::new(),
            env_rules: EnvRules::default(),
            keep_env: Vec::new(),
        }
    }

    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    pub fn args<A: AsRef<OsStr>>(mut self, args: impl IntoIterator<Item = A>) -> Self {
        self.args
            .extend(args.into_iter().map(|a| a.as_ref().to_owned()));
        self
    }

    /// Sets a variable after the cleanup, so it is always visible.
    pub fn env(mut self, name: impl Into<String>, value: impl Into<OsString>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    pub fn clean_env(mut self, rules: EnvRules, keep: &[String]) -> Self {
        self.env_rules = rules;
        self.keep_env = keep.to_vec();
        self
    }

    /// Must be called inside a Tokio runtime.
    pub fn start(self) -> Result<Process, ProcessError> {
        // Resolving the full path first makes `.cmd` files work on Windows,
        // where the standard library then quotes their arguments safely.
        let program = find(&self.command, &self.cwd).ok_or_else(|| ProcessError::NotFound {
            command: self.command.clone(),
        })?;
        let mut command = CommandWrap::with_new(program, |command| {
            command
                .args(&self.args)
                .current_dir(&self.cwd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            for (name, _) in env::vars_os() {
                if name
                    .to_str()
                    .is_some_and(|n| self.env_rules.hides(n, &self.keep_env))
                {
                    command.env_remove(name);
                }
            }
            command.envs(self.env.iter().map(|(name, value)| (name, value)));
        });
        #[cfg(unix)]
        command.wrap(process_wrap::tokio::ProcessGroup::leader());
        #[cfg(windows)]
        command.wrap(process_wrap::tokio::JobObject);

        let mut child = command.spawn().map_err(|source| ProcessError::Start {
            command: self.command,
            source,
        })?;
        let stdin = child.stdin().take();
        let stdout = child.stdout().take().expect("stdout is piped");
        let stderr = child.stderr().take().expect("stderr is piped");
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        Ok(Process {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            line: Vec::new(),
            stderr_reader: tokio::spawn(keep_tail(stderr, Arc::clone(&tail))),
            stderr_tail: tail,
            stopped: false,
        })
    }
}

fn find(command: &str, cwd: &Path) -> Option<PathBuf> {
    which::which_in(command, env::var_os("PATH"), cwd).ok()
}

/// Changes when the program is updated or replaced. `None` if it is missing.
pub fn fingerprint(command: &str, cwd: &Path) -> Option<String> {
    // CLIs that update themselves often do it by moving a link.
    let path = find(command, cwd)?.canonicalize().ok()?;
    let metadata = path.metadata().ok()?;
    let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(format!(
        "{} {} {}",
        path.display(),
        metadata.len(),
        modified.as_secs()
    ))
}

/// Reads all of standard error, so the program never blocks on it, and keeps
/// the end.
async fn keep_tail(mut stderr: ChildStderr, tail: Arc<Mutex<VecDeque<u8>>>) {
    let mut chunk = [0; 4096];
    while let Ok(n @ 1..) = stderr.read(&mut chunk).await {
        let mut tail = tail.lock().unwrap();
        tail.extend(&chunk[..n]);
        let excess = tail.len().saturating_sub(STDERR_TAIL);
        tail.drain(..excess);
    }
}

/// A running program. Dropping it stops it, with everything it started.
pub struct Process {
    child: Box<dyn ChildWrapper>,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    line: Vec<u8>,
    stderr_reader: JoinHandle<()>,
    stderr_tail: Arc<Mutex<VecDeque<u8>>>,
    stopped: bool,
}

impl Process {
    /// Writes one line to standard input.
    pub async fn write_line(&mut self, line: &str) -> io::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "standard input is closed"))?;
        stdin.write_all(line.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await
    }

    /// Tells the program there is no more input.
    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// The next line of standard output, or `None` at the end. Safe to cancel:
    /// a partly read line is kept for the next call.
    pub async fn next_line(&mut self) -> io::Result<Option<String>> {
        self.stdout.read_until(b'\n', &mut self.line).await?;
        if self.line.is_empty() {
            return Ok(None);
        }
        let line = String::from_utf8_lossy(&self.line)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        self.line.clear();
        Ok(Some(line))
    }

    /// Waits for the program to end by itself, then stops anything it left
    /// running.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.close_stdin();
        let status = self.child.wait().await?;
        self.kill_tree();
        Ok(status)
    }

    /// Stops the program and everything it started.
    pub async fn stop(&mut self) -> io::Result<ExitStatus> {
        self.close_stdin();
        self.kill_tree();
        self.child.wait().await
    }

    /// The end of what the program wrote to standard error. Complete once the
    /// program has ended.
    pub async fn stderr_tail(&mut self) -> String {
        if self.stopped && !self.stderr_reader.is_finished() {
            let _ = (&mut self.stderr_reader).await;
        }
        let tail = self.stderr_tail.lock().unwrap();
        let bytes: Vec<u8> = tail.iter().copied().collect();
        String::from_utf8_lossy(&bytes).trim().to_owned()
    }

    fn kill_tree(&mut self) {
        if !self.stopped {
            self.stopped = true;
            #[cfg(unix)]
            if let Some(id) = self.child.id() {
                kill_descendants(id);
            }
            // Fails only when everything has already ended.
            let _ = self.child.start_kill();
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill_tree();
    }
}

/// A CLI may run its shell commands in process groups of their own, which
/// killing its group does not reach. Has to run while the program is alive:
/// afterwards nothing links it to its children.
#[cfg(unix)]
fn kill_descendants(id: u32) {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

    // Without a process list the process group is still killed.
    let Ok(mut system) = System::new() else {
        return;
    };
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    let mut family = vec![Pid::from_u32(id)];
    let mut next = 0;
    while let Some(&parent) = family.get(next) {
        family.extend(
            system
                .processes()
                .iter()
                .filter(|(_, process)| process.parent() == Some(parent))
                .map(|(pid, _)| *pid),
        );
        next += 1;
    }
    for pid in &family[1..] {
        if let Some(process) = system.process(*pid) {
            process.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: EnvRules = EnvRules {
        strip_prefixes: &["VENDOR_"],
        strip: &["NESTED"],
        allow: &["VENDOR_HOME"],
    };

    #[test]
    fn hides_keys_and_vendor_variables() {
        for name in ["OTHER_API_KEY", "VENDOR_TOKEN", "vendor_token", "NESTED"] {
            assert!(RULES.hides(name, &[]), "{name}");
        }
        for name in ["PATH", "HOME", "VENDOR_HOME", "MY_NESTED"] {
            assert!(!RULES.hides(name, &[]), "{name}");
        }
    }

    #[test]
    fn the_user_can_let_a_variable_through() {
        let keep = ["vendor_api_key".to_owned()];
        assert!(!RULES.hides("VENDOR_API_KEY", &keep));
        assert!(RULES.hides("OTHER_API_KEY", &keep));
    }
}
