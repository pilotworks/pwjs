//! `ArrayBuffer`, `SharedArrayBuffer` and `DataView`:
//! <https://tc39.es/ecma262/#sec-structured-data>

use std::cell::RefCell;
use std::ops::Range;
use std::sync::Arc;

use pwjs_gc::Gc;

use crate::builtins::{Builtin, Result, arg};
use crate::convert::{f64_to_int32, to_boolean};
use crate::error::ErrorKind;
use crate::object::{NativeCall, Object, ObjectKind};
use crate::shared::SharedMemory;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// More would not fit the indices of a `Uint8Array`, which end below 2^32.
const MAX_BYTES: u64 = 0xffff_fffe;

/// An `ArrayBuffer` or `SharedArrayBuffer`.
pub(crate) struct ArrayBuffer {
    contents: Contents,
    /// Set if the buffer can be resized.
    pub max_length: Option<usize>,
    /// Whether the bytes never change. Then the buffer cannot be detached either.
    /// <https://tc39.es/proposal-immutable-arraybuffer/>
    pub is_immutable: bool,
}

enum Contents {
    /// `None` once the buffer is detached.
    Own(RefCell<Option<Vec<u8>>>),
    Shared(Arc<SharedMemory>),
}

impl ArrayBuffer {
    fn new(length: usize, max_length: Option<usize>) -> Self {
        Self {
            contents: Contents::Own(RefCell::new(Some(vec![0; length]))),
            max_length,
            is_immutable: false,
        }
    }

    pub fn shared(&self) -> Option<&Arc<SharedMemory>> {
        match &self.contents {
            Contents::Own(_) => None,
            Contents::Shared(memory) => Some(memory),
        }
    }

    pub fn is_shared(&self) -> bool {
        self.shared().is_some()
    }

    /// Returns `None` if the buffer is detached.
    pub fn length(&self) -> Option<usize> {
        match &self.contents {
            Contents::Own(bytes) => bytes.borrow().as_ref().map(Vec::len),
            Contents::Shared(memory) => Some(memory.length()),
        }
    }

    /// Reads or changes the bytes. Returns `None` if the buffer is detached. `access` must
    /// not use another buffer, as two threads could end up waiting for each other.
    pub fn with<R>(&self, access: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
        match &self.contents {
            Contents::Own(bytes) => bytes.borrow_mut().as_deref_mut().map(access),
            Contents::Shared(memory) => Some(memory.with(access)),
        }
    }

    /// Copies a part that is in the buffer.
    pub fn copy(&self, range: Range<usize>) -> Option<Vec<u8>> {
        self.with(|bytes| bytes[range].to_vec())
    }

    /// Detaches the buffer. Shared ones stay as they are.
    fn take(&self) -> Option<Vec<u8>> {
        match &self.contents {
            Contents::Own(bytes) => bytes.take(),
            Contents::Shared(_) => None,
        }
    }
}

/// Returns the buffer in an object of the kind that has one.
pub(crate) fn buffer(object: &Object) -> Option<&ArrayBuffer> {
    match &object.kind {
        ObjectKind::ArrayBuffer(buffer) => Some(buffer),
        _ => None,
    }
}

/// The part of a buffer that a typed array or `DataView` shows.
#[derive(Clone, Copy)]
pub(crate) struct View {
    pub buffer: Gc<Object>,
    pub offset: usize,
    /// In bytes. `None` if the view ends where the buffer does.
    pub length: Option<usize>,
}

impl View {
    pub fn buffer(&self) -> &ArrayBuffer {
        buffer(&self.buffer).expect("only views of buffers are created")
    }

    /// Returns `None` if the view is not within the buffer any more.
    pub fn byte_length(&self) -> Option<usize> {
        let rest = self.buffer().length()?.checked_sub(self.offset)?;
        match self.length {
            Some(length) => (length <= rest).then_some(length),
            None => Some(rest),
        }
    }

