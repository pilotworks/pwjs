//! NaN-boxed JavaScript values.
//!
//! | Kind         | Upper 16 bits       | Payload                       |
//! |--------------|---------------------|-------------------------------|
//! | Heap pointer | `0x0000`            | 48-bit address                |
//! | Double       | `0x0002`..=`0xFFFC` | `f64` bits + `DOUBLE_OFFSET`  |
//! | Int32        | `0xFFFE`            | lower 32 bits                 |
//!
//! `undefined`, `null`, booleans and `empty` are small constants that can never
//! be valid cell addresses. The bit layout must not leak out of this module,
//! except to `pwjs_jit`.

use std::fmt;

use pwjs_gc::{AnyGc, Cell, Gc};

const INT32_TAG: u64 = 0xFFFE_0000_0000_0000;
const DOUBLE_OFFSET: u64 = 1 << 49;
/// The one NaN that gets encoded. Others could turn into a pointer or an int32.
const CANONICAL_NAN: u64 = 0x7FF8_0000_0000_0000;

/// A JavaScript value.
///
/// `PartialEq` compares bits. It is neither `===` nor `SameValue`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Value(u64);

impl Value {
    /// An absent slot, such as an array hole. Never visible to JS.
    pub const EMPTY: Self = Self(0x00);
    pub const NULL: Self = Self(0x02);
    pub const FALSE: Self = Self(0x06);
    pub const TRUE: Self = Self(0x07);
    pub const UNDEFINED: Self = Self(0x0A);

    /// Returns the encoding, for the JIT.
    pub const fn to_bits(self) -> u64 {
        self.0
    }

    pub const fn from_bool(b: bool) -> Self {
        if b { Self::TRUE } else { Self::FALSE }
    }

    pub const fn from_i32(n: i32) -> Self {
        Self(INT32_TAG | n as u32 as u64)
    }

    /// Encodes a JS number.
    ///
    /// Integers become an int32 if they fit, so every number has exactly one
    /// encoding.
    pub fn from_f64(n: f64) -> Self {
        let int = n as i32;
        // Comparing bits keeps -0 a double.
        if f64::from(int).to_bits() == n.to_bits() {
            return Self::from_i32(int);
        }
        let bits = if n.is_nan() {
            CANONICAL_NAN
        } else {
            n.to_bits()
        };
        // Cannot overflow: negative infinity has the highest bits left.
        Self(bits + DOUBLE_OFFSET)
    }

    pub fn from_cell(cell: impl Into<AnyGc>) -> Self {
        // The heap only gives out addresses below 2^48.
        Self(cell.into().addr() as u64)
    }

    pub const fn is_int32(self) -> bool {
        self.0 & INT32_TAG == INT32_TAG
    }

    pub const fn is_number(self) -> bool {
        self.0 & INT32_TAG != 0
    }

    pub const fn is_double(self) -> bool {
        self.is_number() && !self.is_int32()
    }

    pub const fn as_i32(self) -> Option<i32> {
        if self.is_int32() {
            Some(self.0 as u32 as i32)
        } else {
            None
        }
    }

    /// Returns the numeric value of an int32 or a double, `None` otherwise.
    pub fn as_f64(self) -> Option<f64> {
        if let Some(int) = self.as_i32() {
            Some(f64::from(int))
        } else if self.is_double() {
            Some(f64::from_bits(self.0 - DOUBLE_OFFSET))
        } else {
            None
        }
    }

    pub const fn is_cell(self) -> bool {
        // The other constants are all below the smallest possible address.
        !self.is_number() && self.0 > Self::UNDEFINED.0
    }

    pub fn as_cell(self) -> Option<AnyGc> {
        // SAFETY: only `from_cell` creates values like this. That the cell is
        // alive is up to whoever allocated it, as for any `Gc`.
        self.is_cell()
            .then(|| unsafe { AnyGc::from_addr(self.0 as usize) })
    }

