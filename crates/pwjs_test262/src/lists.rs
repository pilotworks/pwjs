//! The files that say what to expect from the tests.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

use crate::metadata::Metadata;
use crate::report::Report;
use crate::runner::Scenario;

fn read_lines(path: &Path) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let lines = text.lines().map(str::trim);
    let lines = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
    Ok(lines.map(str::to_owned).collect())
}

/// Tests that are not run at all.
pub struct SkipList {
    /// The start of a path, or the name of a feature or flag, with the reason.
    paths: Vec<(String, String)>,
    features: BTreeMap<String, String>,
    flags: BTreeMap<String, String>,
}

impl SkipList {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut list = Self {
            paths: Vec::new(),
            features: BTreeMap::new(),
            flags: BTreeMap::new(),
        };
        for line in read_lines(path)? {
            let error = || format!("invalid line in the skip list: {line}");
            let (kind, rest) = line.split_once(' ').ok_or_else(error)?;
            let (name, reason) = rest.split_once(": ").ok_or_else(error)?;
            let (name, reason) = (name.to_owned(), reason.to_owned());
            match kind {
                "path" => list.paths.push((name, reason)),
                "feature" => drop(list.features.insert(name, reason)),
                "flag" => drop(list.flags.insert(name, reason)),
                _ => return Err(error()),
            }
        }
        Ok(list)
    }

    /// Returns why to skip a test, or `None` to run it.
    pub fn reason(&self, path: &str, metadata: &Metadata) -> Option<String> {
        let by_path = self
            .paths
            .iter()
            .find(|(prefix, _)| path.starts_with(prefix));
        let by_path = by_path.map(|(_, reason)| reason);
        let by_flag = metadata.flags.iter().find_map(|flag| self.flags.get(flag));
        let mut features = metadata.features.iter();
        let by_feature = features.find_map(|feature| self.features.get(feature));
        by_path.or(by_flag).or(by_feature).cloned()
    }
}

const HEADER: &str = "\
# Tests that fail, each with the reason. `cargo run -p pwjs_test262 --release --
# --update` adds new failures as `unclassified` and removes tests that pass by now.
#
# A test that fails in one mode only has `(strict)` or `(sloppy)` after its path.
";

const UNCLASSIFIED: &str = "unclassified";

/// Tests that fail for a known reason.
#[derive(Default)]
pub struct KnownFailures {
    /// By path. The mode is `None` if the test fails in all modes it runs in.
    entries: BTreeMap<String, (Option<bool>, String)>,
}

impl KnownFailures {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut entries = BTreeMap::new();
        for line in read_lines(path)? {
            let error = || format!("invalid line in the list of known failures: {line}");
            let (test, reason) = line.split_once(": ").ok_or_else(error)?;
            let (test, mode) = if let Some(test) = test.strip_suffix(" (strict)") {
                (test, Some(true))
            } else if let Some(test) = test.strip_suffix(" (sloppy)") {
                (test, Some(false))
            } else {
                (test, None)
            };
            entries.insert(test.to_owned(), (mode, reason.to_owned()));
        }
        Ok(Self { entries })
    }

    pub fn contains(&self, scenario: &Scenario) -> bool {
        let entry = self.entries.get(&scenario.path);
        entry.is_some_and(|(mode, _)| mode.is_none_or(|strict| strict == scenario.strict))
    }

    /// Takes over the results of all tests in the report, and keeps the reasons.
    pub fn update(&mut self, report: &Report) {
        for (path, results) in report.by_path() {
            let failed = results.iter().filter(|(_, is_failure)| *is_failure);
            let failed: Vec<bool> = failed.map(|(strict, _)| *strict).collect();
            if failed.is_empty() {
                self.entries.remove(path);
                continue;
            }
            let mode = (failed.len() < results.len()).then(|| failed[0]);
            let entry = self.entries.entry(path.to_owned());
            entry.or_insert((None, UNCLASSIFIED.to_owned())).0 = mode;
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut text = HEADER.to_owned();
        for (test, (mode, reason)) in &self.entries {
            let mode = match mode {
                Some(true) => " (strict)",
                Some(false) => " (sloppy)",
                None => "",
            };
            writeln!(text, "{test}{mode}: {reason}").expect("writing to a string cannot fail");
        }
        std::fs::write(path, text).map_err(|err| format!("cannot write the list: {err}"))
    }
}
