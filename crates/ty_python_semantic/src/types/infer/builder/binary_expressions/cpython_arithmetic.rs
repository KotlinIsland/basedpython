//! arithmetic on literal floats and complexes, computed as cpython computes it
//!
//! each function follows the cpython routine it names, so a fold yields the value the
//! operation produces at runtime, and returns no value where the operation raises

#![expect(
    clippy::float_cmp,
    reason = "cpython's routines compare floats exactly, and so must these"
)]

use ruff_python_ast::PythonVersion;

/// what a float or complex operation produces at runtime
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Evaluated<T> {
    Value(T),
    /// a negative float raised to a fractional power, which cpython answers with a complex
    Complex,
    /// the operation raises (`ZeroDivisionError`, `OverflowError`)
    Raises,
    /// a result this does not settle: one that depends on how cpython was compiled (see
    /// [`fused_products`]), or a quotient by a divisor with a nan part, which cpython answers
    /// with a nan or with an infinity it recovers from one
    Unknown,
}

impl<T> Evaluated<T> {
    pub(super) fn map<U>(self, f: impl FnOnce(T) -> U) -> Evaluated<U> {
        match self {
            Self::Value(value) => Evaluated::Value(f(value)),
            Self::Complex => Evaluated::Complex,
            Self::Raises => Evaluated::Raises,
            Self::Unknown => Evaluated::Unknown,
        }
    }
}

/// `n / m` for two ints, as `long_true_divide` computes it: the f64 nearest the exact
/// quotient, rounded once. converting each operand to a float first would round three times,
/// which is wrong once an operand is past 2**53
pub(super) fn int_true_divide(n: i64, m: i64) -> Evaluated<f64> {
    if m == 0 {
        return Evaluated::Raises;
    }
    let negative = (n < 0) != (m < 0);
    let dividend = u128::from(n.unsigned_abs());
    let divisor = u128::from(m.unsigned_abs());
    let magnitude = if dividend == 0 {
        0.0
    } else {
        // scale the dividend so the integer quotient has at least 55 significant bits: the 53
        // an f64 keeps, the bit that decides the rounding, and one below it that records
        // whether anything was discarded, so converting the quotient rounds as the exact
        // quotient would. the scaled dividend has at most 120 bits
        let shift = (56 + divisor.bit_width()).saturating_sub(dividend.bit_width());
        let scaled = dividend << shift;
        let inexact = u128::from(!scaled.is_multiple_of(divisor));
        #[expect(
            clippy::cast_precision_loss,
            reason = "rounds to nearest, ties to even"
        )]
        let quotient = ((scaled / divisor) | inexact) as f64;
        // the quotient lies between 2**-64 and 2**64, so scaling it by a power of two is exact
        quotient * f64::from_bits(u64::from(1023 - shift) << 52)
    };
    Evaluated::Value(if negative { -magnitude } else { magnitude })
}

/// `(vx // wx, vx % wx)` for two floats, as `_float_div_mod` computes them
pub(super) fn float_div_mod(vx: f64, wx: f64) -> Evaluated<(f64, f64)> {
    if wx == 0.0 {
        return Evaluated::Raises;
    }
    // rust's `%` on floats is c's `fmod`
    let mut modulo = vx % wx;
    let mut div = (vx - modulo) / wx;
    if modulo != 0.0 {
        // the remainder takes the sign of the divisor
        if (wx < 0.0) != (modulo < 0.0) {
            modulo += wx;
            div -= 1.0;
        }
    } else {
        modulo = 0.0f64.copysign(wx);
    }
    let floor_div = if div == 0.0 {
        0.0f64.copysign(vx / wx)
    } else {
        // `div` is within rounding of an integer, so snap it to the nearest one
        let floor = div.floor();
        if div - floor > 0.5 {
            floor + 1.0
        } else {
            floor
        }
    };
    Evaluated::Value((floor_div, modulo))
}

