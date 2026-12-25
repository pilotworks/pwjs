//! Collects and prints the results.

use std::collections::BTreeMap;

use crate::lists::KnownFailures;
use crate::runner::{Outcome, Scenario};

#[derive(Default)]
pub struct Report {
    outcomes: BTreeMap<Scenario, Outcome>,
}

#[derive(Default, Clone, Copy)]
struct Counts {
    passed: usize,
    failed: usize,
    unsupported: usize,
    skipped: usize,
}

impl Counts {
    fn add(&mut self, outcome: &Outcome) {
        *match outcome {
            Outcome::Passed => &mut self.passed,
            Outcome::Failed(_) => &mut self.failed,
            Outcome::Unsupported(_) => &mut self.unsupported,
            Outcome::Skipped(_) => &mut self.skipped,
        } += 1;
    }

    fn print(&self, name: &str) {
        let Self {
            passed,
            failed,
            unsupported,
            skipped,
        } = self;
        // Skipped tests count, so that skipping does not improve the number.
        let total = passed + failed + unsupported + skipped;
        let percent = *passed as f64 * 100.0 / total.max(1) as f64;
        println!(
            "{name:<28} {total:>7} {passed:>7} {failed:>7} {unsupported:>12} {skipped:>8} {percent:>6.1}%"
        );
    }
}

impl Report {
    pub fn add(&mut self, scenario: &Scenario, outcome: Outcome) {
        self.outcomes.insert(scenario.clone(), outcome);
    }

    /// Returns each test with its modes and whether it failed in them, as far as it
    /// was run.
    pub fn by_path(&self) -> BTreeMap<&str, Vec<(bool, bool)>> {
        let mut tests: BTreeMap<&str, Vec<(bool, bool)>> = BTreeMap::new();
        for (scenario, outcome) in &self.outcomes {
            let is_failure = matches!(outcome, Outcome::Failed(_));
            let results = tests.entry(&scenario.path).or_default();
            results.push((scenario.strict, is_failure));
        }
        tests
    }

    pub fn print_summary(&self) {
        let mut groups: BTreeMap<String, Counts> = BTreeMap::new();
        let mut all = Counts::default();
        for (scenario, outcome) in &self.outcomes {
            let mut parts = scenario.path.split('/').skip(1);
            let top = parts.next().unwrap_or("");
            // These two have many tests each, so they are shown in more detail.
            let group = match parts.next() {
                Some(next) if top == "language" && !next.ends_with(".js") => {
                    format!("{top}/{next}")
                }
                _ => top.to_owned(),
            };
            groups.entry(group).or_default().add(outcome);
            all.add(outcome);
        }
        println!(
            "{:<28} {:>7} {:>7} {:>7} {:>12} {:>8} {:>7}",
            "", "total", "passed", "failed", "unsupported", "skipped", "passed"
        );
        for (name, counts) in groups {
            counts.print(&name);
        }
        all.print("all");
    }

    pub fn print_unsupported(&self) {
        let mut features: BTreeMap<&str, usize> = BTreeMap::new();
        for outcome in self.outcomes.values() {
            if let Outcome::Unsupported(feature) = outcome {
                *features.entry(feature).or_default() += 1;
            }
        }
        let mut features: Vec<_> = features.into_iter().collect();
        features.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        println!("\nunsupported features:");
        for (feature, count) in features {
            println!("{count:>7} {feature}");
        }
    }

    pub fn print_failures(&self) {
        println!("\nfailures:");
        for (scenario, outcome) in &self.outcomes {
            if let Outcome::Failed(message) = outcome {
                print_scenario(scenario, message);
            }
        }
    }

    /// Prints the results that differ from the list. Returns whether there are none.
    pub fn print_differences(&self, known: &KnownFailures) -> bool {
        let mut is_expected = true;
        for (scenario, outcome) in &self.outcomes {
            let problem = match outcome {
                Outcome::Failed(message) if !known.contains(scenario) => {
                    format!("new failure: {message}")
                }
                // Also for tests that are not run anymore, to keep the list clean.
                Outcome::Passed | Outcome::Unsupported(_) | Outcome::Skipped(_)
                    if known.contains(scenario) =>
                {
                    "does not fail anymore, remove it from the list".to_owned()
                }
                _ => continue,
            };
            if is_expected {
                println!("\ndifferences to the known failures:");
            }
            is_expected = false;
            print_scenario(scenario, &problem);
        }
        is_expected
    }
}

fn print_scenario(scenario: &Scenario, message: &str) {
    let mode = if scenario.strict { "strict" } else { "sloppy" };
    println!("{} ({mode}): {message}", scenario.path);
}
