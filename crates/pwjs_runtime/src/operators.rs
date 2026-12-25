//! The general form of the operators. The interpreter handles the most common
//! operand types itself.

use std::cmp::Ordering;

use pwjs_bytecode::Op;

use crate::cells::{JsString, Symbol};
use crate::convert::{Hint, to_boolean};
use crate::error::{ErrorKind, Throw};
use crate::object::Object;
use crate::value::Value;
use crate::vm::Vm;

/// The longest string allowed, the same as in V8.
const MAX_STRING_LENGTH: usize = (1 << 29) - 24;

/// <https://tc39.es/ecma262/#sec-isstrictlyequal>
pub(crate) fn strict_equals(a: Value, b: Value) -> bool {
    if let (Some(a), Some(b)) = (a.as_f64(), b.as_f64()) {
        return a == b;
    }
    if a == b {
        return true;
    }
    match (a.downcast::<JsString>(), b.downcast::<JsString>()) {
        (Some(a), Some(b)) => a.units() == b.units(),
        _ => false,
    }
}

/// <https://tc39.es/ecma262/#sec-samevalue>
pub(crate) fn same_value(a: Value, b: Value) -> bool {
    // Every number has one encoding, which settles NaN and the zeros.
    a == b || (!a.is_number() && strict_equals(a, b))
}

pub(crate) fn is_nullish(value: Value) -> bool {
    value.is_undefined() || value.is_null()
}

fn is_object(value: Value) -> bool {
    value.downcast::<Object>().is_some()
}

impl Vm {
    /// Applies any of the binary operators.
    #[cold]
    pub(crate) fn binary(&mut self, op: Op, a: Value, b: Value) -> Result<Value, Throw> {
        let number = match op {
            Op::Add => return self.add(a, b),
            Op::StrictEq => return Ok(Value::from_bool(strict_equals(a, b))),
            Op::StrictNotEq => return Ok(Value::from_bool(!strict_equals(a, b))),
            Op::Eq => return self.loosely_equals(a, b).map(Value::from_bool),
            Op::NotEq => return Ok(Value::from_bool(!self.loosely_equals(a, b)?)),
            // NaN compares to nothing, so `a <= b` is not `!(b < a)`.
            Op::Lt => return self.compare(a, b, Ordering::is_lt),
            Op::LtEq => return self.compare(a, b, Ordering::is_le),
            Op::Gt => return self.compare(a, b, Ordering::is_gt),
            Op::GtEq => return self.compare(a, b, Ordering::is_ge),
            Op::Instanceof => return self.instance_of(a, b).map(Value::from_bool),
            Op::In => {
                let Some(object) = b.downcast::<Object>() else {
                    let message = "right side of `in` is not an object";
                    return Err(self.throw(ErrorKind::TypeError, message));
                };
                let key = self.to_property_key(a)?;
                if key.is_private() {
                    // `#name in object`
                    let found = self.own_property(object, key).is_some();
                    return Ok(Value::from_bool(found));
                }
                let found = self.find_property(object, key).is_some();
                return Ok(Value::from_bool(found));
            }
            Op::Shl => self.to_int32(a)?.wrapping_shl(self.to_int32(b)? as u32),
            Op::Shr => self.to_int32(a)?.wrapping_shr(self.to_int32(b)? as u32),
            Op::UShr => {
                let shifted = (self.to_int32(a)? as u32).wrapping_shr(self.to_int32(b)? as u32);
                return Ok(Value::from_f64(f64::from(shifted)));
            }
            Op::BitAnd => self.to_int32(a)? & self.to_int32(b)?,
            Op::BitOr => self.to_int32(a)? | self.to_int32(b)?,
            Op::BitXor => self.to_int32(a)? ^ self.to_int32(b)?,
            _ => {
                let (a, b) = (self.to_number(a)?, self.to_number(b)?);
                return Ok(Value::from_f64(match op {
                    Op::Sub => a - b,
                    Op::Mul => a * b,
                    Op::Div => a / b,
                    Op::Rem => a % b,
                    Op::Exp => exponentiate(a, b),
                    _ => unreachable!("{op:?} is not a binary operator"),
                }));
            }
        };
        Ok(Value::from_i32(number))
    }