/// `iv ** iw` for two floats, as `float_pow` computes it
pub(super) fn float_pow(iv: f64, iw: f64) -> Evaluated<f64> {
    fn is_odd_integer(x: f64) -> bool {
        x.abs() % 2.0 == 1.0
    }

    if iw == 0.0 {
        return Evaluated::Value(1.0);
    }
    if iv.is_nan() {
        return Evaluated::Value(iv);
    }
    if iw.is_nan() {
        return Evaluated::Value(if iv == 1.0 { 1.0 } else { iw });
    }
    if iw.is_infinite() {
        let iv = iv.abs();
        return Evaluated::Value(if iv == 1.0 {
            1.0
        } else if (iw > 0.0) == (iv > 1.0) {
            iw.abs()
        } else {
            0.0
        });
    }
    if iv.is_infinite() {
        let odd = is_odd_integer(iw);
        return Evaluated::Value(if iw > 0.0 {
            if odd { iv } else { iv.abs() }
        } else if odd {
            0.0f64.copysign(iv)
        } else {
            0.0
        });
    }
    if iv == 0.0 {
        if iw < 0.0 {
            return Evaluated::Raises;
        }
        return Evaluated::Value(if is_odd_integer(iw) { iv } else { 0.0 });
    }
    let mut base = iv;
    let mut negate = false;
    if iv < 0.0 {
        if iw != iw.floor() {
            return Evaluated::Complex;
        }
        base = -iv;
        negate = is_odd_integer(iw);
    }
    if base == 1.0 {
        return Evaluated::Value(if negate { -1.0 } else { 1.0 });
    }
    // the base is finite, positive and not 1, and the exponent finite and non-zero, so an
    // infinite result is an overflow, which cpython raises as an `OverflowError`
    let result = base.powf(iw);
    if result.is_infinite() {
        return Evaluated::Raises;
    }
    Evaluated::Value(if negate { -result } else { result })
}

/// an operand of complex arithmetic: an int or a float, or a complex
#[derive(Debug, Clone, Copy)]
pub(super) enum ComplexOperand {
    Real(f64),
    Complex(f64, f64),
}

