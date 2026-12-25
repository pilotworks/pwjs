use std::process::{Command, Output};

fn pwjs(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pwjs"))
        .args(args)
        .output()
        .expect("the pwjs binary should start")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn no_arguments_prints_usage() {
    let output = pwjs(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("usage:"));
}

#[test]
fn missing_file_is_reported() {
    let output = pwjs(&["does-not-exist.js"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("cannot read does-not-exist.js"));
}

#[test]
fn runs_a_script() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/print.js");
    let output = pwjs(&[script]);
    assert_eq!(stderr(&output), "");
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout, "1 2 3\nundefined null 0.5 xin chào\n\n");
}

#[test]
fn reports_where_an_error_was_thrown() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/throws.js");
    let output = pwjs(&[script]);
    assert_eq!(output.status.code(), Some(1));
    // Output from before the error is kept.
    assert_eq!(output.stdout, b"before\n");
    let expected = "throws.js:3:10: ReferenceError: `missing` is not defined";
    assert!(stderr(&output).contains(expected), "{}", stderr(&output));
}

#[test]
fn prints_the_stack_trace_if_it_says_more() {
    let output = pwjs(&[concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/throws.js"
    )]);
    let text = stderr(&output);
    let lines: Vec<_> = text.lines().map(str::trim_start).collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(
        lines[1].starts_with("at f (") && lines[1].ends_with("throws.js:3:10)"),
        "{text}"
    );
    assert!(
        lines[2].starts_with("at ") && lines[2].ends_with("throws.js:5:1"),
        "{text}"
    );
}

#[test]
fn unknown_option_prints_usage() {
    let output = pwjs(&["--nope", "a.js"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("usage:"));
}

#[test]
fn dump_ast_prints_the_tree() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fib.js");
    let output = pwjs(&["--dump-ast", script]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "(function fib (n) { (return (? (< n 2) n (+ (call fib (- n 1)) (call fib (- n 2))))) })\n\
         (call fib 30)\n",
    );
}

#[test]
fn dump_ast_reports_the_error_position() {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/syntax_error.js"
    );
    let output = pwjs(&["--dump-ast", script]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("syntax_error.js:2:9: unexpected token"));
}

#[test]
fn dump_ast_reports_conflicting_declarations() {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/redeclaration.js"
    );
    let output = pwjs(&["--dump-ast", script]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("redeclaration.js:2:5: name is already declared"));
}

#[test]
fn dump_bytecode_prints_the_code() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fib.js");
    let output = pwjs(&["--dump-bytecode", script]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("script ("), "{stdout}");
    assert!(stdout.contains("\nfunction #0 fib (params 1"), "{stdout}");
}

#[test]
fn only_one_action_is_allowed() {
    let output = pwjs(&["--dump-ast", "--dump-bytecode", "a.js"]);
    assert_eq!(output.status.code(), Some(2));
}
