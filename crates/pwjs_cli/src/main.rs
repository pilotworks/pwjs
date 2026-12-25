//! Command-line runner for pwjs.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
usage: pwjs [--dump-ast] <script.js>

  --dump-ast  print the syntax tree instead of running the script";

struct Args {
    dump_ast: bool,
    script: PathBuf,
}

/// Returns `None` if the arguments do not match [`USAGE`].
fn parse_args(args: impl Iterator<Item = OsString>) -> Option<Args> {
    let mut dump_ast = false;
    let mut script = None;
    for arg in args {
        if arg == "--dump-ast" {
            dump_ast = true;
        } else if arg.as_encoded_bytes().starts_with(b"-") || script.is_some() {
            return None;
        } else {
            script = Some(PathBuf::from(arg));
        }
    }
    script.map(|script| Args { dump_ast, script })
}

fn main() -> ExitCode {
    let Some(args) = parse_args(std::env::args_os().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("pwjs: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), String> {
    let path = args.script.display();
    let source = std::fs::read_to_string(&args.script)
        .map_err(|err| format!("cannot read {path}: {err}"))?;
    if args.dump_ast {
        return dump_ast(&args.script, &source);
    }
    pwjs::Runtime::new()
        .eval(&source)
        .map_err(|err| format!("{path}: {err}"))
}

fn dump_ast(path: &Path, source: &str) -> Result<(), String> {
    let arena = pwjs_syntax::Arena::new();
    let program = pwjs_syntax::parse_script(&arena, source)
        .and_then(|program| {
            // Conflicting declarations are syntax errors too.
            pwjs_syntax::scope::analyze_scopes(&program)?;
            Ok(program)
        })
        .map_err(|err| {
            let (line, column) = err.span.line_column(source);
            format!("{}:{line}:{column}: {err}", path.display())
        })?;
    println!("{program}");
    Ok(())
}
