//! The bytes of `ArrayBuffer`s and of views on them, for the host.

use std::ops::Range;

use crate::buffers::{ArrayBuffer, View, buffer};
use crate::error::{ErrorKind, Throw};
use crate::host::{Context, HostObject, HostResult, HostValue};
use crate::object::{Object, ObjectKind};
use crate::value::Value;
use crate::vm::Vm;

/// Which bytes an `ArrayBuffer`, `SharedArrayBuffer`, typed array or `DataView` stands for.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct BytesInfo {
    /// The name of the class, such as `ArrayBuffer`, `DataView` or `Uint8Array`. This is what
    /// the object really is, whatever scripts did to its prototype.
    pub class: String,
    /// The buffer of a view, or the object itself.
    pub buffer: HostObject,
    /// Where a view starts in the buffer. This stays the same when the buffer is detached.
    pub offset: usize,
    /// In bytes. 0 if there are none left, see `is_detached` and `is_out_of_bounds`.
    pub length: usize,
    /// Whether the buffer lost its memory, for example to `transfer`.
    pub is_detached: bool,
    /// Whether a buffer that can change its size became too short for the view.
    pub is_out_of_bounds: bool,
    /// Whether other threads can change the bytes.
    pub is_shared: bool,
    /// Whether the bytes can never change.
    pub is_immutable: bool,
}

/// Returns the class, and the view for everything but whole buffers.
fn class_and_view(object: &Object) -> Option<(String, Option<View>)> {
    match &object.kind {
        ObjectKind::ArrayBuffer(buffer) if buffer.is_shared() => {
            Some(("SharedArrayBuffer".to_owned(), None))
        }
        ObjectKind::ArrayBuffer(_) => Some(("ArrayBuffer".to_owned(), None)),
        ObjectKind::DataView(view) => Some(("DataView".to_owned(), Some(*view))),
        ObjectKind::TypedArray(array) => {
            let class = format!("{}Array", array.kind.name());
            Some((class, Some(array.view)))
        }
        _ => None,
    }
}

impl Context<'_> {
    /// Creates an `ArrayBuffer` with these bytes. A `Vec` is not copied. Throws a
    /// `RangeError` if there are too many.
    pub fn new_array_buffer(&mut self, bytes: impl Into<Vec<u8>>) -> HostResult<HostObject> {
        let bytes = bytes.into();
        let value = self.run(|vm| vm.buffer_from(bytes))?;
        Ok(object_of(value))
    }

    /// Creates a `Uint8Array` for all of a new `ArrayBuffer` with these bytes. Scripts cannot
    /// change what this does, unlike calling the global `Uint8Array`.
    pub fn new_uint8_array(&mut self, bytes: impl Into<Vec<u8>>) -> HostResult<HostObject> {
        let bytes = bytes.into();
        let value = self.run(|vm| {
            let buffer = vm.buffer_from(bytes)?;
            let buffer = buffer.downcast().expect("just created");
            Ok(Value::from_cell(vm.byte_view(buffer)))
        })?;
        Ok(object_of(value))
    }

    /// Describes the bytes of an object. Returns `None` if it is no buffer and no view.
    pub fn bytes_info(&mut self, object: &HostObject) -> Option<BytesInfo> {
        let own = self.vm.unwrap(&object.handle).downcast::<Object>()?;
        let (class, view) = class_and_view(&own)?;
        let (buffer_object, offset, length) = match view {
            Some(view) => {
                let buffer = self.vm.host_object(Value::from_cell(view.buffer));
                (buffer, view.offset, view.byte_length())
            }
            None => (object.clone(), 0, buffer(&own)?.length()),
        };
        let memory = match &view {
            Some(view) => view.buffer(),
            None => buffer(&own)?,
        };
        let is_detached = memory.length().is_none();
        Some(BytesInfo {
            class,
            buffer: buffer_object,
            offset,
            length: length.unwrap_or(0),
            is_detached,
            is_out_of_bounds: !is_detached && length.is_none(),
            is_shared: memory.is_shared(),
            is_immutable: memory.is_immutable,
        })
    }

    /// Copies the bytes of a buffer, or those that a view shows. Throws a `TypeError` for
    /// other objects, and if the buffer is detached or too short for the view.
    pub fn read_bytes(&mut self, object: &HostObject) -> HostResult<Vec<u8>> {
        let mut bytes = Vec::new();
        self.run(|vm| {
            let object = vm.unwrap(&object.handle);
            vm.with_host_bytes(object, |memory, range| {
                bytes = memory.copy(range).expect("it is not detached");
            })?;
            Ok(Value::UNDEFINED)
        })?;
        Ok(bytes)
    }

    /// Overwrites bytes of a buffer or view, from `offset` in it. Throws a `RangeError` if
    /// there is not enough room, and otherwise fails like [`Self::read_bytes`]. Immutable
    /// buffers throw a `TypeError`.
    pub fn write_bytes(
        &mut self,
        object: &HostObject,
        offset: usize,
        bytes: &[u8],
    ) -> HostResult<()> {
        self.run(|vm| {
            let object = vm.unwrap(&object.handle);
            let result = vm.with_host_bytes(object, |memory, range| {
                if memory.is_immutable {
                    return Err(true);
                }
                let room = range.len().checked_sub(offset);
                if room.is_none_or(|room| room < bytes.len()) {
                    return Err(false);
                }
                let start = range.start + offset;
                memory.with(|all| all[start..start + bytes.len()].copy_from_slice(bytes));
                Ok(())
            })?;
            match result {
                Ok(()) => Ok(Value::UNDEFINED),
                Err(true) => Err(vm.throw_immutable()),
                Err(false) => {
                    let message = "there is not enough room for the bytes";
                    Err(vm.throw(ErrorKind::RangeError, message))
                }
            }
        })
        .map(drop)
    }
}

fn object_of(value: HostValue) -> HostObject {
    match value {
        HostValue::Object(object) => object,
        _ => unreachable!("buffers and views are objects"),
    }
}

impl Vm {
    fn buffer_from(&mut self, bytes: Vec<u8>) -> Result<Value, Throw> {
        self.buffer_with(bytes, false).map(Value::from_cell)
    }

    /// Calls `access` with the buffer and the part of it that an object stands for.
    fn with_host_bytes<R>(
        &mut self,
        object: Value,
        access: impl FnOnce(&ArrayBuffer, Range<usize>) -> R,
    ) -> Result<R, Throw> {
        let object = object.downcast::<Object>();
        let Some((object, (_, view))) =
            object.and_then(|object| Some((object, class_and_view(&object)?)))
        else {
            let message = "this needs an ArrayBuffer or a view on one";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let (memory, offset, length) = match &view {
            Some(view) => (view.buffer(), view.offset, view.byte_length()),
            None => {
                let memory = buffer(&object).expect("everything else has a view");
                (memory, 0, memory.length())
            }
        };
        match length {
            Some(length) => Ok(access(memory, offset..offset + length)),
            None => Err(self.throw_detached()),
        }
    }
}
