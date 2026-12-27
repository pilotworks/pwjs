//! Modules whose sources come later, as in a browser.

use std::cell::RefCell;
use std::rc::Rc;

use pwjs::{Context, ErrorKind, Exception, Module, ModuleKind, ModuleLoad, ModuleLoader, Runtime};

type List<T> = Rc<RefCell<Vec<T>>>;

/// Names are the specifiers. Those that start with `now` have a source at once.
struct Network(List<ModuleLoad>);

impl ModuleLoader for Network {
    fn resolve(&mut self, specifier: &str, _: &str) -> Result<String, String> {
        match specifier {
            "invalid" => Err("no such name".to_owned()),
            _ => Ok(specifier.to_owned()),
        }
    }

    fn load_later(&mut self, load: &ModuleLoad) -> bool {
        let is_later = !load.name().starts_with("now");
        if is_later {
            self.0.borrow_mut().push(load.clone());
        }
        is_later
    }

    fn load(&mut self, name: &str) -> Result<String, String> {
        Ok(format!("print('{name}'); export default '{name}';"))
    }
}

struct Page {
    runtime: Runtime,
    lines: List<String>,
    loads: List<ModuleLoad>,
}

impl Page {
    fn new() -> Self {
        let (lines, loads) = (List::default(), List::default());
        let mut runtime = Runtime::new();
        let sink = lines.clone();
        runtime.define_print("print", move |line| sink.borrow_mut().push(line.to_owned()));
        runtime.set_module_loader(Network(loads.clone()));
        Self {
            runtime,
            lines,
            loads,
        }
    }

    /// Returns what was printed since the last call.
    fn lines(&self) -> String {
        self.lines.take().join("|")
    }

    /// Returns the names of the modules that are loading.
    fn loading(&self) -> String {
        let loads = self.loads.borrow();
        let names: Vec<_> = loads.iter().map(ModuleLoad::name).collect();
        names.join(" ")
    }

    fn finish(&mut self, name: &str, source: Result<&str, &str>) {
        let mut loads = self.loads.borrow_mut();
        let index = loads.iter().position(|load| load.name() == name);
        let load = loads.remove(index.expect("it is loading"));
        drop(loads);
        let source = source.map_err(str::to_owned);
        self.runtime
            .enter(|cx| cx.finish_load(&load, source))
            .unwrap();
    }

    /// Runs a module like a `<script type="module">`.
    fn run(&mut self, source: &'static str) {
        let lines = self.lines.clone();
        let done = move |cx: &mut Context<'_>, module| run_loaded(cx, &lines, module);
        self.runtime
            .enter(|cx| cx.load_module_source(source, "page", done))
            .unwrap();
    }
}

fn run_loaded(cx: &mut Context<'_>, lines: &List<String>, module: Result<Module, Exception>) {
    let lines = lines.clone();
    let report = move |cx: &mut Context<'_>, what: &str, error: Exception| {
        let Exception::Value(error) = error else {
            panic!("{error:?}");
        };
        let error = cx.to_string(&error).unwrap();
        lines.borrow_mut().push(format!("{what}: {error}"));
    };
    match module {
        Ok(module) => cx
            .evaluate_module(&module, move |cx, result| match result {
                Ok(()) => cx.eval_script("print('done')", "").map(drop).unwrap(),
                Err(error) => report(cx, "run", error),
            })
            .unwrap(),
        Err(error) => report(cx, "load", error),
    }
}

#[test]
fn graphs_load_step_by_step() {
    let mut page = Page::new();
    page.run("import { b } from 'a'; import now from 'now'; import 'c'; print('page', b, now);");
    // Both load at the same time.
    assert_eq!(page.loading(), "a c");
    page.finish("a", Ok("export { b } from 'b'; import 'c'; print('a');"));
    assert_eq!(page.loading(), "c b");
    page.finish("c", Ok("print('c');"));
    assert_eq!(page.lines(), "");
    // It needs one that is there already.
    page.finish("b", Ok("import 'a'; export let b = 'b'; print('b');"));
    assert_eq!(page.lines(), "b|c|a|now|page b now|done");
    assert_eq!(page.loading(), "");
}

#[test]
fn nothing_blocks_for_await() {
    let mut page = Page::new();
    page.run("import 'a'; print('page');");
    page.finish(
        "a",
        Ok("print('start'); await new Promise(resolve => globalThis.go = resolve); print('end');"),
    );
    assert_eq!(page.lines(), "start");
    page.runtime.eval("go(); print('script')").unwrap();
    assert_eq!(page.lines(), "script|end|page|done");
}

#[test]
fn dynamic_imports_wait() {
    let mut page = Page::new();
    page.runtime
        .eval(
            "for (const name of ['a', 'a', 'now']) {
                import(name).then(all => print(name, all.default), e => print(name, e));
            }
            import('data', { with: { type: 'json' } }).then(all => print(all.default.x));
            print('script');",
        )
        .unwrap();
    assert_eq!(page.lines(), "script|now|now now");
    assert_eq!(page.loading(), "a data");
    assert_eq!(page.loads.borrow()[1].kind(), ModuleKind::Json);
    page.finish("data", Ok("{\"x\": 5}"));
    page.finish("a", Ok("import 'b'; export default 1;"));
    assert_eq!(page.lines(), "5");
    page.finish("b", Ok(""));
    assert_eq!(page.lines(), "a 1|a 1");
    // It is there now.
    page.runtime
        .eval("import('a').then(() => print('again'))")
        .unwrap();
    assert_eq!(page.lines(), "again");
}

