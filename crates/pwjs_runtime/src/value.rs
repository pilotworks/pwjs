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

const INT32_TAG: u64 = 0xFFFE_0000_0000_0000;
#[allow(
    dead_code,
    reason = "used by the double encoding, which is still a TODO"
)]
const DOUBLE_OFFSET: u64 = 1 << 49;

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

    pub const fn from_bool(b: bool) -> Self {
        if b { Self::TRUE } else { Self::FALSE }
    }

    pub const fn from_i32(n: i32) -> Self {
        Self(INT32_TAG | n as u32 as u64)
    }

    /// Encodes a JS number.
    pub fn from_f64(n: f64) -> Self {
        // TODO(M1): encode `n`. See the ignored tests below for the contract.
        todo!("encode {n}")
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
        // TODO(M1): decode what `from_f64` and `from_i32` produce.
        todo!("decode {:#018x}", self.0)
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
    #[ignore = "Value::from_f64 and Value::as_f64 are not written yet"]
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
    #[ignore = "Value::from_f64 and Value::as_f64 are not written yet"]
    fn negative_zero_is_a_double() {
        assert!(Value::from_f64(-0.0).is_double());
    }

    #[test]
    #[ignore = "Value::from_f64 and Value::as_f64 are not written yet"]
    fn any_nan_payload_stays_a_double() {
        // These payloads would otherwise turn into a pointer or an int32.
        for bits in [u64::MAX, 0xFFFE_0000_0000_0000, 0xFFFC_0000_0000_0001] {
            let value = Value::from_f64(f64::from_bits(bits));
            assert!(value.is_double());
            assert!(value.as_f64().is_some_and(f64::is_nan));
        }
    }
}
