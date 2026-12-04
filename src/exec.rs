//! Bounded subprocess execution.
//!
//! Every external programme Netorare invokes — gguf-radar,
//! nvidia-smi, trainer adapters, gate commands, Apostate —
//! runs through here: separate argv (never a shell), stdout
//! and stderr drained under a byte cap, a hard deadline
//! after which the child is killed and reaped. No caller
//! hand-rolls `Command` handling.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Captured output cap per stream: enough for a verdict
/// and a diagnostic tail, never an unbounded drain.
pub const OUTPUT_CAP_BYTES: usize = 256 * 1024;

/// Poll interval while waiting on a child.
const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// The outcome of one bounded run.
pub struct Outcome {
    /// Exit code, or `None` when the child died by signal
    /// or was killed at the deadline.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Drain one stream to EOF under the byte cap. Reads run
/// on a helper thread so a child blocked on a full pipe
/// cannot deadlock the deadline loop.
fn drain(stream: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut stream = stream;
        let mut kept: Vec<u8> = Vec::new();
        let mut scratch = [0u8; 8192];
        loop {
            match stream.read(&mut scratch) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if kept.len() < OUTPUT_CAP_BYTES {
                        let take = (OUTPUT_CAP_BYTES - kept.len()).min(n);
                        kept.extend_from_slice(&scratch[..take]);
                    }
                }
            }
        }
        kept
    })
}

fn finish(
    child: &mut Child,
    out: std::thread::JoinHandle<Vec<u8>>,
    err: std::thread::JoinHandle<Vec<u8>>,
    timed_out: bool,
) -> Outcome {
    let status = child.wait().ok();
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    Outcome {
        code: if timed_out {
            None
        } else {
            status.and_then(|s| s.code())
        },
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        timed_out,
    }
}

/// Run `program` with `args` in `cwd`, waiting at most
/// `deadline`. The child's environment is inherited plus
/// the `env` pairs. Failure to spawn is an `Err` string;
/// a non-zero exit is an outcome, not an error — callers
/// own their exit-code semantics.
pub fn run_bounded(
    program: &str,
    args: &[String],
    cwd: Option<&std::path::Path>,
    env: &[(String, String)],
    deadline: Duration,
) -> Result<Outcome, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot spawn {program}: {e}"))?;
    let out = drain(child.stdout.take().ok_or("child stdout missing")?);
    let err = drain(child.stderr.take().ok_or("child stderr missing")?);
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(finish(&mut child, out, err, false)),
            Ok(None) => {
                if started.elapsed() >= deadline {
                    let _ = child.kill();
                    return Ok(finish(&mut child, out, err, true));
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(e) => return Err(format!("cannot wait on {program}: {e}")),
        }
    }
}

/// The last `max_chars` characters of a captured stream,
/// for embedding a diagnostic tail in a run record.
pub fn tail(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    text.chars().skip(count - max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_and_captures() {
        let outcome = run_bounded(
            "/bin/echo",
            &["hello".to_string()],
            None,
            &[],
            Duration::from_secs(5),
        )
        .expect("echo runs");
        assert_eq!(outcome.code, Some(0));
        assert!(outcome.stdout.contains("hello"));
        assert!(!outcome.timed_out);
    }

    #[test]
    fn deadline_kills() {
        let outcome = run_bounded(
            "/bin/sleep",
            &["30".to_string()],
            None,
            &[],
            Duration::from_millis(200),
        )
        .expect("sleep runs");
        assert!(outcome.timed_out);
        assert_eq!(outcome.code, None);
    }

    #[test]
    fn nonzero_exit_is_an_outcome() {
        let outcome =
            run_bounded("/bin/false", &[], None, &[], Duration::from_secs(5)).expect("false runs");
        assert_eq!(outcome.code, Some(1));
    }

    #[test]
    fn tail_keeps_the_end() {
        assert_eq!(tail("abcdef", 3), "def");
        assert_eq!(tail("ab", 3), "ab");
    }
}