    /// Whether the length stays the same as long as the view is valid.
    pub fn is_fixed(&self) -> bool {
        let buffer = self.buffer();
        self.length.is_some() && (buffer.max_length.is_none() || buffer.is_shared())
    }
}

/// <https://tc39.es/ecma262/#table-the-typedarray-constructors>
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElementKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    BigInt64,
    BigUint64,
    Float16,
    Float32,
    Float64,
}

/// An element between its bytes and a [`Value`].
#[derive(Clone, Copy)]
pub(crate) enum Raw {
    Number(f64),
    /// These become BigInts.
    Signed(i64),
    Unsigned(u64),
}

impl ElementKind {
    pub const ALL: [Self; 12] = [
        Self::Int8,
        Self::Uint8,
        Self::Uint8Clamped,
        Self::Int16,
        Self::Uint16,
        Self::Int32,
        Self::Uint32,
        Self::BigInt64,
        Self::BigUint64,
        Self::Float16,
        Self::Float32,
        Self::Float64,
    ];

    pub fn size(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::BigInt64 | Self::BigUint64 | Self::Float64 => 8,
        }
    }

    pub fn is_bigint(self) -> bool {
        matches!(self, Self::BigInt64 | Self::BigUint64)
    }

    /// Returns the name in `Int8Array` or `getInt8`.
    pub fn name(self) -> String {
        format!("{self:?}")
    }

    /// Reads the element at the start of `bytes`, which are in little-endian order.
    pub fn read(self, bytes: &[u8]) -> Raw {
        macro_rules! from {
            ($type:ty) => {{
                let (bytes, _) = bytes.split_first_chunk().expect("the caller checked");
                <$type>::from_le_bytes(*bytes)
            }};
        }
        Raw::Number(match self {
            Self::Int8 => f64::from(from!(i8)),
            Self::Uint8 | Self::Uint8Clamped => f64::from(from!(u8)),
            Self::Int16 => f64::from(from!(i16)),
            Self::Uint16 => f64::from(from!(u16)),
            Self::Int32 => f64::from(from!(i32)),
            Self::Uint32 => f64::from(from!(u32)),
            Self::BigInt64 => return Raw::Signed(from!(i64)),
            Self::BigUint64 => return Raw::Unsigned(from!(u64)),
            Self::Float16 => f16_to_f64(from!(u16)),
            Self::Float32 => f64::from(from!(f32)),
            Self::Float64 => from!(f64),
        })
    }

    /// Converts to the bytes of an element, of which only the first [`Self::size`] count.
    pub fn to_bytes(self, raw: Raw) -> [u8; 8] {
        let bits = match raw {
            Raw::Signed(n) => n as u64,
            Raw::Unsigned(n) => n,
            Raw::Number(n) => match self {
                Self::Uint8Clamped => n.clamp(0.0, 255.0).round_ties_even() as u64,
                Self::Float16 => u64::from(f64_to_f16(n)),
                Self::Float32 => u64::from((n as f32).to_bits()),
                Self::Float64 => n.to_bits(),
                // The bytes beyond the element are cut off, which is what the modulo does.
                _ => f64_to_int32(n) as u64,
            },
        };
        bits.to_le_bytes()
    }
}

fn f16_to_f64(bits: u16) -> f64 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from(bits >> 10 & 0x1f);
    let fraction = f64::from(bits & 0x3ff);
    sign * match exponent {
        0 => fraction * 2f64.powi(-24),
        0x1f if fraction == 0.0 => f64::INFINITY,
        0x1f => f64::NAN,
        _ => (1024.0 + fraction) * 2f64.powi(exponent - 25),
    }
}

