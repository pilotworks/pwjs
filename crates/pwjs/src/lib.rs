//! Public embedding API for the pwjs JavaScript engine.
//!
//! ```
//! let mut runtime = pwjs::Runtime::new();
//! let value = runtime.eval("let n = 20; n * 2 + 2")?;
//! assert_eq!(value, pwjs::Value::Number(42.0));
//! # Ok::<(), pwjs::Error>(())
//! ```
//!
//! The API is a minimal version until milestone M6: values are copied out of the
//! engine, and functions cannot be called from the host.

#![forbid(unsafe_code)]

use std::fmt;

use pwjs_bytecode::{CompileErrorKind, compile_script};
use pwjs_runtime::{JsBigInt, JsString, Object, Symbol, Vm};
use pwjs_syntax::scope::analyze_scopes;
use pwjs_syntax::{Arena, ParseErrorKind, Span, parse_script};

pub use pwjs_runtime::{Error, ErrorKind};

/// Owns the engine state. Belongs to a single thread.
#[derive(Default)]
pub struct Runtime {
    vm: Vm,
}

impl Runtime {
    pub fn new() -> Self {
        Self::default()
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
        self.vm
            .run_script(code, source, name)
            .map(Value::from_engine)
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

    /// Defines a global function that calls `call`. In JS it returns
    /// `undefined`.
    pub fn define_function(&mut self, name: &str, call: impl Fn(&[Value]) + 'static) {
        self.vm.define_function(name, move |args| {
            let args: Vec<_> = args.iter().copied().map(Value::from_engine).collect();
            call(&args);
            pwjs_runtime::Value::UNDEFINED
        });
    }
}

fn unsupported(feature: &str, span: Span, source: &str) -> Error {
    error(ErrorKind::Unsupported, feature.to_owned(), span, source)
}

fn error(kind: ErrorKind, message: String, span: Span, source: &str) -> Error {
    Error::new(kind, message, Some(span.line_column(source)))
}

/// A copy of a JS value.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    /// In base 10.
    BigInt(String),
    /// Lone surrogates are replaced with U+FFFD.
    String(String),
    Symbol {
        description: Option<String>,
    },
    Function {
        name: String,
    },
    /// Any other object. Its contents are not accessible yet.
    Object,
}

impl Value {
    fn from_engine(value: pwjs_runtime::Value) -> Self {
        if let Some(n) = value.as_f64() {
            Self::Number(n)
        } else if let Some(b) = value.as_bool() {
            Self::Bool(b)
        } else if value.is_undefined() {
            Self::Undefined
        } else if value.is_null() {
            Self::Null
        } else if let Some(string) = value.downcast::<JsString>() {
            Self::String(string.to_string_lossy())
        } else if let Some(bigint) = value.downcast::<JsBigInt>() {
            Self::BigInt(bigint.to_decimal())
        } else if let Some(symbol) = value.downcast::<Symbol>() {
            let description = symbol.description();
            Self::Symbol { description }
        } else {
            let object = value.downcast::<Object>();
            match object.and_then(|object| object.function_name()) {
                Some(name) => Self::Function { name },
                None => Self::Object,
            }
        }
    }
}

/// Prints strings as they are, and numbers the way JS converts them.
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Undefined => f.write_str("undefined"),
            Self::Null => f.write_str("null"),
            Self::Bool(b) => b.fmt(f),
            Self::Number(n) => f.write_str(&pwjs_runtime::number_to_string(*n)),
            Self::BigInt(digits) | Self::String(digits) => f.write_str(digits),
            Self::Symbol { description } => {
                write!(f, "Symbol({})", description.as_deref().unwrap_or_default())
            }
            Self::Function { name } if name.is_empty() => f.write_str("[function]"),
            Self::Function { name } => write!(f, "[function {name}]"),
            Self::Object => f.write_str("[object]"),
        }
    }
}
