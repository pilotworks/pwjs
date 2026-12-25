//! Command-line runner for pwjs.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use pwjs_bytecode::compile_script;
use pwjs_syntax::scope::analyze_scopes;
use pwjs_syntax::{Arena, Span, parse_script};

const USAGE: &str = "\
usage: pwjs [--dump-ast | --dump-bytecode] <script.js>

  --dump-ast       print the syntax tree instead of running the script
  --dump-bytecode  print the compiled code instead of running the script";

enum Action {
    Run,
    DumpAst,
    DumpBytecode,
}

struct Args {
    action: Action,
    script: PathBuf,
}

/// Returns `None` if the arguments do not match [`USAGE`].
fn parse_args(args: impl Iterator<Item = OsString>) -> Option<Args> {
    let mut action = None;
    let mut script = None;
    for arg in args {
        let flag = match arg.to_str() {
            Some("--dump-ast") => Some(Action::DumpAst),
            Some("--dump-bytecode") => Some(Action::DumpBytecode),
            _ => None,
        };
        if flag.is_some() && action.is_none() {
            action = flag;
        } else if arg.as_encoded_bytes().starts_with(b"-") || script.is_some() {
            return None;
        } else {
            script = Some(PathBuf::from(arg));
        }
    }
    let action = action.unwrap_or(Action::Run);
    script.map(|script| Args { action, script })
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
    match args.action {
        Action::Run => pwjs::Runtime::new()
            .eval(&source)
            .map_err(|err| format!("{path}: {err}")),
        Action::DumpAst => dump(&args.script, &source, false),
        Action::DumpBytecode => dump(&args.script, &source, true),
    }
}

/// Prints the syntax tree, or the bytecode if `compile` is set.
fn dump(path: &Path, source: &str, compile: bool) -> Result<(), String> {
    let describe = |span: Span, err: &dyn Display| {
        let (line, column) = span.line_column(source);
        format!("{}:{line}:{column}: {err}", path.display())
    };
    let arena = Arena::new();
    let program = parse_script(&arena, source).map_err(|err| describe(err.span, &err))?;
    // Conflicting declarations are syntax errors too.
    let scopes = analyze_scopes(&program).map_err(|err| describe(err.span, &err))?;
    if compile {
        let code = compile_script(&program, &scopes).map_err(|err| describe(err.span, &err))?;
        print!("{code}");
    } else {
        println!("{program}");
    }
    Ok(())
}
