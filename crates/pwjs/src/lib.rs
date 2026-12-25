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
use pwjs_runtime::{JsString, NativeFunction, Vm};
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
        self.vm.run_script(code, source).map(Value::from_engine)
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
    Error {
        kind,
        message,
        position: Some(span.line_column(source)),
    }
}

/// A copy of a JS value.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    /// Lone surrogates are replaced with U+FFFD.
    String(String),
    Function {
        name: String,
    },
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
        } else {
            let name = match value.downcast::<NativeFunction>() {
                Some(function) => function.name().to_owned(),
                None => {
                    let function = value.downcast::<pwjs_runtime::Function>();
                    let function = function.expect("every other value is a function");
                    function.name().to_owned()
                }
            };
            Self::Function { name }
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
            Self::String(string) => f.write_str(string),
            Self::Function { name } if name.is_empty() => f.write_str("[function]"),
            Self::Function { name } => write!(f, "[function {name}]"),
        }
    }
}