impl ComplexOperand {
    fn parts(self) -> (f64, f64) {
        match self {
            Self::Real(re) => (re, 0.0),
            Self::Complex(re, im) => (re, im),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ComplexOperator {
    Add,
    Sub,
    Mult,
    Div,
}

/// `left <op> right` where at least one operand is a complex, as cpython computes it for
/// `version`
///
/// before 3.14, cpython converts a real operand to a complex with a zero imaginary part and
/// applies complex arithmetic. from 3.14 it combines a real operand with each part of the
/// complex directly (C11 annex G), which differs where a signed zero, an infinity or a nan
/// meets the zero imaginary part: `1.0 - 0j` is `(1+0j)` on 3.13 and `(1-0j)` on 3.14
pub(super) fn complex_arithmetic(
    left: ComplexOperand,
    right: ComplexOperand,
    op: ComplexOperator,
    version: PythonVersion,
) -> Evaluated<(f64, f64)> {
    if version >= PythonVersion::PY314 {
        match (left, right) {
            (ComplexOperand::Complex(re, im), ComplexOperand::Real(b)) => {
                return match op {
                    ComplexOperator::Add => Evaluated::Value((re + b, im)),
                    ComplexOperator::Sub => Evaluated::Value((re - b, im)),
                    ComplexOperator::Mult => Evaluated::Value((re * b, im * b)),
                    ComplexOperator::Div if b == 0.0 => Evaluated::Raises,
                    ComplexOperator::Div => Evaluated::Value((re / b, im / b)),
                };
            }
            (ComplexOperand::Real(a), ComplexOperand::Complex(re, im)) => {
                return match op {
                    ComplexOperator::Add => Evaluated::Value((re + a, im)),
                    ComplexOperator::Sub => Evaluated::Value((a - re, -im)),
                    ComplexOperator::Mult => Evaluated::Value((re * a, im * a)),
                    ComplexOperator::Div => complex_quotient((a, None), (re, im)),
                };
            }
            _ => {}
        }
    }
    let (a_re, a_im) = left.parts();
    let (b_re, b_im) = right.parts();
    match op {
        ComplexOperator::Add => Evaluated::Value((a_re + b_re, a_im + b_im)),
        ComplexOperator::Sub => Evaluated::Value((a_re - b_re, a_im - b_im)),
        // `_Py_c_prod`
        ComplexOperator::Mult => match (
            fused_products(a_re, b_re, -a_im, b_im),
            fused_products(a_re, b_im, a_im, b_re),
        ) {
            (Some(re), Some(im)) => Evaluated::Value((re, im)),
            _ => Evaluated::Unknown,
        },
        ComplexOperator::Div => complex_quotient((a_re, Some(a_im)), (b_re, b_im)),
    }
}

/// `a / b` by smith's algorithm, as `_Py_c_quot` computes it, or `_Py_rc_quot` when the
/// numerator is a real (no imaginary part)
fn complex_quotient(
    (a_re, a_im): (f64, Option<f64>),
    (b_re, b_im): (f64, f64),
) -> Evaluated<(f64, f64)> {
    if b_re.abs() >= b_im.abs() {
        if b_re == 0.0 {
            return Evaluated::Raises;
        }
        let ratio = b_im / b_re;
        let Some(denominator) = fused_sum(b_re, b_im, ratio) else {
            return Evaluated::Unknown;
        };
        let (re, im) = match a_im {
            None => (a_re, -a_re * ratio),
            Some(a_im) => match (fused_sum(a_re, a_im, ratio), fused_sum(a_im, -a_re, ratio)) {
                (Some(re), Some(im)) => (re, im),
                _ => return Evaluated::Unknown,
            },
        };
        Evaluated::Value((re / denominator, im / denominator))
    } else if b_im.abs() >= b_re.abs() {
        let ratio = b_re / b_im;
        let Some(denominator) = fused_sum(b_im, b_re, ratio) else {
            return Evaluated::Unknown;
        };
        let (re, im) = match a_im {
            None => (a_re * ratio, -a_re),
            Some(a_im) => match (fused_sum(a_im, a_re, ratio), fused_sum(-a_re, a_im, ratio)) {
                (Some(re), Some(im)) => (re, im),
                _ => return Evaluated::Unknown,
            },
        };
        Evaluated::Value((re / denominator, im / denominator))
    } else {
        // a part of the divisor is a nan
        Evaluated::Unknown
    }
}

/// `x * y + z * w`, where cpython's c source leaves the compiler free to fuse either product
/// into the addition, rounding once where the plain expression rounds twice. clang does on arm64
/// for 3.13's `_Py_c_prod`, and a compiler told to contract across statements may for later
/// versions too. the value every one of those compilations gives, or `None` when they differ
fn fused_products(x: f64, y: f64, z: f64, w: f64) -> Option<f64> {
    agreed(x * y + z * w, &[x.mul_add(y, z * w), z.mul_add(w, x * y)])
}

/// `a + b * c`, where the product may be fused into the addition, as in [`fused_products`]
fn fused_sum(a: f64, b: f64, c: f64) -> Option<f64> {
    agreed(a + b * c, &[b.mul_add(c, a)])
}

fn agreed(plain: f64, fused: &[f64]) -> Option<f64> {
    fused
        .iter()
        .all(|value| value.to_bits() == plain.to_bits() || (value.is_nan() && plain.is_nan()))
        .then_some(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    // each expected value is what cpython 3.13 gives

    #[test]
    fn int_true_divide_rounds_once() {
        assert_eq!(
            int_true_divide(9_007_199_254_740_993, 3),
            Evaluated::Value(3_002_399_751_580_331.0)
        );
        assert_eq!(
            int_true_divide(i64::MIN, 3),
            Evaluated::Value(-3_074_457_345_618_258_400.0)
        );
        assert_eq!(
            int_true_divide(1, i64::MIN),
            Evaluated::Value(-1.084_202_172_485_504_4e-19)
        );
        assert!(
            matches!(int_true_divide(0, -5), Evaluated::Value(v) if v == 0.0 && v.is_sign_negative())
        );
        assert_eq!(int_true_divide(1, 0), Evaluated::Raises);
    }

    #[test]
    fn float_div_mod_snaps_the_quotient() {
        assert_eq!(
            float_div_mod(1.0, 0.1),
            Evaluated::Value((9.0, 0.099_999_999_999_999_95))
        );
        assert_eq!(
            float_div_mod(5.0, 0.1),
            Evaluated::Value((49.0, 0.099_999_999_999_999_73))
        );
        assert_eq!(
            float_div_mod(-5.0, f64::INFINITY),
            Evaluated::Value((-1.0, f64::INFINITY))
        );
    }

    #[test]
    fn float_pow_declines_what_raises() {
        assert_eq!(float_pow(10.0, 400.0), Evaluated::Raises);
        assert_eq!(float_pow(0.0, -1.0), Evaluated::Raises);
        assert_eq!(float_pow(-1.0, 0.5), Evaluated::Complex);
        assert_eq!(float_pow(-2.0, 3.0), Evaluated::Value(-8.0));
        assert_eq!(float_pow(2.0, -1074.0), Evaluated::Value(5e-324));
    }
}
