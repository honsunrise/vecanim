//! `#![no_std]` floating-point and 2D affine math primitives backed by `libm`.

/// Identity 2D affine matrix `[a, b, c, d, e, f]`.
pub const IDENTITY_TRANSFORM: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// Multiplies two 2D affine matrices `lhs * rhs` (column-vector convention matching SVG/CSS/Lottie).
#[inline]
pub fn mul_affine(lhs: [f32; 6], rhs: [f32; 6]) -> [f32; 6] {
    let [a1, b1, c1, d1, e1, f1] = lhs;
    let [a2, b2, c2, d2, e2, f2] = rhs;
    [
        a1 * a2 + c1 * b2,
        b1 * a2 + d1 * b2,
        a1 * c2 + c1 * d2,
        b1 * c2 + d1 * d2,
        a1 * e2 + c1 * f2 + e1,
        b1 * e2 + d1 * f2 + f1,
    ]
}

/// Applies 2D affine matrix `m` to point `(x, y)`.
#[inline]
pub fn transform_point(m: [f32; 6], x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// Computes the inverse of a 2D affine matrix, returning `None` if singular.
#[inline]
pub fn invert_affine(m: [f32; 6]) -> Option<[f32; 6]> {
    let [a, b, c, d, e, f] = [
        f64::from(m[0]),
        f64::from(m[1]),
        f64::from(m[2]),
        f64::from(m[3]),
        f64::from(m[4]),
        f64::from(m[5]),
    ];
    let det = a * d - b * c;
    if !det.is_finite() || det == 0.0 {
        return None;
    }
    let inv = 1.0 / det;
    let out = [
        (d * inv) as f32,
        (-b * inv) as f32,
        (-c * inv) as f32,
        (a * inv) as f32,
        ((c * f - d * e) * inv) as f32,
        ((b * e - a * f) * inv) as f32,
    ];
    if out.iter().all(|v| v.is_finite()) {
        Some(out)
    } else {
        None
    }
}

/// Absolute value of `x`.
#[inline(always)]
pub fn fabsf(x: f32) -> f32 {
    x.abs()
}

/// Largest integer less than or equal to `x`.
#[inline]
pub fn floorf(x: f32) -> f32 {
    libm::floorf(x)
}

/// Smallest integer greater than or equal to `x`.
#[inline]
pub fn ceilf(x: f32) -> f32 {
    libm::ceilf(x)
}

/// Nearest integer to `x` (ties away from zero).
#[inline]
pub fn roundf(x: f32) -> f32 {
    libm::roundf(x)
}

/// Nearest integer to `x` in `f64` (ties away from zero).
#[inline]
pub fn round_f64(x: f64) -> f64 {
    libm::round(x)
}

/// Cube root of `x`.
#[inline]
pub fn cbrtf(x: f32) -> f32 {
    libm::cbrtf(x)
}

/// Sine of `x` in radians.
#[inline]
pub fn sinf(x: f32) -> f32 {
    libm::sinf(x)
}

/// Cosine of `x` in radians.
#[inline]
pub fn cosf(x: f32) -> f32 {
    libm::cosf(x)
}

/// Tangent of `x` in radians.
#[inline]
pub fn tanf(x: f32) -> f32 {
    libm::tanf(x)
}

/// Square root of `x`.
#[inline(always)]
pub fn sqrtf(x: f32) -> f32 {
    #[cfg(all(target_arch = "riscv32", target_feature = "f"))]
    {
        let out: f32;
        unsafe {
            core::arch::asm!("fsqrt.s {0}, {1}", out(freg) out, in(freg) x, options(pure, nomem, nostack));
        }
        out
    }
    #[cfg(not(all(target_arch = "riscv32", target_feature = "f")))]
    {
        libm::sqrtf(x)
    }
}

/// Square root of `x` in `f64`.
#[inline]
pub fn sqrt_f64(x: f64) -> f64 {
    libm::sqrt(x)
}

/// Euclidean distance `sqrt(x^2 + y^2)`.
#[inline]
pub fn hypotf(x: f32, y: f32) -> f32 {
    libm::hypotf(x, y)
}

/// Four-quadrant arctangent of `y / x` in radians.
#[inline]
pub fn atan2f(y: f32, x: f32) -> f32 {
    libm::atan2f(y, x)
}

/// Arccosine of `x` in radians.
#[inline]
pub fn acosf(x: f32) -> f32 {
    libm::acosf(x)
}
