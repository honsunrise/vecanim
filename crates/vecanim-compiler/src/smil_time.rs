//! Exact integer SMIL timing representation in zeptoseconds (`1s = 10^21` ticks).
//!
//! Inspired by Gecko's integer `SMILTime`, representing SMIL timestamps and durations
//! directly in decimal-exact `i128` ticks eliminates binary floating-point rounding drift
//! (`0.1s + 0.2s == 0.3s`, `100ms + 200ms == 300ms`, `32s + 1e-6s - 32s == 1e-6s`),
//! sub-ULP underflow (`1s + 1e-20s > 1s`), tolerance-clustering hacks, and `f32` overflow.

/// Number of integer ticks per second (`10^21`, zeptoseconds).
pub(crate) const TICKS_PER_SEC: i128 = 1_000_000_000_000_000_000_000;

/// Maximum finite representable duration/timestamp (`10^12` seconds ≈ 31,700 years),
/// comfortably inside both `i128` (`1.7e38`) and `f32::MAX` (`3.4e38`).
pub(crate) const MAX_FINITE_TICKS: i128 = 1_000_000_000_000 * TICKS_PER_SEC;

/// Minimum finite representable timestamp (`-10^12` seconds).
pub(crate) const MIN_FINITE_TICKS: i128 = -MAX_FINITE_TICKS;

/// Exact SMIL timeline value: either a finite timestamp/duration in zeptoseconds or `Indefinite`.
///
/// Derived `Ord` guarantees `Indefinite > Finite(_)` for all finite values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum SmilTime {
    Finite(i128),
    Indefinite,
}

impl SmilTime {
    pub(crate) const ZERO: Self = Self::Finite(0);
    pub(crate) const ONE_SEC: Self = Self::Finite(TICKS_PER_SEC);
    pub(crate) const ONE_MS: Self = Self::Finite(TICKS_PER_SEC / 1_000);

    #[inline]
    pub(crate) const fn from_ticks(ticks: i128) -> Self {
        if ticks > MAX_FINITE_TICKS {
            Self::Finite(MAX_FINITE_TICKS)
        } else if ticks < MIN_FINITE_TICKS {
            Self::Finite(MIN_FINITE_TICKS)
        } else {
            Self::Finite(ticks)
        }
    }

    #[inline]
    pub(crate) const fn is_finite(self) -> bool {
        matches!(self, Self::Finite(_))
    }

    #[inline]
    pub(crate) const fn is_indefinite(self) -> bool {
        matches!(self, Self::Indefinite)
    }

    #[inline]
    pub(crate) const fn is_positive(self) -> bool {
        match self {
            Self::Finite(t) => t > 0,
            Self::Indefinite => true,
        }
    }

