//! Public embedding API for the pwjs JavaScript engine.
//!
//! ```
//! let mut runtime = pwjs::Runtime::new();
//! let value = runtime.eval("let n = 20; n * 2 + 2")?;
//! assert_eq!(value, pwjs::Value::Number(42.0));
//! # Ok::<(), pwjs::Error>(())
//! ```
//!
//! [`Runtime::enter`] gives access to objects and functions, and host functions can take and
//! return them:
//!
//! ```
//! use pwjs::{Runtime, Value};
//!
//! let mut runtime = Runtime::new();
//! runtime.define_function("add", |_, args| match args {
//!     [Value::Number(a), Value::Number(b)] => Ok((a + b).into()),
//!     _ => Err("`add` needs two numbers".into()),
//! });
//! runtime.eval("function twice(f, x) { return f(f(x, 1), 1); }")?;
//! let result = runtime.enter(|cx| {
//!     let global = cx.global();
//!     let (Value::Function(twice), add) = (cx.get(&global, "twice")?, cx.get(&global, "add")?)
//!     else {
//!         return Err("they are functions".into());
//!     };
//!     cx.call(&twice, (), &[add, 40.into()])
//! })?;
//! assert_eq!(result, Value::Number(42.0));
//! # Ok::<(), pwjs::Error>(())
//! ```

#![forbid(unsafe_code)]

mod loader;

use pwjs_bytecode::{CompileErrorKind, compile_script};
use pwjs_runtime::Vm;
use pwjs_syntax::scope::analyze_scopes;
use pwjs_syntax::{Arena, ParseErrorKind, Span, parse_script};

pub use loader::FileLoader;
pub use pwjs_runtime::{
    BytesInfo, ClassBuilder, Context, Error, ErrorKind, Exception, HostData, HostKey as Key,
    HostModule as Module, HostObject as Object, HostSymbol as Symbol, HostValue as Value,
    Interrupt, ModuleKind, ModuleLoad, ModuleLoader, NewTarget, PropertyFlags, SharedBuffer,
    Tracer, Utf16, WeakObject, WellKnownSymbol,
};

/// Owns the engine state. Belongs to a single thread.
pub struct Runtime {
    vm: Vm,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    /// Creates a runtime that compiles busy functions to machine code, if there is a JIT for
    /// this platform. Setting the environment variable `PWJS_JIT` to 0 turns that off, and
    /// another number is how often a function has to run first. The default is 100.
    pub fn new() -> Self {
        let mut runtime = Self { vm: Vm::default() };
        let threshold = std::env::var("PWJS_JIT").ok();
        let threshold = threshold.and_then(|text| text.parse().ok());
        runtime.set_jit_threshold(threshold.unwrap_or(100));
        runtime
    }

    /// Sets how many calls and rounds of loops make a function worth compiling. 0 turns the
    /// JIT off.
    pub fn set_jit_threshold(&mut self, threshold: u32) {
        #[cfg(feature = "jit")]
        let compiler = pwjs_jit::COMPILER.filter(|_| threshold > 0);
        #[cfg(not(feature = "jit"))]
        let compiler = None;
        self.vm.set_jit_compiler(compiler, threshold);
    }

    /// Evaluates `source` as a script and returns its completion value.
    ///
    /// Global variables stay for the next script.
    pub fn eval(&mut self, source: &str) -> Result<Value, Error> {
        self.eval_named(source, "<script>")
    }

    /// Like [`Self::eval`], with a name for the script that stack traces show.
    /// Usually that is the path of the file.
    pub fn eval_named(&mut self, source: &str, name: &str) -> Result<Value, Error> {
        let arena = Arena::new();
        let syntax_error = |err: pwjs_syntax::ParseError| match err.kind {
            ParseErrorKind::Unsupported(feature) => unsupported(feature, err.span, source),
            _ => error(ErrorKind::SyntaxError, err.to_string(), err.span, source),
        };
        let program = parse_script(&arena, source).map_err(syntax_error)?;
        let scopes = analyze_scopes(&program).map_err(syntax_error)?;
        let code = compile_script(&program, &scopes).map_err(|err| match err.kind {
            CompileErrorKind::Unsupported(feature) => unsupported(feature, err.span, source),
            _ => error(ErrorKind::RangeError, err.to_string(), err.span, source),
        })?;
        let value = self.vm.run_script(code, source, name)?;
        Ok(self.vm.host_value(value))
    }

