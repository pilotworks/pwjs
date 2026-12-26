//! Modules from files and from the host.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use pwjs::{ErrorKind, FileLoader, ModuleLoader, Runtime};

/// Finds modules by their exact name.
struct Texts(HashMap<&'static str, &'static str>);

impl ModuleLoader for Texts {
    fn resolve(&mut self, specifier: &str, _: &str) -> Result<String, String> {
        Ok(specifier.to_owned())
    }

    fn load(&mut self, name: &str) -> Result<String, String> {
        let text = self.0.get(name).ok_or("there is no such module")?;
        Ok((*text).to_owned())
    }
}

/// Creates a runtime with these modules and a list of what they print.
fn runtime(modules: &[(&'static str, &'static str)]) -> (Runtime, Rc<RefCell<Vec<String>>>) {
    let lines = Rc::new(RefCell::new(Vec::new()));
    let sink = lines.clone();
    let mut runtime = Runtime::new();
    runtime.define_print("print", move |line| sink.borrow_mut().push(line.to_owned()));
    runtime.set_module_loader(Texts(modules.iter().copied().collect()));
    (runtime, lines)
}

#[track_caller]
fn assert_prints(modules: &[(&'static str, &'static str)], main: &str, expected: &[&str]) {
    let (mut runtime, lines) = runtime(modules);
    runtime.eval_module(main, "main").unwrap();
    assert_eq!(*lines.borrow(), expected);
}

#[track_caller]
fn assert_fails(modules: &[(&'static str, &'static str)], main: &str, kind: ErrorKind, text: &str) {
    let (mut runtime, lines) = runtime(modules);
    let err = runtime.eval_module(main, "main").unwrap_err();
    assert_eq!(err.kind, kind, "{err}");
    assert!(err.message.contains(text), "{err}");
    // Nothing runs before everything is linked.
    if kind == ErrorKind::SyntaxError {
        assert!(lines.borrow().is_empty());
    }
}

/// The expected output comes from Node.
#[test]
fn files() {
    let path = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/modules/main.mjs"
    ));
    let lines = Rc::new(RefCell::new(String::new()));
    let sink = lines.clone();
    let mut runtime = Runtime::new();
    runtime.define_print("print", move |line| {
        *sink.borrow_mut() += &format!("{line}\n");
    });
    runtime.set_module_loader(FileLoader::new());
    let source = include_str!("modules/main.mjs");
    let name = FileLoader::name(path);
    runtime.eval_module(source, &name).unwrap();
    assert_eq!(*lines.borrow(), include_str!("modules/expected.txt"));
}

#[test]
fn imports_are_live() {
    assert_prints(
        &[("a", "export let n = 1; export const add = () => n++;")],
        "import { n, add } from 'a'; import * as all from 'a'; add(); print(n, all.n);
         (() => { add(); print(n); })(); eval('add(); print(n)');",
        &["2 2", "3", "4"],
    );
}