    #[inline]
    pub(crate) fn add(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::Indefinite, _) | (_, Self::Indefinite) => Self::Indefinite,
            (Self::Finite(a), Self::Finite(b)) => Self::from_ticks(a.saturating_add(b)),
        }
    }

    #[inline]
    pub(crate) fn mul_i128(self, factor: i128) -> Self {
        match self {
            Self::Indefinite => {
                if factor == 0 {
                    Self::ZERO
                } else {
                    Self::Indefinite
                }
            }
            Self::Finite(t) => Self::from_ticks(t.saturating_mul(factor)),
        }
    }

    #[inline]
    pub(crate) fn ceil_div_positive(self, divisor: Self) -> Option<i128> {
        match (self, divisor) {
            (Self::Finite(a), Self::Finite(b)) if a > 0 && b > 0 => Some((a - 1) / b + 1),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn sub_finite(self, rhs: Self) -> Option<Self> {
        match (self, rhs) {
            (Self::Finite(a), Self::Finite(b)) => Some(Self::from_ticks(a.saturating_sub(b))),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn non_negative(self) -> Self {
        match self {
            Self::Finite(t) if t < 0 => Self::ZERO,
            other => other,
        }
    }

    #[inline]
    pub(crate) fn as_secs_f64(self) -> f64 {
        match self {
            Self::Finite(t) => (t as f64) / (TICKS_PER_SEC as f64),
            Self::Indefinite => f64::INFINITY,
        }
    }

    #[inline]
    pub(crate) fn as_secs_f32(self) -> f32 {
        match self {
            Self::Finite(t) => ((t as f64) / (TICKS_PER_SEC as f64)) as f32,
            Self::Indefinite => f32::INFINITY,
        }
    }

    /// Converts an `f64` second value into a bit-exact `SmilTime` (used at CSS/query boundaries),
    /// decomposing IEEE-754 `mant * 2^exp` in integer arithmetic (`mant * 5^21 * 2^(exp + 21)`)
    /// so exact values like `19.0` never pick up binary `1e21_f64` rounding drift.
    #[inline]
    pub(crate) fn from_secs_f64(secs: f64) -> Option<Self> {
        const FIVE_POW_21: u128 = 476_837_158_203_125;
        if secs.is_nan() {
            return None;
        }
        if secs.is_infinite() {
            return secs.is_sign_positive().then_some(Self::Indefinite);
        }
        if secs == 0.0 {
            return Some(Self::ZERO);
        }
        let max_u = MAX_FINITE_TICKS as u128;
        let max_s = (MAX_FINITE_TICKS / TICKS_PER_SEC) as f64;
        if secs >= max_s {
            return Some(Self::Finite(MAX_FINITE_TICKS));
        }
        if secs <= -max_s {
            return Some(Self::Finite(MIN_FINITE_TICKS));
        }
        let bits = secs.to_bits();
        let neg = (bits >> 63) != 0;
        let exp_bits = ((bits >> 52) & 0x7ff) as i32;
        let frac_bits = bits & ((1_u64 << 52) - 1);
        let (mant, exp2) = if exp_bits == 0 {
            (frac_bits, -1022 - 52)
        } else {
            ((1_u64 << 52) | frac_bits, exp_bits - 1023 - 52)
        };
        // `mant < 2^53` and `5^21 < 2^49`, so `mant * 5^21 < 2^102` fits in `u128` without overflow.
        let base = u128::from(mant) * FIVE_POW_21;
        let shift = exp2 + 21;
        let mag = if shift >= 0 {
            let lshift = shift as u32;
            if lshift >= 128 || base.leading_zeros() < lshift {
                max_u
            } else {
                (base << lshift).min(max_u)
            }
        } else {
            let rshift = shift.unsigned_abs();
            if rshift >= 128 {
                1
            } else {
                let q = base >> rshift;
                let round_up = ((base >> (rshift - 1)) & 1) != 0;
                let rounded = q.saturating_add(u128::from(round_up));
                if rounded == 0 {
                    1
                } else {
                    rounded.min(max_u)
                }
            }
        };
        let signed = if neg { -(mag as i128) } else { mag as i128 };
        Some(Self::Finite(signed))
    }

    /// Parses a SMIL/CSS clock value directly in base-10 into exact `i128` zeptoseconds.
    ///
    /// Supports `ms`, `s`, `min`, `h`, bare seconds, signed values, scientific notation,
    /// and `"indefinite"`.
    pub(crate) fn parse_clock(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        if s.eq_ignore_ascii_case("indefinite") {
            return Some(Self::Indefinite);
        }
        if s.contains(':') {
            return Self::parse_colon_clock(s);
        }
        let bytes = s.as_bytes();
        let (num_str, unit_scale, unit_exp): (&str, u128, i32) =
            if bytes.len() >= 3 && bytes[bytes.len() - 3..].eq_ignore_ascii_case(b"min") {
                (&s[..bytes.len() - 3], 60, 0)
            } else if bytes.len() >= 2 && bytes[bytes.len() - 2..].eq_ignore_ascii_case(b"ms") {
                (&s[..bytes.len() - 2], 1, -3)
            } else if bytes.last().is_some_and(|b| b.eq_ignore_ascii_case(&b's')) {
                (&s[..bytes.len() - 1], 1, 0)
            } else if bytes.last().is_some_and(|b| b.eq_ignore_ascii_case(&b'h')) {
                (&s[..bytes.len() - 1], 3600, 0)
            } else {
                (s, 1, 0)
            };
        let dec = parse_decimal(num_str)?;
        if dec.digits.is_empty() {
            return Some(Self::ZERO);
        }
        let ticks = scale_decimal_digits_to_u128(
            &dec.digits,
            dec.exp10.saturating_add(unit_exp).saturating_add(21),
            unit_scale,
        );
        let clamped = ticks.min(MAX_FINITE_TICKS as u128) as i128;
        let signed = if dec.neg { -clamped } else { clamped };
        Some(Self::Finite(signed))
    }

    /// Parses a finite SMIL clock value (`"indefinite"` returns `None`).
    pub(crate) fn parse_finite_clock(raw: &str) -> Option<Self> {
        Self::parse_clock(raw).filter(|t| t.is_finite())
    }

    /// Parses SMIL Full-clock-value (`HH:MM:SS(.frac)`) or Partial-clock-value (`MM:SS(.frac)`).
    fn parse_colon_clock(s: &str) -> Option<Self> {
        let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
            (true, r)
        } else if let Some(r) = s.strip_prefix('+') {
            (false, r)
        } else {
            (false, s)
        };
        let mut parts = rest.split(':');
        let p0 = parts.next()?;
        let p1 = parts.next()?;
        let p2 = parts.next();
        if parts.next().is_some() {
            return None;
        }
        let (hours, mins_str, secs_str) = match p2 {
            Some(ss) => {
                if p0.is_empty() || !p0.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let hh: u128 = p0.parse().unwrap_or(u128::MAX);
                (hh, p1, ss)
            }
            None => (0u128, p0, p1),
        };
        if mins_str.len() != 2 || !mins_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mins: u128 = mins_str.parse().ok()?;
        if mins >= 60 {
            return None;
        }
        let (sec_int_str, sec_frac_str) = match secs_str.split_once('.') {
            Some((a, b)) => {
                if b.is_empty() || !b.bytes().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                (a, Some(b))
            }
            None => (secs_str, None),
        };
        if sec_int_str.len() != 2 || !sec_int_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let secs: u128 = sec_int_str.parse().ok()?;
        if secs >= 60 {
            return None;
        }
        let whole_secs = hours
            .saturating_mul(3600)
            .saturating_add(mins.saturating_mul(60))
            .saturating_add(secs);
        let mut total_ticks = whole_secs.saturating_mul(TICKS_PER_SEC as u128);
        if let Some(frac) = sec_frac_str {
            let dec = parse_decimal(&format!("0.{frac}"))?;
            if !dec.digits.is_empty() {
                let frac_ticks = scale_decimal_digits_to_u128(
                    &dec.digits,
                    dec.exp10.saturating_add(21),
                    1,
                );
                total_ticks = total_ticks.saturating_add(frac_ticks);
            }
        }
        let clamped = total_ticks.min(MAX_FINITE_TICKS as u128) as i128;
        Some(Self::Finite(if neg { -clamped } else { clamped }))
    }

    /// Exact multiplication of a positive finite duration by a positive decimal string
    /// (e.g. `repeatCount="2.5"`), avoiding float rounding or digit truncation.
    pub(crate) fn mul_positive_decimal(self, raw_factor: &str) -> Option<Self> {
        let dec = parse_decimal(raw_factor.trim())?;
        if dec.neg || dec.digits.is_empty() {
            return None;
        }
        match self {
            Self::Indefinite => Some(Self::Indefinite),
            Self::Finite(base) if base <= 0 => Some(Self::ZERO),
            Self::Finite(base) => {
                let prod = scale_decimal_digits_to_u128(&dec.digits, dec.exp10, base as u128);
                let clamped = prod.min(MAX_FINITE_TICKS as u128) as i128;
                Some(Self::Finite(clamped))
            }
        }
    }

    /// Computes exact `(cycle_index, local_progress)` during an active SMIL interval
    /// using integer zeptosecond arithmetic before converting the in-cycle ratio to `f64`.
    pub(crate) fn active_cycle_progress(time: f32, begin: Self, simple_dur: Self) -> (i64, f64) {
        let (Self::Finite(b_ticks), Self::Finite(d_ticks)) = (begin, simple_dur) else {
            return (0, 0.0);
        };
        if d_ticks <= 0 {
            return (0, 0.0);
        }
        if time == begin.as_secs_f32() {
            return (0, 0.0);
        }
        let Self::Finite(t_ticks) = Self::from_f32_query(time) else {
            return (0, 0.0);
        };
        let elapsed_ticks = t_ticks.saturating_sub(b_ticks).max(0);
        let mut k = elapsed_ticks / d_ticks;
        let mut rem = elapsed_ticks % d_ticks;
        let cur_boundary = Self::Finite(
            b_ticks
                .saturating_add(d_ticks.saturating_mul(k))
                .clamp(-MAX_FINITE_TICKS, MAX_FINITE_TICKS),
        );
        let next_boundary = Self::Finite(
            b_ticks
                .saturating_add(d_ticks.saturating_mul(k.saturating_add(1)))
                .clamp(-MAX_FINITE_TICKS, MAX_FINITE_TICKS),
        );
        if next_boundary > cur_boundary
            && Self::reached_distinct_by_f32(time, cur_boundary, next_boundary)
        {
            k = k.saturating_add(1);
            rem = 0;
        }
        let cycle = k.clamp(0, i64::MAX as i128) as i64;
        let prog = ((rem as f64) / (d_ticks as f64)).clamp(0.0, 1.0);
        (cycle, prog)
    }

    /// Computes exact `(final_cycle_index, final_progress)` when an interval freezes at
    /// `active_dur` over simple duration `simple_dur`, with zero float-epsilon snapping.
    pub(crate) fn frozen_progress(active_dur: Self, simple_dur: Self) -> (i64, f64) {
        let (Self::Finite(act), Self::Finite(dur)) = (active_dur, simple_dur) else {
            return (0, 0.0);
        };
        if act <= 0 || dur <= 0 {
            return (0, 0.0);
        }
        let full = act / dur;
        let rem = act % dur;
        if rem == 0 {
            let cycle = (full - 1).clamp(0, i64::MAX as i128) as i64;
            (cycle, 1.0)
        } else {
            let cycle = full.clamp(0, i64::MAX as i128) as i64;
            let prog = ((rem as f64) / (dur as f64)).clamp(0.0, 1.0);
            (cycle, prog)
        }
    }

    /// Converts an `f32` query timestamp into exact ticks (for comparing against `SmilTime`).
    #[inline]
    pub(crate) fn from_f32_query(time: f32) -> Self {
        Self::from_secs_f64(f64::from(time)).unwrap_or(Self::ZERO)
    }

    /// Returns `true` when `time` (at public `f32` precision) has reached `target`.
    pub(crate) fn reached_by_f32(time: f32, target: Self) -> bool {
        let Self::Finite(_) = target else {
            return false;
        };
        let target64 = target.as_secs_f64();
        let time64 = f64::from(time);
        time64 >= target64
            || (time >= target.as_secs_f32()
                && (target64 - time64) <= f64::from(f32::EPSILON) * target64.abs().max(1.0))
    }

    /// Returns `true` when `time` (at public `f32` precision) has reached `target`,
    /// accounting for `f32` rounding ONLY when `target` is strictly later than `prev_boundary`
    /// at both exact `SmilTime` and `f32` precision.
    pub(crate) fn reached_distinct_by_f32(time: f32, prev_boundary: Self, target: Self) -> bool {
        if !target.is_finite() || !prev_boundary.is_finite() || target <= prev_boundary {
            return false;
        }
        let prev_f32 = prev_boundary.as_secs_f32();
        let target_f32 = target.as_secs_f32();
        if time == prev_f32 && target_f32 <= prev_f32 {
            return false;
        }
        let time_exact = Self::from_f32_query(time);
        if time_exact >= target {
            return true;
        }
        let target64 = target.as_secs_f64();
        let time64 = f64::from(time);
        target_f32 > prev_f32
            && time >= target_f32
            && (target64 - time64) <= f64::from(f32::EPSILON) * target64.abs().max(1.0)
    }

    /// Returns elapsed seconds (`f64`, non-negative) since `begin` at query `time: f32`.
    #[inline]
    pub(crate) fn elapsed_secs_f64(time: f32, begin: Self) -> f64 {
        if begin.is_finite() && time == begin.as_secs_f32() {
            0.0
        } else {
            (f64::from(time) - begin.as_secs_f64()).max(0.0)
        }
    }

    /// Computes a finite `f32` end timestamp strictly past `begin` when `active_dur > 0`
    /// that does not round down below `target` (or `begin`) under `ms` round-trip (`(e * 1000.0) / 1000.0`).
    pub(crate) fn distinct_finite_end_f32(begin: Self, active_dur: Self, end: Self) -> f32 {
        if !end.is_finite() {
            return 0.0;
        }
        let target = end.non_negative().as_secs_f32();
        let b = if begin.is_finite() {
            begin.non_negative().as_secs_f32()
        } else {
            0.0
        };
        if !target.is_finite() || !b.is_finite() {
            return f32::MAX;
        }
        let mut e = target;
        let needs_strict_after_begin = active_dur.is_positive() && begin.is_finite();
        while e.is_finite()
            && (((e * 1000.0) / 1000.0) < target
                || (needs_strict_after_begin && (e <= b || ((e * 1000.0) / 1000.0) <= b)))
        {
            let next = e.next_up();
            if !next.is_finite() {
                return e;
            }
            e = next;
        }
        e
    }
}

struct ParsedDecimal {
    neg: bool,
    /// Exact base-10 digits (`0..=9`) with leading and trailing zeros stripped.
    digits: Vec<u8>,
    /// Base-10 exponent such that `value = int(digits) * 10^exp10`.
    exp10: i32,
}

fn parse_decimal(s: &str) -> Option<ParsedDecimal> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0usize;
    let neg = match bytes[0] {
        b'-' => {
            i = 1;
            true
        }
        b'+' => {
            i = 1;
            false
        }
        _ => false,
    };
    if i >= bytes.len() {
        return None;
    }

    // Split optional exponent.
    let mut exp_pos = None;
    for (idx, &b) in bytes.iter().enumerate().skip(i) {
        if b == b'e' || b == b'E' {
            exp_pos = Some(idx);
            break;
        }
    }
    let mantissa = match exp_pos {
        Some(pos) => &bytes[i..pos],
        None => &bytes[i..],
    };
    let parsed_exp: i32 = if let Some(pos) = exp_pos {
        let exp_bytes = &bytes[pos + 1..];
        if exp_bytes.is_empty() {
            return None;
        }
        let mut j = 0usize;
        let exp_neg = match exp_bytes[0] {
            b'-' => {
                j = 1;
                true
            }
            b'+' => {
                j = 1;
                false
            }
            _ => false,
        };
        if j >= exp_bytes.len() || !exp_bytes[j..].iter().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut val: i32 = 0;
        for &b in &exp_bytes[j..] {
            val = val.saturating_mul(10).saturating_add(i32::from(b - b'0'));
            if val > 1_000_000_000 {
                val = 1_000_000_000;
            }
        }
        if exp_neg { -val } else { val }
    } else {
        0
    };

    if mantissa.is_empty() {
        return None;
    }
    let mut saw_dot = false;
    let mut saw_digit = false;
    let mut digits: Vec<u8> = Vec::with_capacity(mantissa.len());
    let mut frac_digits: i32 = 0;

    for &b in mantissa {
        if b == b'.' {
            if saw_dot {
                return None;
            }
            saw_dot = true;
            continue;
        }
        if !b.is_ascii_digit() {
            return None;
        }
        saw_digit = true;
        if saw_dot {
            frac_digits = frac_digits.saturating_add(1);
        }
        let d = b - b'0';
        if digits.is_empty() && d == 0 {
            continue;
        }
        digits.push(d);
    }
    if !saw_digit || (saw_dot && frac_digits == 0) {
        return None;
    }
    if digits.is_empty() {
        return Some(ParsedDecimal {
            neg: false,
            digits,
            exp10: 0,
        });
    }
    let mut trailing_zeros: i32 = 0;
    while digits.last() == Some(&0) {
        digits.pop();
        trailing_zeros = trailing_zeros.saturating_add(1);
    }
    Some(ParsedDecimal {
        neg,
        digits,
        exp10: parsed_exp
            .saturating_add(trailing_zeros)
            .saturating_sub(frac_digits),
    })
}

fn decimal_digit_len_u128(mut n: u128) -> i64 {
    let mut len = 0i64;
    while n > 0 {
        n /= 10;
        len += 1;
    }
    len.max(1)
}

/// Computes `round_half_up(int(digits) * scale * 10^exp10)` with exact arbitrary-precision
/// base-`10^9` integer arithmetic (zero truncation before rounding), saturating at
/// `MAX_FINITE_TICKS`, while clamping strictly positive sub-tick values up to `1`.
fn scale_decimal_digits_to_u128(digits: &[u8], mut exp10: i32, mut scale: u128) -> u128 {
    const BASE: u64 = 1_000_000_000;
    const BASE_U128: u128 = 1_000_000_000;

    if digits.is_empty() || scale == 0 {
        return 0;
    }
    let max_u = MAX_FINITE_TICKS as u128;
    while scale.is_multiple_of(10) {
        scale /= 10;
        exp10 = exp10.saturating_add(1);
    }

    // O(1) magnitude bounds before allocating big-int limbs.
    let n_digits = digits.len() as i64;
    let s_digits = decimal_digit_len_u128(scale);
    let min_log10 = (n_digits - 1) + (s_digits - 1) + i64::from(exp10);
    let max_log10 = n_digits + s_digits + i64::from(exp10);
    if min_log10 >= 34 {
        return max_u;
    }
    if max_log10 <= -1 {
        return 1;
    }

    // Pack `digits` (MSB-first) into little-endian base-10^9 limbs.
    let mut a_limbs: Vec<u32> = Vec::with_capacity(digits.len().div_ceil(9));
    let mut end = digits.len();
    while end > 0 {
        let start = end.saturating_sub(9);
        let mut chunk: u32 = 0;
        for &d in &digits[start..end] {
            chunk = chunk * 10 + u32::from(d);
        }
        a_limbs.push(chunk);
        end = start;
    }

    // Pack `scale` into little-endian base-10^9 limbs (at most 5 limbs for u128).
    let mut b_limbs: Vec<u32> = Vec::with_capacity(5);
    let mut s_rem = scale;
    while s_rem > 0 {
        b_limbs.push((s_rem % BASE_U128) as u32);
        s_rem /= BASE_U128;
    }

    // Exact product `prod = int(digits) * scale` in base-10^9 limbs.
    let mut prod: Vec<u32> = vec![0; a_limbs.len() + b_limbs.len()];
    for (i, &a) in a_limbs.iter().enumerate() {
        let mut carry: u64 = 0;
        let a64 = u64::from(a);
        for (j, &b) in b_limbs.iter().enumerate() {
            let cur = u64::from(prod[i + j]) + a64 * u64::from(b) + carry;
            prod[i + j] = (cur % BASE) as u32;
            carry = cur / BASE;
        }
        let mut idx = i + b_limbs.len();
        while carry > 0 {
            let cur = u64::from(prod[idx]) + carry;
            prod[idx] = (cur % BASE) as u32;
            carry = cur / BASE;
            idx += 1;
        }
    }
    while prod.last() == Some(&0) {
        prod.pop();
    }
    if prod.is_empty() {
        return 0;
    }

    if exp10 >= 0 {
        let mut val: u128 = 0;
        for &limb in prod.iter().rev() {
            val = match val
                .checked_mul(BASE_U128)
                .and_then(|v| v.checked_add(u128::from(limb)))
            {
                Some(v) if v <= max_u => v,
                _ => return max_u,
            };
        }
        let mut e = exp10 as u32;
        while e > 0 {
            let step = e.min(18);
            let factor = 10_u128.pow(step);
            val = match val.checked_mul(factor) {
                Some(v) if v <= max_u => v,
                _ => return max_u,
            };
            e -= step;
        }
        val.min(max_u)
    } else {
        let neg_e = exp10.unsigned_abs() as usize;
        // Exact tenths digit at 10^(neg_e - 1) decides round-half-up with zero truncation error.
        let half_pos = neg_e - 1;
        let half_limb = prod.get(half_pos / 9).copied().unwrap_or(0);
        let half_digit = (half_limb / 10_u32.pow((half_pos % 9) as u32)) % 10;
        let round_up = half_digit >= 5;

        // Extract integer quotient `floor(prod / 10^neg_e)` directly from base-10^9 limbs.
        let q_limb_start = neg_e / 9;
        let q_rem_shift = (neg_e % 9) as u32;
        let q_div = 10_u128.pow(q_rem_shift);
        let q_mul = BASE_U128 / q_div;

        let mut val: u128 = 0;
        if q_limb_start < prod.len() {
            for idx in (q_limb_start..prod.len()).rev() {
                let limb = u128::from(prod[idx]);
                if idx == q_limb_start {
                    val = match val
                        .checked_mul(q_mul)
                        .and_then(|v| v.checked_add(limb / q_div))
                    {
                        Some(v) if v <= max_u => v,
                        _ => return max_u,
                    };
                } else {
                    val = match val
                        .checked_mul(BASE_U128)
                        .and_then(|v| v.checked_add(limb))
                    {
                        Some(v) if v <= max_u => v,
                        _ => return max_u,
                    };
                }
            }
        }
        if round_up {
            val = val.saturating_add(1);
        }
        if val == 0 {
            1
        } else {
            val.min(max_u)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_decimal_arithmetic_and_ordering() {
        let a = SmilTime::parse_clock("0.1s").unwrap();
        let b = SmilTime::parse_clock("0.2s").unwrap();
        let c = SmilTime::parse_clock("0.3s").unwrap();
        assert_eq!(a.add(b), c);

        let m1 = SmilTime::parse_clock("100ms").unwrap();
        let m2 = SmilTime::parse_clock("200ms").unwrap();
        let m3 = SmilTime::parse_clock("300ms").unwrap();
        assert_eq!(m1, a);
        assert_eq!(m1.add(m2), m3);
        assert_eq!(m3, c);

        let s32 = SmilTime::parse_clock("32s").unwrap();
        let us1 = SmilTime::parse_clock("1e-6s").unwrap();
        assert_eq!(s32.add(us1).sub_finite(s32), Some(us1));

        let s1 = SmilTime::parse_clock("1s").unwrap();
        let zs10 = SmilTime::parse_clock("1e-20s").unwrap();
        assert!(s1.add(zs10) > s1);

        // R39-02: 0s and 1e-16s are distinct exact instants.
        let tiny = SmilTime::parse_clock("1e-16s").unwrap();
        assert!(tiny > SmilTime::ZERO);

        // Indefinite is strictly greater than every finite timestamp.
        assert!(SmilTime::Indefinite > SmilTime::Finite(MAX_FINITE_TICKS));

        // Units `min` and `h`.
        assert_eq!(
            SmilTime::parse_clock("1.5min"),
            SmilTime::parse_clock("90s")
        );
        assert_eq!(SmilTime::parse_clock("0.5h"), SmilTime::parse_clock("1800s"));

        // Exact repeat multiplication.
        assert_eq!(
            SmilTime::parse_clock("0.2s")
                .unwrap()
                .mul_positive_decimal("1.5"),
            SmilTime::parse_clock("0.3s")
        );
    }

    #[test]
    fn huge_clock_values_saturate_finitely_without_f32_overflow() {
        let huge = SmilTime::parse_clock("4e38s").unwrap();
        assert_eq!(huge, SmilTime::Finite(MAX_FINITE_TICKS));
        let end = SmilTime::distinct_finite_end_f32(huge, SmilTime::ONE_SEC, huge.add(SmilTime::ONE_SEC));
        assert!(end.is_finite());
        assert!(end > 0.0);
    }

    #[test]
    fn sub_zeptosecond_positive_durations_stay_strictly_positive() {
        let tiny = SmilTime::parse_clock("1e-30s").unwrap();
        assert_eq!(tiny, SmilTime::Finite(1));
        assert!(SmilTime::ONE_SEC.add(tiny) > SmilTime::ONE_SEC);
    }

    #[test]
    fn frozen_progress_is_exact_without_epsilon() {
        let dur = SmilTime::parse_clock("0.3s").unwrap();
        let act = dur.mul_positive_decimal("3").unwrap();
        assert_eq!(SmilTime::frozen_progress(act, dur), (2, 1.0));

        let tiny = SmilTime::parse_clock("0.5e-6s").unwrap();
        let one = SmilTime::ONE_SEC;
        let (cyc, prog) = SmilTime::frozen_progress(tiny, one);
        assert_eq!(cyc, 0);
        assert!((prog - 5e-7).abs() < 1e-12);

        // R40-10: High-precision repeatCount multiplication must round once on the exact 256-bit product.
        let dur_hi = SmilTime::parse_clock("1.000000000000000000001s").unwrap();
        assert_eq!(dur_hi, SmilTime::Finite(TICKS_PER_SEC + 1));
        let act_hi = dur_hi
            .mul_positive_decimal("1.000000000000000000001")
            .unwrap();
        assert_eq!(act_hi, SmilTime::Finite(TICKS_PER_SEC + 2));
        let (hi_cyc, hi_prog) = SmilTime::frozen_progress(act_hi, dur_hi);
        assert_eq!(hi_cyc, 1);
        assert!(hi_prog < 1e-15);

        // R41-09: >34-digit decimal repeatCount straddling the exact 0.5-tick boundary on dur=3s.
        let dur3 = SmilTime::parse_clock("3s").unwrap();
        let rc_above = format!("1.{}1{}7", "0".repeat(21), "6".repeat(11));
        assert_eq!(
            dur3.mul_positive_decimal(&rc_above),
            Some(SmilTime::Finite(3 * TICKS_PER_SEC + 1))
        );
        let rc_below = format!("1.{}1{}6", "0".repeat(21), "6".repeat(11));
        assert_eq!(
            dur3.mul_positive_decimal(&rc_below),
            Some(SmilTime::Finite(3 * TICKS_PER_SEC))
        );

        // R42-06: Exact integer seconds via `from_secs_f64(19.0)` have zero `1e21_f64` drift.
        assert_eq!(
            SmilTime::from_secs_f64(19.0),
            Some(SmilTime::Finite(19 * TICKS_PER_SEC))
        );
        let tiny_period = SmilTime::parse_clock("0.00000000000001s").unwrap();
        let (_, prog) = SmilTime::active_cycle_progress(19.0, SmilTime::ZERO, tiny_period);
        assert_eq!(prog, 0.0);
    }
}