#[test]
fn failures_reach_everything_that_waits() {
    let mut page = Page::new();
    page.run("import 'a'; print('never');");
    page.runtime
        .eval("import('b').catch(e => print('import', e.message))")
        .unwrap();
    page.finish("a", Ok("import 'b'; import 'c';"));
    assert_eq!(page.loading(), "b c");
    page.finish("b", Err("404"));
    assert_eq!(
        page.lines(),
        "import cannot load module \"b\": 404|load: TypeError: cannot load module \"b\": 404"
    );
    // This comes too late for the page, but others can use it.
    page.finish("c", Ok("print('c')"));
    assert_eq!(page.lines(), "");
    // The next one tries again.
    page.runtime
        .eval("import('a').then(() => print('fine'))")
        .unwrap();
    assert_eq!(page.loading(), "b");
    page.finish("b", Ok("print('b')"));
    assert_eq!(page.lines(), "b|c|fine");

    page.run("import 'broken';");
    page.finish("broken", Ok("let a b"));
    let lines = page.lines();
    assert!(lines.starts_with("load: SyntaxError"), "{lines}");
    assert!(lines.contains("(broken:1:7)"), "{lines}");
    page.run("import { x } from 'now';");
    assert!(page.lines().starts_with("load: SyntaxError"));
    page.run("import 'invalid';");
    assert!(page.lines().contains("no such name"));
    page.run("throw new RangeError('oops')");
    assert_eq!(page.lines(), "run: RangeError: oops");
    page.run("let a b");
    assert!(page.lines().starts_with("load: SyntaxError"));
    assert!(page.runtime.take_unhandled_rejections().is_empty());
}

#[test]
fn modules_of_one_page_are_separate() {
    let mut page = Page::new();
    let meta = "globalThis.metas ??= []; metas.push(import.meta);
        print(import.meta.url, metas.length, metas[0] === import.meta);";
    page.run(meta);
    page.run(meta);
    assert_eq!(page.lines(), "page 1 true|done|page 2 false|done");
    // Nobody can import them.
    page.runtime.eval("import('page')").unwrap();
    assert_eq!(page.loading(), "page");
}

#[test]
fn modules_have_names_for_the_host() {
    let mut page = Page::new();
    for _ in 0..2 {
        let lines = page.lines.clone();
        page.runtime
            .enter(|cx| cx.load_module("a", move |cx, module| run_loaded(cx, &lines, module)))
            .unwrap();
    }
    assert_eq!(page.loading(), "a");
    page.finish("a", Ok("print('a')"));
    // It only runs once.
    assert_eq!(page.lines(), "a|done|done");
}

#[test]
fn only_the_first_answer_counts() {
    let mut page = Page::new();
    page.run("import 'a';");
    let load = page.loads.borrow()[0].clone();
    // Other threads can have it in the meantime.
    let load = std::thread::spawn(move || load).join().unwrap();
    let answer = |page: &mut Page, source: &str| {
        let result = page.runtime.enter(|cx| cx.finish_load(&load, Ok(source)));
        result.unwrap();
    };
    // Another runtime does not know it.
    answer(&mut Page::new(), "print('wrong')");
    answer(&mut page, "print('first')");
    answer(&mut page, "print('second')");
    assert_eq!(page.lines(), "first|done");
}

#[test]
fn realms_load_their_own() {
    let mut page = Page::new();
    page.runtime
        .enter(|cx| {
            let global = cx.global();
            let realm = cx.new_realm()?;
            cx.set(&global, "other", realm)
        })
        .unwrap();
    page.runtime
        .eval(
            "other.print = print;
            import('a').then(all => print(all.o instanceof Object));
            other.eval(`import('a').then(all => print(all.o instanceof Object))`);",
        )
        .unwrap();
    assert_eq!(page.loading(), "a a");
    page.finish("a", Ok("export let o = {};"));
    page.finish("a", Ok("export let o = {};"));
    assert_eq!(page.lines(), "true|true");
}

#[test]
fn eval_module_does_not_wait() {
    let mut page = Page::new();
    let error = page.runtime.eval_module("import 'a'", "main").unwrap_err();
    assert_eq!(error.kind, ErrorKind::TypeError);
    assert!(error.message.contains("still loading"), "{error}");
}

/// An import that failed because of something further down has to fail again.
#[test]
fn failures_below_do_not_get_lost() {
    let mut page = Page::new();
    page.runtime
        .eval("var load = () => import('a').then(() => print('ran'), e => print(e.name)); load()")
        .unwrap();
    page.finish("a", Ok("import 'b';"));
    page.finish("b", Ok("import 'invalid'; print('b');"));
    page.runtime.eval("load()").unwrap();
    assert_eq!(page.lines(), "TypeError|TypeError");
}
