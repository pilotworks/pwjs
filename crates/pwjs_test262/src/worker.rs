//! The child process that runs the tests.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::Path;

use pwjs::{Error, ErrorKind, Runtime};

use crate::metadata::Metadata;
use crate::runner::Outcome;

/// What test262 expects from the host, as far as it is possible in JS.
const HOST: &str = "
var $262 = (function (evalScript, unsupported) {
    // Nothing else is left on the global object.
    delete globalThis.evalScript;
    delete globalThis.unsupported;
    return {
        global: globalThis,
        gc: function () {},
        createRealm: unsupported,
        evalScript: evalScript,
        detachArrayBuffer: unsupported,
    };
})(evalScript, unsupported);
";

/// Reads tests from the standard input and writes the outcomes to the standard
/// output.
pub fn run(root: &Path) {
    let mut harness = HashMap::new();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Some((mode, path)) = line.split_once(' ') else {
            return;
        };
        let outcome = match std::fs::read_to_string(root.join(path)) {
            Ok(source) => run_test(root, &mut harness, &source, mode == "strict"),
            Err(err) => Outcome::Failed(format!("cannot read the test: {err}")),
        };
        if writeln!(std::io::stdout(), "{}", outcome.to_line()).is_err() {
            return;
        }
    }
}

fn run_test(
    root: &Path,
    harness: &mut HashMap<String, String>,
    source: &str,
    strict: bool,
) -> Outcome {
    let metadata = Metadata::parse(source);
    let mut runtime = Runtime::new();
    runtime.define_print("print", |_| {});
    runtime.define_test_functions();
    runtime.eval(HOST).expect("the host script is valid");
    if !metadata.has_flag("raw") {
        let standard = ["assert.js", "sta.js"].into_iter();
        for name in standard.chain(metadata.includes.iter().map(String::as_str)) {
            let script = harness.entry(name.to_owned()).or_insert_with(|| {
                std::fs::read_to_string(root.join("harness").join(name)).unwrap_or_default()
            });
            match runtime.eval_named(script, name) {
                Ok(_) => {}
                Err(err) if err.kind == ErrorKind::Unsupported => {
                    return Outcome::Unsupported(format!("{name}: {}", err.message));
                }
                Err(err) => return Outcome::Failed(format!("{name}: {err}")),
            }
        }
    }
    let result = if strict {
        runtime.eval(&format!("\"use strict\";\n{source}"))
    } else {
        runtime.eval(source)
    };
    judge(&metadata, result.err())
}

/// The globals of the standard that pwjs does not have yet. Remove them from here
/// once they exist.
const MISSING_GLOBALS: [&str; 11] = [
    "AggregateError",
    "ArrayBuffer",
    "DataView",
    "Float64Array",
    "Int32Array",
    "Int8Array",
    "Promise",
    "Proxy",
    "Reflect",
    "RegExp",
    "Uint8Array",
];

/// Returns the name if a test ended because one of [`MISSING_GLOBALS`] is missing.
fn missing_global(err: &Error) -> Option<&'static str> {
    let name = err
        .message
        .strip_prefix('`')?
        .strip_suffix("` is not defined")?;
    MISSING_GLOBALS.into_iter().find(|missing| *missing == name)
}

fn judge(metadata: &Metadata, error: Option<Error>) -> Outcome {
    match (&metadata.negative, error) {
        (_, Some(err)) if err.kind == ErrorKind::Unsupported => Outcome::Unsupported(err.message),
        (_, Some(err)) if let Some(name) = missing_global(&err) => {
            Outcome::Unsupported(format!("global `{name}`"))
        }
        (None, None) => Outcome::Passed,
        (None, Some(err)) => Outcome::Failed(err.to_string()),
        (Some(negative), None) => {
            let (phase, kind) = (&negative.phase, &negative.kind);
            Outcome::Failed(format!("expected a {kind} in phase {phase}"))
        }
        // Errors while parsing cannot be confused with later ones, as these tests
        // throw a string if they run at all.
        (Some(negative), Some(err)) if err.name == negative.kind => Outcome::Passed,
        // `Test262Error` does not extend `Error`.
        (Some(negative), Some(err))
            if err.kind == ErrorKind::Exception && err.message.starts_with(&negative.kind) =>
        {
            Outcome::Passed
        }
        (Some(negative), Some(err)) => {
            Outcome::Failed(format!("expected a {}, got {err}", negative.kind))
        }
    }
}
