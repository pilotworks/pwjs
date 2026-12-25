//! Command-line runner for pwjs.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: pwjs <script.js>";

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let (Some(path), None) = (args.next().map(PathBuf::from), args.next()) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };

    let source = match std::fs::read_to_string(&path) {
        Ok(source) => source,
        Err(err) => {
            eprintln!("pwjs: cannot read {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
    };

    match pwjs::Runtime::new().eval(&source) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("pwjs: {}: {err}", path.display());
            ExitCode::FAILURE
        }
    }
}