/// Rounds to the nearest number with 16 bits, and to the even one of two.
pub(crate) fn f64_to_f16(n: f64) -> u16 {
    let sign = if n.is_sign_negative() { 0x8000 } else { 0 };
    let n = n.abs();
    if n.is_nan() {
        return 0x7e00;
    }
    if n >= 65520.0 {
        return sign | 0x7c00;
    }
    let smallest_normal = 2f64.powi(-14);
    if n < smallest_normal {
        // If this rounds up to 1024, that is the first normal number.
        return sign | (n * 2f64.powi(24)).round_ties_even() as u16;
    }
    let exponent = (n.to_bits() >> 52) as i32 - 1023;
    let fraction = (n * 2f64.powi(10 - exponent)).round_ties_even() as u16;
    // Rounding up to 2048 carries over to the exponent.
    sign | ((((exponent + 15) as u16) << 10) + (fraction - 1024))
}

/// <https://tc39.es/ecma262/#sec-math.f16round>
pub(crate) fn f16_round(n: f64) -> f64 {
    f16_to_f64(f64_to_f16(n))
}

impl Vm {
    pub(crate) fn raw_to_value(&mut self, raw: Raw) -> Value {
        match raw {
            Raw::Number(n) => Value::from_f64(n),
            Raw::Signed(n) => self.new_bigint(n.into()).expect("64 bits are allowed"),
            Raw::Unsigned(n) => self.new_bigint(n.into()).expect("64 bits are allowed"),
        }
    }

    /// Converts a value to a number or BigInt, whichever these elements are.
    pub(crate) fn to_raw(&mut self, kind: ElementKind, value: Value) -> Result<Raw> {
        if !kind.is_bigint() {
            return self.to_number(value).map(Raw::Number);
        }
        let bigint = self.to_bigint(value)?;
        let low = bigint.0.iter_u64_digits().next().unwrap_or(0);
        let is_negative = bigint.0.sign() == num_bigint::Sign::Minus;
        Ok(Raw::Unsigned(if is_negative {
            low.wrapping_neg()
        } else {
            low
        }))
    }

    /// Creates a buffer filled with zeros.
    /// <https://tc39.es/ecma262/#sec-allocatearraybuffer>
    pub(crate) fn new_buffer(
        &mut self,
        prototype: Gc<Object>,
        length: u64,
        max_length: Option<u64>,
        is_shared: bool,
    ) -> Result<Gc<Object>> {
        if length.max(max_length.unwrap_or(0)) > MAX_BYTES {
            return Err(self.throw(ErrorKind::RangeError, "the buffer is too big"));
        }
        self.check_memory(length as usize)?;
        let (length, max_length) = (length as usize, max_length.map(|max| max as usize));
        let buffer = if is_shared {
            let memory = SharedMemory::new(length, max_length);
            return Ok(self.shared_buffer(prototype, memory));
        } else {
            ArrayBuffer::new(length, max_length)
        };
        // The bytes count, see `Object::storage_bytes`.
        let structure = self.root_structure(Some(prototype));
        Ok(self.alloc(Object::new(
            structure,
            ObjectKind::ArrayBuffer(Box::new(buffer)),
        )))
    }

    /// Creates an object for memory that can belong to other runtimes, too.
    pub(crate) fn shared_buffer(
        &mut self,
        prototype: Gc<Object>,
        memory: Arc<SharedMemory>,
    ) -> Gc<Object> {
        self.attachments
            .retain(|attachment| !attachment.is_unused());
        if !self.attachments.iter().any(|other| other.is_for(&memory)) {
            self.attachments.push(memory.attach());
        }
        let buffer = ArrayBuffer {
            max_length: memory.max_length,
            contents: Contents::Shared(memory),
            is_immutable: false,
        };
        let structure = self.root_structure(Some(prototype));
        let kind = ObjectKind::ArrayBuffer(Box::new(buffer));
        self.alloc(Object::new(structure, kind))
    }

    #[cold]
    pub(crate) fn throw_detached(&mut self) -> crate::error::Throw {
        let message = "the buffer is detached, or too short by now";
        self.throw(ErrorKind::TypeError, message)
    }