    /// Sets where modules come from. Without a loader, no module can import another one.
    pub fn set_module_loader(&mut self, loader: impl ModuleLoader + 'static) {
        self.vm.set_module_loader(loader);
    }

    /// Evaluates `source` as a module, with everything that it imports. Other modules can
    /// import it by `name`, and its own imports are relative to that.
    ///
    /// Fails if the module waits for something that does not happen, such as a source that
    /// comes later. [`Context::load_module_source`] is for programs with an event loop.
    pub fn eval_module(&mut self, source: &str, name: &str) -> Result<(), Error> {
        self.vm.run_module(source, name)
    }

    /// Returns the errors of promises that were rejected without anything handling that,
    /// since the last call.
    pub fn take_unhandled_rejections(&mut self) -> Vec<Error> {
        self.vm.take_unhandled_rejections()
    }

    /// Frees all objects that scripts can no longer reach. The runtime also does
    /// this by itself when scripts create enough new ones.
    pub fn collect_garbage(&mut self) {
        self.vm.collect_garbage();
    }

    /// Returns roughly how many bytes objects take up, garbage included.
    pub fn heap_bytes(&self) -> usize {
        self.vm.heap_bytes()
    }

    /// Returns something that stops the scripts of this runtime, from any thread:
    ///
    /// ```
    /// use std::{thread, time::Duration};
    ///
    /// let mut runtime = pwjs::Runtime::new();
    /// let interrupt = runtime.interrupt_handle();
    /// thread::spawn(move || {
    ///     thread::sleep(Duration::from_millis(50));
    ///     interrupt.interrupt();
    /// });
    /// let error = runtime.eval("while (true) {}").unwrap_err();
    /// assert_eq!(error.kind, pwjs::ErrorKind::Interrupted);
    /// ```
    ///
    /// Scripts check for that at each round of a loop and at each call. A function of the
    /// engine that takes long, such as a regular expression with much backtracking, finishes
    /// first.
    pub fn interrupt_handle(&self) -> Interrupt {
        self.vm.interrupt_handle()
    }

    /// Sets how many bytes objects may take up, see [`Self::heap_bytes`]. A script that needs
    /// more ends with [`ErrorKind::OutOfMemory`], which it cannot catch. This is not exact: a
    /// script can go over the limit until the next collection, and the memory of the engine
    /// itself does not count.
    pub fn set_memory_limit(&mut self, limit: Option<usize>) {
        self.vm.set_memory_limit(limit);
    }

    /// Sets whether `Atomics.wait` may block the thread, which it does by default. Otherwise it
    /// throws, as on the main thread of a browser.
    pub fn set_can_block(&mut self, can_block: bool) {
        self.vm.set_can_block(can_block);
    }

    /// Collects garbage before every `interval`th allocation. This is for testing
    /// the engine, and very slow. Setting the environment variable
    /// `PWJS_GC_STRESS` to a number does the same for all runtimes.
    pub fn set_gc_stress(&mut self, interval: Option<u32>) {
        self.vm.set_gc_stress(interval);
    }

    /// Defines a global function that converts its arguments to strings, joins them
    /// with spaces, and passes the result to `print`.
    pub fn define_print(&mut self, name: &str, print: impl Fn(&str) + 'static) {
        self.vm.define_print(name, print);
    }

    /// Defines functions that only test262 needs.
    #[doc(hidden)]
    pub fn define_test_functions(&mut self) {
        self.vm.define_test_functions();
    }

    /// Defines an object like `document.all`, which turns the JIT off. Only test262 needs that.
    #[doc(hidden)]
    pub fn define_html_dda(&mut self) {
        self.vm.define_html_dda();
    }

    /// Defines a global function that calls `call` with its arguments.
    pub fn define_function(
        &mut self,
        name: &str,
        call: impl Fn(&mut Context<'_>, &[Value]) -> Result<Value, Exception> + 'static,
    ) {
        self.vm.define_function(name, call);
    }

    /// Works with objects and functions, and then runs all microtasks.
    pub fn enter<T>(
        &mut self,
        f: impl FnOnce(&mut Context<'_>) -> Result<T, Exception>,
    ) -> Result<T, Error> {
        self.vm.enter(f)
    }
}

fn unsupported(feature: &str, span: Span, source: &str) -> Error {
    error(ErrorKind::Unsupported, feature.to_owned(), span, source)
}

fn error(kind: ErrorKind, message: String, span: Span, source: &str) -> Error {
    Error::new(kind, message, Some(span.line_column(source)))
}
