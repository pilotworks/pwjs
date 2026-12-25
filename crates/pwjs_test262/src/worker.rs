//! The child process that runs the tests.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::Path;
use std::rc::Rc;

use pwjs::{Error, ErrorKind, FileLoader, Runtime};

use crate::metadata::Metadata;
use crate::runner::Outcome;

/// What test262 expects from the host, as far as it is possible in JS.
const HOST: &str = "
var $262 = (function (evalScript, detachArrayBuffer, unsupported) {
    // Nothing else is left on the global object.
    delete globalThis.evalScript;
    delete globalThis.detachArrayBuffer;
    delete globalThis.unsupported;
    return {
        global: globalThis,
        gc: function () {},
        createRealm: unsupported,
        agent: {
            broadcast: unsupported,
            getReport: unsupported,
            monotonicNow: unsupported,
            sleep: unsupported,
            start: unsupported,
        },
        evalScript: evalScript,
        detachArrayBuffer: detachArrayBuffer,
    };
})(evalScript, detachArrayBuffer, unsupported);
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
            Ok(source) => {
                let path = FileLoader::name(&root.join(path));
                run_test(root, &mut harness, (&source, &path), mode == "strict")
            }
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
    (source, path): (&str, &str),
    strict: bool,
) -> Outcome {
    let metadata = Metadata::parse(source);
    let mut runtime = Runtime::new();
    runtime.set_module_loader(FileLoader::new());
    // Asynchronous tests report how they ended this way.
    let printed = Rc::new(RefCell::new(None));
    let sink = printed.clone();
    runtime.define_print("print", move |line| {
        sink.borrow_mut().get_or_insert_with(|| line.to_owned());
    });
    runtime.define_test_functions();
    runtime.eval(HOST).expect("the host script is valid");
    if !metadata.has_flag("raw") {
        let is_async = metadata.has_flag("async");
        let standard = ["assert.js", "sta.js"].into_iter();
        let standard = standard.chain(is_async.then_some("doneprintHandle.js"));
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
    let error = if metadata.has_flag("module") {
        runtime.eval_module(source, path).err()
    } else if strict {
        let source = format!("\"use strict\";\n{source}");
        runtime.eval_named(&source, path).err()
    } else {
        runtime.eval_named(source, path).err()
    };
    if error.is_none() && metadata.has_flag("async") {
        return match printed.borrow().as_deref() {
            Some("Test262:AsyncTestComplete") => Outcome::Passed,
            Some(line) => {
                let message = line.trim_start_matches("Test262:AsyncTestFailure:");
                match message.split_once(": ") {
                    Some((_, name)) if is_missing(name) => {
                        Outcome::Unsupported(format!("global {name}"))
                    }
                    _ => Outcome::Failed(message.to_owned()),
                }
            }
            None => Outcome::Failed("the test never called `$DONE`".to_owned()),
        };
    }
    judge(&metadata, error)
}

/// The globals of the standard that pwjs does not have yet. Remove them from here
/// once they exist.
const MISSING_GLOBALS: [&str; 4] = [
    "AsyncDisposableStack",
    "DisposableStack",
    "SuppressedError",
    "Temporal",
];

/// Whether an error message is about one of [`MISSING_GLOBALS`].
fn is_missing(message: &str) -> bool {
    let name = message.strip_prefix('`');
    let name = name.and_then(|name| name.strip_suffix("` is not defined"));
    name.is_some_and(|name| MISSING_GLOBALS.contains(&name))
}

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
