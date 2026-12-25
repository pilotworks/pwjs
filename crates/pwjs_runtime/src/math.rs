//! `Math`: <https://tc39.es/ecma262/#sec-math-object>

use crate::builtins::{Builtin, Result, arg};
use crate::convert::f64_to_int32;
use crate::jit::Intrinsic;
use crate::object::{Object, ObjectKind};
use crate::operators::exponentiate;
use crate::property::Attributes;
use crate::value::Value;
use crate::vm::Vm;

/// Defines methods that convert their argument to a number and apply `$function`.
macro_rules! unary {
    ($($name:literal: $function:expr,)*) => {
        [$((
            $name,
            1,
            (|vm, _, args| {
                let function: fn(f64) -> f64 = $function;
                Ok(Value::from_f64(function(vm.to_number(arg(args, 0))?)))
            }) as Builtin,
        ),)*]
    };
}

impl Vm {
    pub(crate) fn install_math(&mut self) {
        let math = self.new_object(Some(self.object_prototype));
        self.define_tag(math, "Math");
        for (name, value) in [
            ("E", std::f64::consts::E),
            ("LN10", std::f64::consts::LN_10),
            ("LN2", std::f64::consts::LN_2),
            ("LOG10E", std::f64::consts::LOG10_E),
            ("LOG2E", std::f64::consts::LOG2_E),
            ("PI", std::f64::consts::PI),
            ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2),
            ("SQRT2", std::f64::consts::SQRT_2),
        ] {
            let key = self.key_from_str(name);
            self.define(math, key, Value::from_f64(value), Attributes::NONE);
        }
        let methods = unary! {
            "abs": f64::abs,
            "acos": f64::acos,
            "acosh": f64::acosh,
            "asin": f64::asin,
            "asinh": |n| if n == 0.0 || n.is_infinite() { n } else { n.asinh() },
            "atan": f64::atan,
            "atanh": f64::atanh,
            "cbrt": f64::cbrt,
            "ceil": f64::ceil,
            "clz32": |n| f64::from(f64_to_int32(n).leading_zeros()),
            "cos": f64::cos,
            "cosh": f64::cosh,
            "exp": f64::exp,
            "expm1": f64::exp_m1,
            "floor": f64::floor,
            "f16round": crate::buffers::f16_round,
            "fround": |n| f64::from(n as f32),
            "log": f64::ln,
            "log10": f64::log10,
            "log1p": f64::ln_1p,
            "log2": f64::log2,
            // Rounds halves up. Adding 0.5 first would be wrong for the number
            // just below 0.5.
            "round": |n| {
                let floor = n.floor();
                let rounded = if n - floor >= 0.5 { floor + 1.0 } else { floor };
                rounded.copysign(n)
            },
            "sign": |n| if n == 0.0 || n.is_nan() { n } else { n.signum() },
            "sin": f64::sin,
            "sinh": f64::sinh,
            "sqrt": f64::sqrt,
            "tan": f64::tan,
            "tanh": f64::tanh,
            "trunc": f64::trunc,
        };
        self.define_methods(math, &methods);
        let methods: [(&str, u32, Builtin); 7] = [
            ("atan2", 2, atan2),
            ("hypot", 2, hypot),
            ("imul", 2, imul),
            ("max", 2, max),
            ("min", 2, min),
            ("pow", 2, pow),
            ("random", 0, random),
        ];
        self.define_methods(math, &methods);
        for (name, intrinsic) in [
            ("abs", Intrinsic::Abs),
            ("ceil", Intrinsic::Ceil),
            ("floor", Intrinsic::Floor),
            ("max", Intrinsic::Max),
            ("min", Intrinsic::Min),
            ("sqrt", Intrinsic::Sqrt),
            ("trunc", Intrinsic::Trunc),
        ] {
            let key = self.key_from_str(name);
            let method = self.own_property(math, key).expect("just defined").value;
            let method = method.downcast::<Object>().expect("that is a function");
            if let ObjectKind::Native(native) = &method.kind {
                native.intrinsic.set(Some(intrinsic));
            }
        }
        let key = self.key_from_str("Math");
        let value = Value::from_cell(math);
        self.define(self.global_object, key, value, Attributes::HIDDEN);
    }
}

fn two_numbers(vm: &mut Vm, args: &[Value]) -> Result<(f64, f64)> {
    Ok((vm.to_number(arg(args, 0))?, vm.to_number(arg(args, 1))?))
}

fn atan2(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (y, x) = two_numbers(vm, args)?;
    Ok(Value::from_f64(y.atan2(x)))
}

fn pow(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (base, exponent) = two_numbers(vm, args)?;
    Ok(Value::from_f64(exponentiate(base, exponent)))
}

fn imul(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (a, b) = (vm.to_int32(arg(args, 0))?, vm.to_int32(arg(args, 1))?);
    Ok(Value::from_i32(a.wrapping_mul(b)))
}

/// Converts all arguments before combining them, as the spec asks for.
fn numbers(vm: &mut Vm, args: &[Value]) -> Result<Vec<f64>> {
    args.iter().map(|value| vm.to_number(*value)).collect()
}

fn max(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let larger = |a: f64, b: f64| match a.partial_cmp(&b) {
        None => f64::NAN,
        // 0 counts as larger than -0.
        Some(ordering) if ordering.is_gt() || (a == b && b.is_sign_negative()) => a,
        Some(_) => b,
    };
    let numbers = numbers(vm, args)?;
    let result = numbers.into_iter().fold(f64::NEG_INFINITY, larger);
    Ok(Value::from_f64(result))
}

fn min(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let smaller = |a: f64, b: f64| match a.partial_cmp(&b) {
        None => f64::NAN,
        Some(ordering) if ordering.is_lt() || (a == b && a.is_sign_negative()) => a,
        Some(_) => b,
    };
    let numbers = numbers(vm, args)?;
    let result = numbers.into_iter().fold(f64::INFINITY, smaller);
    Ok(Value::from_f64(result))
}

fn hypot(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let numbers = numbers(vm, args)?;
    // An infinity wins over NaN.
    if numbers.iter().any(|n| n.is_infinite()) {
        return Ok(Value::from_f64(f64::INFINITY));
    }
    Ok(Value::from_f64(numbers.into_iter().fold(0.0, f64::hypot)))
}

/// Good enough for scripts, but not for secrets, like in every engine.
fn random(vm: &mut Vm, _: Value, _: &[Value]) -> Result {
    // xorshift64*
    let state = &mut vm.random_state;
    *state ^= *state >> 12;
    *state ^= *state << 25;
    *state ^= *state >> 27;
    let bits = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
    // The upper 53 bits make a double below 1.
    Ok(Value::from_f64((bits >> 11) as f64 / (1_u64 << 53) as f64))
}