#[test]
fn cycles_see_functions_but_not_variables() {
    assert_prints(
        &[
            ("a", "import { g, v } from 'b'; export function f() { return 'f' } export let w = 1; print(g(), v);"),
            ("b", "import { f, w } from 'a'; export function g() { return f() + 'g' } export let v = f();
              try { w } catch (e) { print(e.name, e.message) }"),
        ],
        "import 'a'; import 'b';",
        &["ReferenceError cannot use `w` before its declaration", "fg f"],
    );
}

#[test]
fn modules_that_wait_hold_up_only_what_needs_them() {
    assert_prints(
        &[
            (
                "slow",
                "print('slow 1'); await 0; await 0; print('slow 2'); export let v = 1;",
            ),
            ("fast", "print('fast');"),
            ("user", "import { v } from 'slow'; print('user', v);"),
        ],
        "import 'user'; import 'fast'; print('main');",
        &["slow 1", "fast", "slow 2", "user 1", "main"],
    );
}

#[test]
fn errors() {
    use ErrorKind::*;
    let modules = &[
        ("a", "print('ran'); export let a; export { a as b };"),
        ("c", "export let a;"),
        ("broken", "let a b"),
        ("throws", "throw new RangeError('no')"),
        ("json", "{ oops }"),
    ];
    assert_fails(
        modules,
        "import { x } from 'a'",
        SyntaxError,
        "does not export `x`",
    );
    assert_fails(modules, "import 'd'", TypeError, "there is no such module");
    assert_fails(modules, "import 'broken'", SyntaxError, "(broken:1:7)");
    assert_fails(modules, "import 'throws'", RangeError, "no");
    assert_fails(
        modules,
        "import j from 'json' with { type: 'json' }",
        SyntaxError,
        "",
    );
    assert_fails(
        modules,
        "import 'a' with { type: 'css' }",
        SyntaxError,
        "attribute",
    );
    assert_fails(
        modules,
        "await new Promise(() => {})",
        TypeError,
        "nothing settles",
    );
    assert_fails(modules, "import { a } from 'both'", TypeError, "both");
    let both = [
        ("a", "export let x"),
        ("c", "export let x"),
        ("both", "export * from 'a'; export * from 'c'"),
    ];
    assert_fails(
        &both,
        "import { x } from 'both'",
        SyntaxError,
        "more than one",
    );
    // The same error each time.
    assert_prints(
        modules,
        "let get = () => import('throws').catch(e => e); print(await get() === await get());",
        &["true"],
    );
}

#[test]
fn scripts_can_import() {
    let (mut runtime, lines) = runtime(&[("a", "export default 5")]);
    let source = "import('a').then(a => print(a.default)); eval(\"import('a')\").then(a => print(Object.keys(a)))";
    runtime.eval(source).unwrap();
    assert_eq!(*lines.borrow(), ["5", "default"]);
    // Without a loader.
    let mut runtime = Runtime::new();
    let source = "var name; import('a').catch(e => name = e.name); 0";
    runtime.eval(source).unwrap();
    assert_eq!(runtime.eval("name").unwrap().to_string(), "TypeError");
}

#[test]
fn modules_run_once_and_survive_gc() {
    let (mut runtime, lines) = runtime(&[(
        "a",
        "print('once'); export let list = [{ v: 1 }]; export function f() { return list[0].v }",
    )]);
    for _ in 0..3 {
        runtime
            .eval_module("import { f } from 'a'; print(f(), import.meta.url)", "main")
            .unwrap();
        runtime.collect_garbage();
    }
    assert_eq!(*lines.borrow(), ["once", "1 main", "1 main", "1 main"]);
}

/// <https://tc39.es/proposal-defer-import-eval/>
#[test]
fn deferred_modules_run_when_something_needs_them() {
    let modules = [
        (
            "a",
            "print('a'); export const x = 1; export const then = 2;",
        ),
        ("b", "print('b'); throw new RangeError('no');"),
        ("c", "print('c'); await 0; export const y = 3;"),
        ("d", "import 'c'; print('d'); export const z = 4;"),
    ];
    let main = "
        import defer * as a from 'a';
        import defer * as b from 'b';
        import defer * as d from 'd';
        print('main', a.then, a[Symbol.toStringTag]);
        print(a.x, a.x);
        for (let i = 0; i < 2; i++) try { b.x } catch (error) { print(error.message) }
        print(d.z);
        const again = await import.defer('a');
        print(again === a);
    ";
    let expected = [
        "c", // It waits, so it cannot run later.
        "main undefined Deferred Module",
        "a",
        "1 1",
        "b",
        "no",
        "no",
        "d",
        "4",
        "true",
    ];
    assert_prints(&modules, main, &expected);
}

/// <https://tc39.es/proposal-import-text/> and <https://tc39.es/proposal-import-bytes/>
#[test]
fn texts_and_bytes() {
    let main = "
        import text from 'data' with { type: 'text' };
        import bytes from 'data' with { type: 'bytes' };
        import json from 'data' with { type: 'json' };
        print(text, bytes, bytes.buffer.immutable, json.length);
    ";
    assert_prints(&[("data", "[7]")], main, &["[7] 91,55,93 true 1"]);
}

/// <https://tc39.es/proposal-source-phase-imports/>
#[test]
fn sources() {
    let modules = [("a", "print('never')")];
    let main = "import source a from 'a';";
    assert_fails(&modules, main, ErrorKind::SyntaxError, "no source object");
    let main = "import source from 'b'; print(source);";
    assert_prints(&[("b", "export default 1")], main, &["1"]);
}