    /// Applies any of the unary operators.
    #[cold]
    pub(crate) fn unary(&mut self, op: Op, value: Value) -> Result<Value, Throw> {
        if op == Op::Not {
            return Ok(Value::from_bool(!to_boolean(value)));
        }
        if op == Op::BitNot {
            return self.to_int32(value).map(|int| Value::from_i32(!int));
        }
        let n = self.to_number(value)?;
        Ok(Value::from_f64(match op {
            Op::Negate => -n,
            Op::Increment => n + 1.0,
            Op::Decrement => n - 1.0,
            Op::ToNumber | Op::ToNumeric => n,
            _ => unreachable!("{op:?} is not a unary operator"),
        }))
    }

    pub(crate) fn check_string_length(&mut self, length: usize) -> Result<(), Throw> {
        if length > MAX_STRING_LENGTH {
            return Err(self.throw(ErrorKind::RangeError, "string is too long"));
        }
        Ok(())
    }

    /// <https://tc39.es/ecma262/#sec-applystringornumericbinaryoperator>
    fn add(&mut self, a: Value, b: Value) -> Result<Value, Throw> {
        let a = self.to_primitive(a, Hint::Default)?;
        let b = self.to_primitive(b, Hint::Default)?;
        if a.downcast::<JsString>().is_none() && b.downcast::<JsString>().is_none() {
            return Ok(Value::from_f64(self.to_number(a)? + self.to_number(b)?));
        }
        let mut units = Vec::new();
        self.append_string(a, &mut units)?;
        self.append_string(b, &mut units)?;
        self.check_string_length(units.len())?;
        Ok(self.new_string(units))
    }

    /// <https://tc39.es/ecma262/#sec-islooselyequal>
    fn loosely_equals(&mut self, a: Value, b: Value) -> Result<bool, Throw> {
        if is_nullish(a) || is_nullish(b) {
            return Ok(is_nullish(a) && is_nullish(b));
        }
        let (a_string, b_string) = (a.downcast::<JsString>(), b.downcast::<JsString>());
        let same_type = (a_string.is_some() && b_string.is_some())
            || (is_object(a) && is_object(b))
            || (a.is_number() && b.is_number())
            || (a.as_bool().is_some() && b.as_bool().is_some());
        if same_type {
            return Ok(strict_equals(a, b));
        }
        if is_object(a) || is_object(b) {
            let a = self.to_primitive(a, Hint::Default)?;
            let b = self.to_primitive(b, Hint::Default)?;
            return self.loosely_equals(a, b);
        }
        if a.downcast::<Symbol>().is_some() || b.downcast::<Symbol>().is_some() {
            return Ok(a == b);
        }
        // Everything that is left compares as numbers.
        Ok(self.to_number(a)? == self.to_number(b)?)
    }

    fn compare(
        &mut self,
        a: Value,
        b: Value,
        accept: fn(Ordering) -> bool,
    ) -> Result<Value, Throw> {
        let a = self.to_primitive(a, Hint::Number)?;
        let b = self.to_primitive(b, Hint::Number)?;
        let ordering = match (a.downcast::<JsString>(), b.downcast::<JsString>()) {
            (Some(a), Some(b)) => Some(a.units().cmp(b.units())),
            _ => self.to_number(a)?.partial_cmp(&self.to_number(b)?),
        };
        Ok(Value::from_bool(ordering.is_some_and(accept)))
    }
}

/// <https://tc39.es/ecma262/#sec-numeric-types-number-exponentiate>
pub(crate) fn exponentiate(base: f64, exponent: f64) -> f64 {
    // Where JS differs from IEEE 754.
    if exponent.is_nan() || (base.abs() == 1.0 && exponent.is_infinite()) {
        return f64::NAN;
    }
    base.powf(exponent)
}
