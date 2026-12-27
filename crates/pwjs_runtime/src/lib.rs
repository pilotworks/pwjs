//! Values, objects, inline caches, the interpreter and builtins.

#![allow(
    clippy::wrong_self_convention,
    reason = "conversions are named after the spec and take the VM as `self`"
)]

mod arrays;
mod atomics;
mod base64;
mod bigints;
mod buffers;
mod builtins;
mod cells;
mod classes;
mod code;
mod collections;
mod convert;
mod coroutines;
mod dates;
mod elements;
mod error;
mod errors;
mod evals;
mod gc;
mod globals;
mod hash;
mod host;
mod host_bytes;
mod host_modules;
mod host_objects;
mod host_text;
mod ic;
mod interpreter;
#[cfg(feature = "intl")]
mod intl;
#[cfg(not(feature = "intl"))]
#[path = "no_intl.rs"]
mod intl;
mod iterator_helpers;
mod iterators;
pub mod jit;
mod json;
mod limits;
mod math;
mod modules;
mod number_format;
mod numbers;
mod object;
mod operators;
mod options;
mod promises;
mod property;
mod proxies;
mod realm;
mod reflection;
mod regexps;
mod resources;
mod rooted;
mod self_hosted;
mod shadow_realm;
mod shared;
mod slots;
mod stack;
mod strings;
mod structure;
mod symbols;
mod temporal;
mod typed_arrays;
mod uri;
pub mod value;
mod vm;
mod weak_refs;

pub use cells::{JsBigInt, JsString, Symbol};
pub use convert::number_to_string;
pub use error::{Error, ErrorKind, Throw};
pub use host::{Context, Exception, HostObject, HostSymbol, HostValue};
pub use host_bytes::BytesInfo;
pub use host_modules::HostModule;
pub use host_objects::{
    ClassBuilder, HostData, HostKey, NewTarget, PropertyFlags, Tracer, WeakObject, WellKnownSymbol,
};
pub use host_text::Utf16;
pub use limits::Interrupt;
pub use modules::{ModuleKind, ModuleLoad, ModuleLoader};
pub use object::Object;
pub use shared::SharedBuffer;
pub use value::Value;
pub use vm::Vm;
