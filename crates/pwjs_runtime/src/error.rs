use std::fmt;

/// Marks that JS code threw. The details are in the VM, which keeps every
/// `Result` small.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Throw;

/// An error that ended a script.
///
/// Errors become real JS objects in milestone M3, together with `throw` and
/// `try`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
    /// The 1-based line and column in the source of the code that threw.
    pub position: Option<(usize, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    RangeError,
    ReferenceError,
    SyntaxError,
    TypeError,
    /// Not a JS error: the script needs something that pwjs does not have yet.
    Unsupported,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            ErrorKind::RangeError => "RangeError",
            ErrorKind::ReferenceError => "ReferenceError",
            ErrorKind::SyntaxError => "SyntaxError",
            ErrorKind::TypeError => "TypeError",
            ErrorKind::Unsupported => "not supported yet",
        };
        write!(f, "{kind}: {}", self.message)
    }
}

impl std::error::Error for Error {}