    /// Detaches a buffer, for tests.
    pub(crate) fn detach_buffer(&mut self, value: Value) -> Result<()> {
        let object = this_buffer(self, value, false)?;
        let buffer = buffer(&object).expect("just checked");
        if buffer.is_immutable {
            return Err(self.throw_immutable());
        }
        buffer.take();
        Ok(())
    }

    #[cold]
    pub(crate) fn throw_immutable(&mut self) -> crate::error::Throw {
        self.throw(ErrorKind::TypeError, "the buffer is immutable")
    }

    /// Creates an immutable buffer.
    /// <https://tc39.es/proposal-immutable-arraybuffer/#sec-allocateimmutablearraybuffer>
    pub(crate) fn new_immutable_buffer(&mut self, bytes: Vec<u8>) -> Result<Gc<Object>> {
        self.buffer_with(bytes, true)
    }

    /// Creates a buffer for memory that exists already.
    pub(crate) fn buffer_with(&mut self, bytes: Vec<u8>, is_immutable: bool) -> Result<Gc<Object>> {
        if bytes.len() as u64 > MAX_BYTES {
            return Err(self.throw(ErrorKind::RangeError, "the buffer is too big"));
        }
        self.check_memory(bytes.len())?;
        let buffer = ArrayBuffer {
            contents: Contents::Own(RefCell::new(Some(bytes))),
            max_length: None,
            is_immutable,
        };
        let structure = self.root_structure(Some(self.proto(Proto::ArrayBuffer)));
        let kind = ObjectKind::ArrayBuffer(Box::new(buffer));
        Ok(self.alloc(Object::new(structure, kind)))
    }

    pub(crate) fn install_buffers(&mut self) {
        let prototype = self.proto(Proto::ArrayBuffer);
        let methods: [(&str, u32, Builtin); 6] = [
            ("resize", 1, |vm, this, args| resize(vm, this, args, false)),
            ("slice", 2, |vm, this, args| slice(vm, this, args, false)),
            ("sliceToImmutable", 2, slice_to_immutable),
            ("transfer", 0, |vm, this, args| {
                transfer(vm, this, args, Transfer::Same)
            }),
            ("transferToFixedLength", 0, |vm, this, args| {
                transfer(vm, this, args, Transfer::Fixed)
            }),
            ("transferToImmutable", 0, |vm, this, args| {
                transfer(vm, this, args, Transfer::Immutable)
            }),
        ];
        self.define_methods(prototype, &methods);
        self.define_getters(
            prototype,
            &[
                ("byteLength", |vm, this, _| byte_length(vm, this, false)),
                ("detached", |vm, this, _| {
                    let object = this_buffer(vm, this, false)?;
                    let buffer = buffer(&object).expect("just checked");
                    Ok(Value::from_bool(buffer.length().is_none()))
                }),
                ("immutable", |vm, this, _| {
                    let object = this_buffer(vm, this, false)?;
                    let buffer = buffer(&object).expect("just checked");
                    Ok(Value::from_bool(buffer.is_immutable))
                }),
                ("maxByteLength", |vm, this, _| {
                    max_byte_length(vm, this, false)
                }),
                ("resizable", |vm, this, _| is_resizable(vm, this, false)),
            ],
        );
        self.define_tag(prototype, "ArrayBuffer");
        let construct: NativeCall =
            Box::new(|vm, this, args| buffer_constructor(vm, this, args, false));
        let class = self.define_class("ArrayBuffer", 1, construct, prototype);
        self.realm.buffer_classes[0] = Value::from_cell(class);
        self.define_species(class);
        self.define_methods(class, &[("isView", 1, is_view)]);

        let prototype = self.proto(Proto::SharedArrayBuffer);
        let methods: [(&str, u32, Builtin); 2] = [
            ("grow", 1, |vm, this, args| resize(vm, this, args, true)),
            ("slice", 2, |vm, this, args| slice(vm, this, args, true)),
        ];
        self.define_methods(prototype, &methods);
        self.define_getters(
            prototype,
            &[
                ("byteLength", |vm, this, _| byte_length(vm, this, true)),
                ("growable", |vm, this, _| is_resizable(vm, this, true)),
                ("maxByteLength", |vm, this, _| {
                    max_byte_length(vm, this, true)
                }),
            ],
        );
        self.define_tag(prototype, "SharedArrayBuffer");
        let construct: NativeCall =
            Box::new(|vm, this, args| buffer_constructor(vm, this, args, true));
        let class = self.define_class("SharedArrayBuffer", 1, construct, prototype);
        self.realm.buffer_classes[1] = Value::from_cell(class);
        self.define_species(class);

        let prototype = self.proto(Proto::DataView);
        for kind in ElementKind::ALL {
            if kind == ElementKind::Uint8Clamped {
                continue;
            }
            let access: [(&str, u32, NativeCall); 2] = [
                (
                    "get",
                    1,
                    Box::new(move |vm, this, args| view_get(vm, this, args, kind)),
                ),
                (
                    "set",
                    2,
                    Box::new(move |vm, this, args| view_set(vm, this, args, kind)),
                ),
            ];
            for (prefix, length, call) in access {
                self.define_native(prototype, &format!("{prefix}{}", kind.name()), length, call);
            }
        }
        self.define_getters(
            prototype,
            &[
                ("buffer", |vm, this, _| {
                    let view = this_view(vm, this)?;
                    Ok(Value::from_cell(view.buffer))
                }),
                ("byteLength", |vm, this, _| {
                    let view = this_view(vm, this)?;
                    let length = view.byte_length().unwrap_or(0);
                    Ok(Value::from_f64(length as f64))
                }),
                ("byteOffset", |vm, this, _| {
                    let view = this_view(vm, this)?;
                    let offset = view.byte_length().map_or(0, |_| view.offset);
                    Ok(Value::from_f64(offset as f64))
                }),
            ],
        );
        self.define_tag(prototype, "DataView");
        self.define_class("DataView", 1, Box::new(view_constructor), prototype);
    }
}

