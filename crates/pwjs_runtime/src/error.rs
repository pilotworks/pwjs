use std::fmt;

use crate::value::Value;

/// Marks that JS code threw. What it threw is in the VM, which keeps every
/// `Result` small.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Throw;

/// What a [`Throw`] stands for.
pub(crate) enum Pending {
    /// A JS value. If it is not an error object, the position tells where it was
    /// thrown.
    Exception(Value, Option<(usize, usize)>),
    /// Something that JS code cannot catch.
    Fatal(Error),
}

/// An error that ended a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    /// The `name` property of an error object, otherwise the name of the kind.
    pub name: String,
    pub message: String,
    /// The 1-based line and column in the source of the code that threw. For an
    /// error object, where it was created.
    pub position: Option<(usize, usize)>,
    /// The `stack` property of an error object. Starts with the name and message,
    /// followed by a line for each function that was running.
    pub stack: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    Error,
    EvalError,
    RangeError,
    ReferenceError,
    SyntaxError,
    TypeError,
    URIError,
    AggregateError,
    /// The script threw a value that is not an error object. `message` is the
    /// value as a string.
    Exception,
    /// Not a JS error: the host stopped the script.
    Interrupted,
    /// Not a JS error: the script uses more memory than the host allows.
    OutOfMemory,
    /// Not a JS error: the script needs something that pwjs does not have yet.
    Unsupported,
}

impl ErrorKind {
    /// The kinds that have a JS class.
    pub(crate) const CLASSES: [Self; 7] = [
        Self::Error,
        Self::EvalError,
        Self::RangeError,
        Self::ReferenceError,
        Self::SyntaxError,
        Self::TypeError,
        Self::URIError,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Error => "Error",
            Self::EvalError => "EvalError",
            Self::RangeError => "RangeError",
            Self::ReferenceError => "ReferenceError",
            Self::SyntaxError => "SyntaxError",
            Self::TypeError => "TypeError",
            Self::URIError => "URIError",
            Self::AggregateError => "AggregateError",
            Self::Exception => "uncaught exception",
            Self::Interrupted => "interrupted",
            Self::OutOfMemory => "out of memory",
            Self::Unsupported => "not supported yet",
        }
    }
}

impl Error {
    pub fn new(
        kind: ErrorKind,
        message: impl Into<String>,
        position: Option<(usize, usize)>,
    ) -> Self {
        Self {
            kind,
            name: kind.name().to_owned(),
            message: message.into(),
            position,
            stack: None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.name.as_str(), self.message.as_str()) {
            (name, "") => f.write_str(name),
            ("", message) => f.write_str(message),
            (name, message) => write!(f, "{name}: {message}"),
        }
    }
}

impl std::error::Error for Error {}
