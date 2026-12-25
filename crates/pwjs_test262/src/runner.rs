//! Runs tests in child processes, so that a crash or endless loop only affects one
//! test.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::Duration;

/// Generous, so that a busy machine does not cause failures.
const TIMEOUT: Duration = Duration::from_secs(20);

/// A test in one of the modes it has to run in.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Scenario {
    /// The path below the root of test262.
    pub path: String,
    pub strict: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed(String),
    /// The engine said that it does not support something.
    Unsupported(String),
    /// Not run, with the reason.
    Skipped(String),
}

impl Outcome {
    /// Writes the outcome in one line, for [`Self::parse`].
    pub fn to_line(&self) -> String {
        let (kind, text) = match self {
            Self::Passed => ('P', ""),
            Self::Failed(text) => ('F', text.as_str()),
            Self::Unsupported(text) => ('U', text.as_str()),
            Self::Skipped(text) => ('S', text.as_str()),
        };
        format!("{kind}{}", text.replace(['\n', '\r'], " "))
    }

    fn parse(line: &str) -> Option<Self> {
        let text = line.get(1..)?.to_owned();
        Some(match line.as_bytes()[0] {
            b'P' => Self::Passed,
            b'F' => Self::Failed(text),
            b'U' => Self::Unsupported(text),
            b'S' => Self::Skipped(text),
            _ => return None,
        })
    }
}

/// A child process that runs one test after another.
struct Worker {
    child: Child,
    lines: Receiver<String>,
}

impl Worker {
    fn start(root: &Path) -> std::io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--worker")
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let (sender, lines) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self { child, lines })
    }

    /// Returns the outcome, or why there is none. The worker is of no use after
    /// that.
    fn run(&mut self, scenario: &Scenario) -> Result<Outcome, &'static str> {
        let mode = if scenario.strict { "strict" } else { "sloppy" };
        let stdin = self.child.stdin.as_mut().expect("stdin is piped");
        if writeln!(stdin, "{mode} {}", scenario.path).is_err() {
            return Err("crashed");
        }
        match self.lines.recv_timeout(TIMEOUT) {
            Ok(line) => Outcome::parse(&line).ok_or("printed something unexpected"),
            Err(RecvTimeoutError::Timeout) => Err("timed out"),
            Err(RecvTimeoutError::Disconnected) => Err("crashed"),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // It may be gone already.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Runs all tests and returns the outcomes, sorted by test.
pub fn run_all(
    root: &Path,
    scenarios: Vec<Scenario>,
    jobs: usize,
) -> Result<Vec<(Scenario, Outcome)>, String> {
    let queue = Mutex::new(scenarios.into_iter());
    let results = Mutex::new(Vec::new());
    let work = || -> std::io::Result<()> {
        let mut worker = Worker::start(root)?;
        loop {
            let next = queue.lock().expect("no thread panics").next();
            let Some(scenario) = next else {
                return Ok(());
            };
            let outcome = match worker.run(&scenario) {
                Ok(outcome) => outcome,
                Err(problem) => {
                    worker = Worker::start(root)?;
                    Outcome::Failed(problem.to_owned())
                }
            };
            let mut results = results.lock().expect("no thread panics");
            results.push((scenario, outcome));
        }
    };
    thread::scope(|scope| {
        let threads: Vec<_> = (0..jobs).map(|_| scope.spawn(work)).collect();
        for thread in threads {
            let result = thread.join().expect("no thread panics");
            result.map_err(|err| format!("cannot start a worker: {err}"))?;
        }
        Ok::<_, String>(())
    })?;
    let mut results = results.into_inner().expect("no thread panics");
    results.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(results)
}