// Buffers

fn this_buffer(vm: &mut Vm, this: Value, is_shared: bool) -> Result<Gc<Object>> {
    let object = this.downcast::<Object>();
    let fits = |object: &Gc<Object>| buffer(object).is_some_and(|b| b.is_shared() == is_shared);
    object.filter(fits).ok_or_else(|| {
        let name = class_name(is_shared);
        let message = format!("this method needs an {name}");
        vm.throw(ErrorKind::TypeError, message)
    })
}

fn class_name(is_shared: bool) -> &'static str {
    if is_shared {
        "SharedArrayBuffer"
    } else {
        "ArrayBuffer"
    }
}

fn class_proto(is_shared: bool) -> Proto {
    if is_shared {
        Proto::SharedArrayBuffer
    } else {
        Proto::ArrayBuffer
    }
}

/// <https://tc39.es/ecma262/#sec-arraybuffer-length>
fn buffer_constructor(vm: &mut Vm, this: Value, args: &[Value], is_shared: bool) -> Result {
    let new_target = vm.take_new_target(this);
    if !this.is_empty() {
        let message = format!("`{}` needs `new`", class_name(is_shared));
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let length = vm.to_index(arg(args, 0))?;
    let mut max_length = None;
    if arg(args, 1).downcast::<Object>().is_some() {
        let key = vm.key_from_str("maxByteLength");
        let max = vm.get_value(arg(args, 1), key)?;
        if !max.is_undefined() {
            max_length = Some(vm.to_index(max)?);
        }
    }
    if max_length.is_some_and(|max| length > max) {
        let message = "the length is bigger than `maxByteLength`";
        return Err(vm.throw(ErrorKind::RangeError, message));
    }
    let prototype = vm.prototype_for(new_target, vm.proto(class_proto(is_shared)))?;
    vm.new_buffer(prototype, length, max_length, is_shared)
        .map(Value::from_cell)
}

/// <https://tc39.es/ecma262/#sec-arraybuffer.isview>
fn is_view(_: &mut Vm, _: Value, args: &[Value]) -> Result {
    let object = arg(args, 0).downcast::<Object>();
    let is_view = object.is_some_and(|object| {
        matches!(
            object.kind,
            ObjectKind::TypedArray(_) | ObjectKind::DataView(_)
        )
    });
    Ok(Value::from_bool(is_view))
}

fn byte_length(vm: &mut Vm, this: Value, is_shared: bool) -> Result {
    let object = this_buffer(vm, this, is_shared)?;
    let length = buffer(&object).and_then(ArrayBuffer::length);
    Ok(Value::from_f64(length.unwrap_or(0) as f64))
}

fn max_byte_length(vm: &mut Vm, this: Value, is_shared: bool) -> Result {
    let object = this_buffer(vm, this, is_shared)?;
    let buffer = buffer(&object).expect("just checked");
    let length = buffer.length();
    let max = length.map(|length| buffer.max_length.unwrap_or(length));
    Ok(Value::from_f64(max.unwrap_or(0) as f64))
}

fn is_resizable(vm: &mut Vm, this: Value, is_shared: bool) -> Result {
    let object = this_buffer(vm, this, is_shared)?;
    let max = buffer(&object).and_then(|buffer| buffer.max_length);
    Ok(Value::from_bool(max.is_some()))
}

/// <https://tc39.es/ecma262/#sec-arraybuffer.prototype.resize>
fn resize(vm: &mut Vm, this: Value, args: &[Value], is_shared: bool) -> Result {
    let object = this_buffer(vm, this, is_shared)?;
    let buffer = buffer(&object).expect("just checked");
    let Some(max_length) = buffer.max_length else {
        let message = "the length of this buffer is fixed";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let new = vm.to_index(arg(args, 0))?;
    let Some(old) = buffer.length() else {
        return Err(vm.throw_detached());
    };
    if new > max_length as u64 || (is_shared && new < old as u64) {
        return Err(vm.throw(ErrorKind::RangeError, "invalid length for the buffer"));
    }
    let new = new as usize;
    let more = match &buffer.contents {
        Contents::Own(bytes) => {
            if let Some(bytes) = &mut *bytes.borrow_mut() {
                bytes.resize(new, 0);
            }
            new.saturating_sub(old)
        }
        // Another thread can have been faster.
        Contents::Shared(memory) => match memory.grow(new) {
            Some(more) => more,
            None => {
                let message = "invalid length for the buffer";
                return Err(vm.throw(ErrorKind::RangeError, message));
            }
        },
    };
    vm.heap.add_bytes(more);
    Ok(Value::UNDEFINED)
}

/// <https://tc39.es/ecma262/#sec-arraybuffer.prototype.slice>
fn slice(vm: &mut Vm, this: Value, args: &[Value], is_shared: bool) -> Result {
    let object = this_buffer(vm, this, is_shared)?;
    let source = buffer(&object).expect("just checked");
    let Some(length) = source.length() else {
        return Err(vm.throw_detached());
    };
    let length = length as u64;
    let start = vm.to_position(arg(args, 0), length, 0)?;
    let end = vm.to_position(arg(args, 1), length, length)?;
    let count = end.saturating_sub(start);
    let default = vm.realm.buffer_classes[usize::from(is_shared)];
    let class = vm.species_constructor(object, default)?;
    let result = vm.construct(class, &[Value::from_f64(count as f64)])?;
    let new = this_buffer(vm, result, is_shared)?;
    let target = buffer(&new).expect("just checked");
    let Some(new_length) = target.length() else {
        return Err(vm.throw_detached());
    };
    if target.is_immutable {
        return Err(vm.throw_immutable());
    }
    if new == object || (new_length as u64) < count {
        let message = "the new buffer is the same one or too short";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let part = source.with(|source| {
        // It may be shorter by now.
        let end = source.len().min((start + count) as usize);
        source.get(start as usize..end).map(<[u8]>::to_vec)
    });
    let Some(part) = part else {
        return Err(vm.throw_detached());
    };
    if let Some(part) = part {
        target.with(|target| target[..part.len()].copy_from_slice(&part));
    }
    Ok(result)
}

/// <https://tc39.es/proposal-immutable-arraybuffer/#sec-arraybuffer.prototype.slicetoimmutable>
fn slice_to_immutable(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = this_buffer(vm, this, false)?;
    let source = buffer(&object).expect("just checked");
    let Some(length) = source.length() else {
        return Err(vm.throw_detached());
    };
    let length = length as u64;
    let start = vm.to_position(arg(args, 0), length, 0)?;
    let end = vm.to_position(arg(args, 1), length, length)?;
    let part = source.with(|bytes| {
        let range = start as usize..end.max(start) as usize;
        // It may be shorter by now.
        let is_there = end <= bytes.len() as u64;
        is_there.then(|| bytes.get(range).unwrap_or(&[]).to_vec())
    });
    match part {
        None => Err(vm.throw_detached()),
        Some(None) => {
            let message = "the buffer has become too short";
            Err(vm.throw(ErrorKind::RangeError, message))
        }
        Some(Some(bytes)) => vm.new_immutable_buffer(bytes).map(Value::from_cell),
    }
}

/// What kind of buffer the new one is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Transfer {
    Same,
    Fixed,
    Immutable,
}

/// <https://tc39.es/ecma262/#sec-arraybuffercopyanddetach>
fn transfer(vm: &mut Vm, this: Value, args: &[Value], kind: Transfer) -> Result {
    let object = this_buffer(vm, this, false)?;
    let source = buffer(&object).expect("just checked");
    let length = match arg(args, 0) {
        length if length.is_undefined() => source.length().unwrap_or(0) as u64,
        length => vm.to_index(length)?,
    };
    if source.length().is_none() {
        return Err(vm.throw_detached());
    }
    if source.is_immutable {
        return Err(vm.throw_immutable());
    }
    let max_length = source.max_length.filter(|_| kind == Transfer::Same);
    let max_length = max_length.map(|max| max as u64);
    if max_length.is_some_and(|max| length > max) {
        return Err(vm.throw(ErrorKind::RangeError, "invalid length for the buffer"));
    }
    let new = match kind {
        Transfer::Immutable => vm.new_immutable_buffer(Vec::new())?,
        _ => vm.new_buffer(vm.proto(Proto::ArrayBuffer), 0, max_length, false)?,
    };
    if length > MAX_BYTES {
        return Err(vm.throw(ErrorKind::RangeError, "the buffer is too big"));
    }
    // Moves the bytes instead of copying them.
    let mut bytes = source.take().expect("just checked");
    let old = bytes.len();
    bytes.resize(length as usize, 0);
    vm.heap.add_bytes((length as usize).saturating_sub(old));
    let target = buffer(&new).expect("just created");
    if let Contents::Own(own) = &target.contents {
        own.replace(Some(bytes));
    }
    Ok(Value::from_cell(new))
}

// DataView

fn this_view(vm: &mut Vm, this: Value) -> Result<View> {
    let object = this.downcast::<Object>();
    match object.as_ref().map(|object| &object.kind) {
        Some(ObjectKind::DataView(view)) => Ok(*view),
        _ => {
            let message = "this method needs a DataView";
            Err(vm.throw(ErrorKind::TypeError, message))
        }
    }
}

/// <https://tc39.es/ecma262/#sec-dataview-buffer-byteoffset-bytelength>
fn view_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let new_target = vm.take_new_target(this);
    if !this.is_empty() {
        return Err(vm.throw(ErrorKind::TypeError, "`DataView` needs `new`"));
    }
    let object = arg(args, 0).downcast::<Object>();
    let Some(object) = object.filter(|object| buffer(object).is_some()) else {
        let message = "a DataView needs an ArrayBuffer";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let buffer = buffer(&object).expect("just checked");
    let offset = vm.to_index(arg(args, 1))?;
    // Checked again after reading the prototype.
    let check = |vm: &mut Vm, length: Option<u64>| {
        let Some(available) = buffer.length() else {
            return Err(vm.throw_detached());
        };
        if offset + length.unwrap_or(0) > available as u64 {
            let message = "the view is not within the buffer";
            return Err(vm.throw(ErrorKind::RangeError, message));
        }
        Ok(available as u64 - offset)
    };
    let rest = check(vm, None)?;
    let length = match arg(args, 2) {
        length if !length.is_undefined() => Some(vm.to_index(length)?),
        _ if buffer.max_length.is_some() => None,
        _ => Some(rest),
    };
    check(vm, length)?;
    let prototype = vm.prototype_for(new_target, vm.proto(Proto::DataView))?;
    check(vm, length)?;
    let view = View {
        buffer: object,
        offset: offset as usize,
        length: length.map(|length| length as usize),
    };
    let structure = vm.root_structure(Some(prototype));
    let view = vm.alloc(Object::new(structure, ObjectKind::DataView(view)));
    Ok(Value::from_cell(view))
}

/// Returns the position in the buffer for an access to a view.
fn view_position(vm: &mut Vm, view: &View, index: u64, kind: ElementKind) -> Result<usize> {
    let length = view.byte_length().ok_or_else(|| vm.throw_detached())?;
    if index + kind.size() as u64 > length as u64 {
        let message = "the position is outside the view";
        return Err(vm.throw(ErrorKind::RangeError, message));
    }
    Ok(view.offset + index as usize)
}

/// <https://tc39.es/ecma262/#sec-getviewvalue>
fn view_get(vm: &mut Vm, this: Value, args: &[Value], kind: ElementKind) -> Result {
    let view = this_view(vm, this)?;
    let index = vm.to_index(arg(args, 0))?;
    let is_little = to_boolean(arg(args, 1));
    let start = view_position(vm, &view, index, kind)?;
    let mut bytes = [0; 8];
    let own = &mut bytes[..kind.size()];
    let range = start..start + kind.size();
    view.buffer().with(|all| own.copy_from_slice(&all[range]));
    if !is_little {
        own.reverse();
    }
    Ok(vm.raw_to_value(kind.read(&bytes)))
}

/// <https://tc39.es/ecma262/#sec-setviewvalue>
fn view_set(vm: &mut Vm, this: Value, args: &[Value], kind: ElementKind) -> Result {
    let view = this_view(vm, this)?;
    if view.buffer().is_immutable {
        return Err(vm.throw_immutable());
    }
    let index = vm.to_index(arg(args, 0))?;
    let raw = vm.to_raw(kind, arg(args, 1))?;
    let is_little = to_boolean(arg(args, 2));
    let start = view_position(vm, &view, index, kind)?;
    let mut bytes = kind.to_bytes(raw);
    let own = &mut bytes[..kind.size()];
    if !is_little {
        own.reverse();
    }
    let range = start..start + kind.size();
    view.buffer().with(|all| all[range].copy_from_slice(own));
    Ok(Value::UNDEFINED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_precision() {
        for bits in 0..=u16::MAX {
            let n = f16_to_f64(bits);
            if !n.is_nan() {
                assert_eq!(f64_to_f16(n), bits, "{n}");
            }
        }
        for (n, expected) in [
            (0.1, 0.099_975_585_937_5),
            (65519.0, 65504.0),
            (65520.0, f64::INFINITY),
            (-1e-9, -0.0),
            // Ties go to the even one.
            (2049.0, 2048.0),
            (2051.0, 2052.0),
            (2f64.powi(-25), 0.0),
        ] {
            assert_eq!(f16_round(n).to_bits(), f64::to_bits(expected), "{n}");
        }
    }
}
