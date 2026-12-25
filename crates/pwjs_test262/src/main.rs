//! Runs test262 and compares the results with the list of known failures. See
//! `docs/testing.md`.

#![forbid(unsafe_code)]

mod agents;
mod lists;
mod metadata;
mod report;
mod runner;
mod worker;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use lists::{KnownFailures, SkipList};
use metadata::Metadata;
use report::Report;
use runner::{Outcome, Scenario};

const USAGE: &str = "\
usage: pwjs_test262 [options] [filter...]

Runs the tests whose path contains one of the filters, or all tests.

  --root <dir>   where test262 is, `test262` by default
  --jobs <n>     how many tests to run at once
  --failures     list every failure, known ones included
  --unsupported  count what is missing in tests that need unsupported features
  --update       write the failures of this run to the list of known failures";

/// The version that the lists are for.
const REVISION: &str = include_str!("../revision.txt");

struct Args {
    root: PathBuf,
    jobs: usize,
    failures: bool,
    unsupported: bool,
    update: bool,
    filters: Vec<String>,
}

fn parse_args(args: &[String]) -> Option<Args> {
    let mut result = Args {
        root: "test262".into(),
        jobs: std::thread::available_parallelism().map_or(4, |n| n.get()),
        failures: false,
        unsupported: false,
        update: false,
        filters: Vec::new(),
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => result.root = args.next()?.into(),
            "--jobs" => result.jobs = args.next()?.parse().ok().filter(|&n| n > 0)?,
            "--failures" => result.failures = true,
            "--unsupported" => result.unsupported = true,
            "--update" => result.update = true,
            _ if arg.starts_with('-') => return None,
            _ => result.filters.push(arg.clone()),
        }
    }
    Some(result)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [mode, root] = &args[..]
        && mode == "--worker"
    {
        worker::run(Path::new(root));
        return ExitCode::SUCCESS;
    }
    let Some(args) = parse_args(&args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("pwjs_test262: {message}");
            ExitCode::from(2)
        }
    }
}

/// Returns whether all results are as expected.
fn run(args: &Args) -> Result<bool, String> {
    check_revision(&args.root)?;
    let lists = Path::new(env!("CARGO_MANIFEST_DIR"));
    let skip = SkipList::load(&lists.join("skip.txt"))?;
    let known_path = lists.join("known-failures.txt");
    let mut known = KnownFailures::load(&known_path)?;

    let mut paths = Vec::new();
    find_tests(&args.root.join("test"), &mut paths)
        .map_err(|err| format!("cannot list the tests: {err}"))?;
    paths.sort();

    let mut report = Report::default();
    let mut scenarios = Vec::new();
    for path in paths {
        let name = path
            .strip_prefix(&args.root)
            .expect("the path is below the root");
        let name = name.to_string_lossy().replace('\\', "/");
        if !args.filters.is_empty() && !args.filters.iter().any(|f| name.contains(f.as_str())) {
            continue;
        }
        let source = std::fs::read_to_string(&path)
            .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
        let metadata = Metadata::parse(&source);
        for &strict in metadata.modes() {
            let scenario = Scenario {
                path: name.clone(),
                strict,
            };
            match skip.reason(&name, &metadata) {
                Some(reason) => report.add(&scenario, Outcome::Skipped(reason)),
                None => scenarios.push(scenario),
            }
        }
    }
    for (scenario, outcome) in runner::run_all(&args.root, scenarios, args.jobs)? {
        report.add(&scenario, outcome);
    }

    report.print_summary();
    if args.unsupported {
        report.print_unsupported();
    }
    if args.failures {
        report.print_failures();
    }
    if args.update {
        known.update(&report);
        known.save(&known_path)?;
        println!("\nwrote {}", known_path.display());
        return Ok(true);
    }
    Ok(report.print_differences(&known))
}

fn check_revision(root: &Path) -> Result<(), String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output();
    let expected = REVISION.trim();
    match output {
        Ok(output) if output.status.success() => {
            let actual = String::from_utf8_lossy(&output.stdout);
            if actual.trim() != expected {
                eprintln!("warning: the lists are for test262 at {expected}");
            }
            Ok(())
        }
        _ => Err(format!(
            "no test262 at `{}`. docs/testing.md tells how to get it",
            root.display()
        )),
    }
}

/// Collects all test files. Files with `_FIXTURE` in their name are not tests, but
/// used by some.
fn find_tests(dir: &Path, paths: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            find_tests(&path, paths)?;
        } else if path.extension().is_some_and(|extension| extension == "js")
            && !path.to_string_lossy().contains("_FIXTURE")
        {
            paths.push(path);
        }
    }
    Ok(())
}
