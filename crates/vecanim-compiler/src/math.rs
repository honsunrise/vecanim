//! Deterministic pure-Rust transcendental math via `libm`.
//!
//! Avoids OS `libm` (`libSystem` vs `glibc` vs MSVC) 1-ULP divergences so compiled
//! `VA01` payloads are bit-for-bit identical across macOS, Linux, and Windows hosts.

pub(crate) trait DetFloat: Copy {
    fn d_sin(self) -> Self;
    fn d_cos(self) -> Self;
    fn d_sin_cos(self) -> (Self, Self);
    fn d_tan(self) -> Self;
    fn d_atan2(self, other: Self) -> Self;
    fn d_hypot(self, other: Self) -> Self;
    fn d_powf(self, exp: Self) -> Self;
}

impl DetFloat for f32 {
    #[inline]
    fn d_sin(self) -> Self {
        libm::sinf(self)
    }

    #[inline]
    fn d_cos(self) -> Self {
        libm::cosf(self)
    }

    #[inline]
    fn d_sin_cos(self) -> (Self, Self) {
        libm::sincosf(self)
    }

    #[inline]
    fn d_tan(self) -> Self {
        libm::tanf(self)
    }

    #[inline]
    fn d_atan2(self, other: Self) -> Self {
        libm::atan2f(self, other)
    }

    #[inline]
    fn d_hypot(self, other: Self) -> Self {
        libm::hypotf(self, other)
    }

    #[inline]
    fn d_powf(self, exp: Self) -> Self {
        libm::powf(self, exp)
    }
}

impl DetFloat for f64 {
    #[inline]
    fn d_sin(self) -> Self {
        libm::sin(self)
    }

    #[inline]
    fn d_cos(self) -> Self {
        libm::cos(self)
    }

    #[inline]
    fn d_sin_cos(self) -> (Self, Self) {
        libm::sincos(self)
    }

    #[inline]
    fn d_tan(self) -> Self {
        libm::tan(self)
    }

    #[inline]
    fn d_atan2(self, other: Self) -> Self {
        libm::atan2(self, other)
    }

    #[inline]
    fn d_hypot(self, other: Self) -> Self {
        libm::hypot(self, other)
    }

    #[inline]
    fn d_powf(self, exp: Self) -> Self {
        libm::pow(self, exp)
    }
}