    /// Returns the cell if it has type `T`.
    pub fn downcast<T: Cell>(self) -> Option<Gc<T>> {
        self.as_cell()?.downcast()
    }

    /// Hashes the bits, so that equal values have the same hash.
    pub(crate) fn hash_bits(self, state: &mut impl std::hash::Hasher) {
        state.write_u64(self.0);
    }

    pub const fn is_undefined(self) -> bool {
        self.0 == Self::UNDEFINED.0
    }

    pub const fn is_null(self) -> bool {
        self.0 == Self::NULL.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == Self::EMPTY.0
    }

    pub const fn as_bool(self) -> Option<bool> {
        match self {
            Self::TRUE => Some(true),
            Self::FALSE => Some(false),
            _ => None,
        }
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::EMPTY => f.write_str("empty"),
            Self::NULL => f.write_str("null"),
            Self::FALSE => f.write_str("false"),
            Self::TRUE => f.write_str("true"),
            Self::UNDEFINED => f.write_str("undefined"),
            _ => match self.as_f64() {
                Some(n) => write!(f, "{n:?}"),
                None => write!(f, "cell {:#x}", self.0),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn int32_round_trips() {
        for n in [0, 1, -1, i32::MIN, i32::MAX] {
            let value = Value::from_i32(n);
            assert!(value.is_int32() && value.is_number() && !value.is_double());
            assert_eq!(value.as_i32(), Some(n));
        }
    }

    #[test]
    fn singletons_are_distinct_and_not_numbers() {
        let all = [
            Value::EMPTY,
            Value::NULL,
            Value::FALSE,
            Value::TRUE,
            Value::UNDEFINED,
        ];
        for (i, a) in all.iter().enumerate() {
            assert!(!a.is_number());
            assert_eq!(a.as_i32(), None);
            assert!(all[i + 1..].iter().all(|b| a != b));
        }
    }

    #[test]
    fn numbers_round_trip() {
        for n in [
            0.0,
            -0.0,
            0.5,
            -1.5,
            f64::MIN,
            f64::MAX,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            f64::INFINITY,
            f64::NEG_INFINITY,
            i32::MAX as f64 + 1.0,
            i32::MIN as f64 - 1.0,
        ] {
            let value = Value::from_f64(n);
            assert!(value.is_number());
            // Compare bits so that 0.0 and -0.0 stay distinct.
            assert_eq!(value.as_f64().map(f64::to_bits), Some(n.to_bits()));
        }
        assert_eq!(Value::from_i32(-7).as_f64(), Some(-7.0));
        assert_eq!(Value::UNDEFINED.as_f64(), None);
    }

    #[test]
    fn negative_zero_is_a_double() {
        assert!(Value::from_f64(-0.0).is_double());
    }

    #[test]
    fn any_nan_payload_stays_a_double() {
        // These payloads would otherwise turn into a pointer or an int32.
        for bits in [u64::MAX, 0xFFFE_0000_0000_0000, 0xFFFC_0000_0000_0001] {
            let value = Value::from_f64(f64::from_bits(bits));
            assert!(value.is_double());
            assert!(value.as_f64().is_some_and(f64::is_nan));
        }
    }

    #[test]
    fn integers_have_one_encoding() {
        for n in [0, 1, -1, i32::MIN, i32::MAX] {
            assert_eq!(Value::from_f64(f64::from(n)), Value::from_i32(n));
        }
        for n in [0.5, 2147483648.0, -2147483649.0, f64::INFINITY] {
            assert!(Value::from_f64(n).is_double(), "{n}");
        }
    }

    #[test]
    fn only_cells_are_cells() {
        for value in [
            Value::EMPTY,
            Value::UNDEFINED,
            Value::TRUE,
            Value::from_i32(-1),
            Value::from_f64(0.5),
            Value::from_f64(f64::NAN),
            Value::from_f64(f64::from_bits(1)),
        ] {
            assert!(!value.is_cell(), "{value:?}");
        }
    }
}
