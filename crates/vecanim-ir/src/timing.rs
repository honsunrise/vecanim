//! `#![no_std]` animation timing, easing, and playback mode primitives.

use crate::math::{cbrtf, fabsf, roundf};

/// Time-easing curve applied to a transition progress value in `0.0..=1.0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Easing {
    /// Constant rate (`f(x) = x`).
    Linear,
    /// Cubic ease-out (`1 - (1 - x)^3`).
    EaseOutCubic,
    /// CSS-compatible cubic Bézier curve `(x1, y1, x2, y2)` solved monotonically in `x`.
    CubicBezier(f32, f32, f32, f32),
}

impl Easing {
    /// Evaluates the easing curve at normalized progress `x` (clamped to `0.0..=1.0`).
    pub fn evaluate(self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Self::Linear => x,
            Self::EaseOutCubic => {
                let inv = 1.0 - x;
                1.0 - inv * inv * inv
            },
            Self::CubicBezier(x1, y1, x2, y2) => solve_cubic_bezier(x, x1, y1, x2, y2),
        }
    }

    /// Computes normalized time `x` in `0.0..=1.0` whose [`Self::evaluate`] output matches `y`.
    pub fn invert(self, y: f32) -> f32 {
        if !y.is_finite() {
            return if y.is_sign_positive() { 1.0 } else { 0.0 };
        }
        match self {
            Self::Linear => y.clamp(0.0, 1.0),
            Self::EaseOutCubic => {
                let y = y.clamp(0.0, 1.0);
                (1.0 - cbrtf(1.0 - y)).clamp(0.0, 1.0)
            },
            Self::CubicBezier(x1, y1, x2, y2) => {
                if (y <= 0.0 && y1 >= 0.0 && y2 >= 0.0) || (y >= 1.0 && y1 <= 1.0 && y2 <= 1.0) {
                    return y.clamp(0.0, 1.0);
                }
                let y64 = f64::from(y);
                let y1_64 = f64::from(y1);
                let y2_64 = f64::from(y2);
                let eval_by = |t: f64| -> f64 {
                    let u = 1.0 - t;
                    3.0 * u * u * t * y1_64 + 3.0 * u * t * t * y2_64 + t * t * t
                };
                let eval_bx = |t: f64| -> f32 {
                    let u = 1.0 - t;
                    let bx = 3.0 * u * u * t * f64::from(x1) + 3.0 * u * t * t * f64::from(x2) + t * t * t;
                    (bx as f32).clamp(0.0, 1.0)
                };
                // Fast monotonic path when y1, y2 are inside [0, 1] and y is in [0, 1].
                if (0.0..=1.0).contains(&y) && y1 >= 0.0 && y2 >= 0.0 && y1 <= 1.0 && y2 <= 1.0 {
                    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
                    for _ in 0..64 {
                        let t = (lo + hi) * 0.5;
                        let by = eval_by(t);
                        if by == y64 {
                            return eval_bx(t);
                        }
                        if by < y64 {
                            lo = t;
                        } else {
                            hi = t;
                        }
                    }
                    return eval_bx((lo + hi) * 0.5);
                }
                // Overshoot / non-monotonic curve: bracket any crossing of `by(t) == y64`,
                // or fall back to the parameter `t` achieving the closest value to `y64`.
                let mut best_t = if y <= 0.0 { 0.0_f64 } else { 1.0_f64 };
                let mut best_err = libm::fabs(eval_by(best_t) - y64);
                let mut prev_t = 0.0_f64;
                let mut prev_d = eval_by(0.0) - y64;
                for step in 1..=64 {
                    let cur_t = step as f64 / 64.0;
                    let cur_d = eval_by(cur_t) - y64;
                    let err = libm::fabs(cur_d);
                    if err < best_err {
                        best_err = err;
                        best_t = cur_t;
                    }
                    if (prev_d <= 0.0 && cur_d >= 0.0) || (prev_d >= 0.0 && cur_d <= 0.0) {
                        let inc = cur_d >= prev_d;
                        let (mut lo, mut hi) = (prev_t, cur_t);
                        for _ in 0..56 {
                            let mid = (lo + hi) * 0.5;
                            let md = eval_by(mid) - y64;
                            if md == 0.0 {
                                return eval_bx(mid);
                            }
                            if (md < 0.0) == inc {
                                lo = mid;
                            } else {
                                hi = mid;
                            }
                        }
                        return eval_bx((lo + hi) * 0.5);
                    }
                    prev_t = cur_t;
                    prev_d = cur_d;
                }
                // Refine closest extremum via golden-section search in [best_t - 1/64, best_t + 1/64].
                let mut a = (best_t - 1.0 / 64.0).max(0.0);
                let mut b = (best_t + 1.0 / 64.0).min(1.0);
                for _ in 0..48 {
                    let m1 = a + (b - a) / 3.0;
                    let m2 = b - (b - a) / 3.0;
                    if libm::fabs(eval_by(m1) - y64) < libm::fabs(eval_by(m2) - y64) {
                        b = m2;
                    } else {
                        a = m1;
                    }
                }
                eval_bx(0.5 * (a + b))
            },
        }
    }
}

/// Solves a CSS/Lottie `cubic-bezier(x1, y1, x2, y2)` curve monotonically for input `x`.
pub fn solve_cubic_bezier(x: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    solve_cubic_bezier_f64(f64::from(x), x1, y1, x2, y2)
}

pub(crate) fn solve_cubic_bezier_f64(x64: f64, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    if x64 <= 0.0 {
        return 0.0;
    }
    if x64 >= 1.0 {
        return 1.0;
    }
    if fabsf(x1 - y1) < 1e-6 && fabsf(x2 - y2) < 1e-6 {
        return x64 as f32;
    }
    let x1_64 = f64::from(x1);
    let x2_64 = f64::from(x2);
    // Cubic polynomial coefficients for B_x(t) = ((ax*t + bx)*t + cx)*t.
    let cx = 3.0 * x1_64;
    let bx_c = 3.0 * (x2_64 - x1_64) - cx;
    let ax = 1.0 - cx - bx_c;

    // Safeguarded Newton-Raphson in f64 with bisection fallback: reaches 1e-12 accuracy in
    // 4-6 iterations (vs 56 bisection steps) while staying strictly bracketed on steep curves.
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    let mut t = x64;
    for _ in 0..56 {
        let bx = ((ax * t + bx_c) * t + cx) * t;
        let err = bx - x64;
        let deriv = (3.0 * ax * t + 2.0 * bx_c) * t + cx;
        if err == 0.0 || (deriv > 0.0 && libm::fabs(err) <= 1e-12 * deriv) {
            break;
        }
        if err < 0.0 {
            lo = t;
        } else {
            hi = t;
        }
        if hi - lo <= 1e-12 {
            t = (lo + hi) * 0.5;
            break;
        }
        let next = if deriv > 1e-9 { t - err / deriv } else { -1.0 };
        t = if next > lo && next < hi {
            next
        } else {
            (lo + hi) * 0.5
        };
    }
    let s = 1.0 - t;
    let y = 3.0 * s * s * t * f64::from(y1) + 3.0 * s * t * t * f64::from(y2) + t * t * t;
    y as f32
}

/// How an animated asset progresses when its active signal toggles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PlaybackMode {
    /// Advances toward the final frame while active; returns to rest when inactive.
    Reversible {
        /// Forward transition duration in milliseconds.
        forward_ms: f32,
        /// Return transition duration in milliseconds.
        reverse_ms: f32,
        /// Easing applied while advancing forward.
        forward_easing: Easing,
        /// Easing applied while reversing back to rest.
        reverse_easing: Easing,
    },
    /// Plays dedicated forward (`0..forward_count`) and return (`forward_count..frame_count`) phases.
    Phased {
        /// Forward transition duration in milliseconds.
        forward_ms: f32,
        /// Return transition duration in milliseconds.
        reverse_ms: f32,
        /// Number of frames belonging to the forward sequence.
        forward_count: usize,
    },
    /// Plays one complete cycle whenever triggered, then settles.
    OneShot {
        /// Cycle duration in milliseconds.
        duration_ms: f32,
        /// Whether to snap back to frame 0 after finishing.
        reset_on_end: bool,
    },
    /// Repeats continuously while active.
    Loop {
        /// Single-cycle duration in milliseconds.
        duration_ms: f32,
    },
    /// Plays a one-time intro (`0..intro_frames`) followed by a steady-state loop.
    IntroLoop {
        /// One-time intro duration in milliseconds.
        intro_ms: f32,
        /// Steady-state loop cycle duration in milliseconds.
        loop_ms: f32,
        /// Number of frames belonging to the one-time intro sequence.
        intro_frames: usize,
    },
}

/// Timing and sampling specification for a frame-sequenced animation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnimationSpec {
    /// Scheduling strategy when `active` changes.
    pub mode: PlaybackMode,
    /// Number of sampled frames in the sequence (at least 2).
    pub frame_count: usize,
}

impl AnimationSpec {
    /// Creates a new specification, clamping `frame_count` to at least 2.
    pub const fn new(mode: PlaybackMode, frame_count: usize) -> Self {
        Self {
            mode,
            frame_count: if frame_count < 2 { 2 } else { frame_count },
        }
    }

    /// Cycle duration in milliseconds for one forward pass (or intro + one loop cycle).
    pub const fn duration_ms(self) -> f32 {
        match self.mode {
            PlaybackMode::Reversible { forward_ms, .. } | PlaybackMode::Phased { forward_ms, .. } => {
                forward_ms
            },
            PlaybackMode::OneShot { duration_ms, .. } | PlaybackMode::Loop { duration_ms } => duration_ms,
            PlaybackMode::IntroLoop {
                intro_ms, loop_ms, ..
            } => intro_ms + loop_ms,
        }
    }

    /// Whether the animation repeats continuously while active.
    pub const fn loops(self) -> bool {
        matches!(self.mode, PlaybackMode::Loop { .. } | PlaybackMode::IntroLoop { .. })
    }
}

/// Loop vs single-trigger playback mode override.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RepeatMode {
    /// Uses the animation's native default (`Loop` for spinners, `Once` for gesture icons).
    #[default]
    Auto,
    /// Plays one cycle when triggered.
    Once,
    /// Repeats continuously while active.
    Loop,
}

impl RepeatMode {
    /// Parses `"auto"`, `"once"`/`"trigger"`, or `"loop"`/`"infinite"` without allocating.
    pub fn parse(raw: &str) -> Self {
        let t = raw.trim();
        if t.eq_ignore_ascii_case("once") || t.eq_ignore_ascii_case("trigger") {
            Self::Once
        } else if t.eq_ignore_ascii_case("loop") || t.eq_ignore_ascii_case("infinite") {
            Self::Loop
        } else {
            Self::Auto
        }
    }

    /// Returns the canonical string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Once => "once",
            Self::Loop => "loop",
        }
    }
}

/// User-configurable playback parameters for frame-sequenced animations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackOptions {
    /// Loop vs single-trigger override.
    pub repeat: RepeatMode,
    /// Playback speed multiplier (clamped to `0.1..=4.0`, default `1.0`).
    pub speed: f32,
    /// Normalized start frame in `0.0..=1.0` (default `0.0`).
    pub start_frame: f32,
    /// Normalized end frame in `0.0..=1.0` (default `1.0`).
    pub end_frame: f32,
}

impl Default for PlaybackOptions {
    fn default() -> Self {
        Self {
            repeat: RepeatMode::Auto,
            speed: 1.0,
            start_frame: 0.0,
            end_frame: 1.0,
        }
    }
}

impl PlaybackOptions {
    /// Returns true when all options match default uncustomized playback.
    pub fn is_default(self) -> bool {
        self.repeat == RepeatMode::Auto
            && fabsf(self.speed - 1.0) <= 1e-6
            && self.start_frame <= 1e-6
            && self.end_frame >= 1.0 - 1e-6
    }

    /// Clamped speed multiplier in `0.1..=4.0`.
    pub fn clamped_speed(self) -> f32 {
        if self.speed.is_finite() {
            self.speed.clamp(0.1, 4.0)
        } else {
            1.0
        }
    }

    /// Resolves whether playback loops continuously given the animation's native `spec`.
    pub fn effective_loops(self, spec: AnimationSpec) -> bool {
        match self.repeat {
            RepeatMode::Auto => spec.loops(),
            RepeatMode::Once => false,
            RepeatMode::Loop => true,
        }
    }

    /// Resolves clamped inclusive `(start_idx, end_idx)` bounds within `0..frame_count`.
    pub fn frame_bounds(self, frame_count: usize) -> (usize, usize) {
        let last = frame_count.saturating_sub(1);
        if last == 0 {
            return (0, 0);
        }
        let s = if self.start_frame.is_finite() {
            self.start_frame.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let e = if self.end_frame.is_finite() {
            self.end_frame.clamp(s, 1.0)
        } else {
            1.0
        };
        let lo = roundf(s * last as f32) as usize;
        let hi = roundf(e * last as f32) as usize;
        (lo.min(last), hi.max(lo).min(last))
    }

    /// Computes effective pass duration in seconds using piecewise phase-aware clipping rules.
    pub fn effective_duration_secs(self, spec: AnimationSpec) -> f32 {
        let clipped = clip_playback_spec(spec, self).0;
        let ms = match clipped.mode {
            PlaybackMode::Phased {
                forward_ms,
                reverse_ms,
                forward_count,
            } => {
                if clipped.frame_count > forward_count {
                    forward_ms + reverse_ms
                } else {
                    forward_ms
                }
            },
            _ => clipped.duration_ms(),
        };
        (ms / 1000.0).max(0.05)
    }
}

/// Resting pose anchor within a sampled animation sequence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RestAnchor {
    /// Resting pose sits at frame `0`.
    Start,
    /// Resting pose sits at the final frame.
    End,
    /// Resting pose sits at a normalized phase inside a looping cycle (`0.0..=1.0`).
    LoopPhase(f32),
}

fn reversible_clipped_pass_secs(phase_ms: f32, total_frames: usize, lo: usize, hi: usize, speed: f32) -> f32 {
    let last_idx = total_frames.saturating_sub(1).max(1);
    let span_ratio = ((hi.saturating_sub(lo)).max(1) as f32 / last_idx as f32).clamp(0.05, 1.0);
    ((phase_ms / 1000.0).max(0.05) * span_ratio / speed.max(1e-4)).max(0.05)
}

fn phased_clipped_raw_ms(
    forward_ms: f32,
    reverse_ms: f32,
    forward_count: usize,
    total_frames: usize,
    lo: usize,
    hi: usize,
    loops: bool,
) -> f32 {
    let fwd_ms = forward_ms.max(50.0);
    let rev_ms = reverse_ms.max(50.0);
    let fwd_total = forward_count.clamp(1, total_frames.max(1));
    if loops {
        let rev_total = total_frames.saturating_sub(fwd_total).max(1);
        let fwd_in = (hi + 1).min(fwd_total).saturating_sub(lo);
        let rev_in = (hi + 1).saturating_sub(lo.max(fwd_total));
        fwd_ms * (fwd_in as f32 / fwd_total as f32) + rev_ms * (rev_in as f32 / rev_total as f32)
    } else {
        let last = total_frames.saturating_sub(1);
        let fwd_last = fwd_total.saturating_sub(1).min(last);
        let fwd_span_in = hi.min(fwd_last).saturating_sub(lo);
        let rev_span_total = total_frames.saturating_sub(fwd_total);
        let rev_span_in = hi.saturating_sub(lo.max(fwd_last));
        let fwd_part = if fwd_last > 0 {
            fwd_ms * (fwd_span_in as f32 / fwd_last as f32)
        } else {
            0.0
        };
        let rev_part = if rev_span_total > 0 {
            rev_ms * (rev_span_in as f32 / rev_span_total as f32)
        } else {
            0.0
        };
        fwd_part + rev_part
    }
}

/// Computes the clipped [`AnimationSpec`] and whether `IntroLoop`'s loop segment should repeat.
pub fn clip_playback_spec(spec: AnimationSpec, playback: PlaybackOptions) -> (AnimationSpec, bool) {
    let total_frames = spec.frame_count;
    let (lo, hi) = playback.frame_bounds(total_frames);
    let clipped_count = (hi.saturating_sub(lo) + 1).max(2);
    let loops = playback.effective_loops(spec);
    let speed = playback.clamped_speed();
    let mode = match spec.mode {
        PlaybackMode::IntroLoop {
            intro_ms,
            loop_ms,
            intro_frames,
        } => {
            if lo < intro_frames && hi >= intro_frames {
                let rem_intro = intro_frames - lo;
                let rem_loop = (hi - intro_frames) + 1;
                let orig_loop = total_frames.saturating_sub(intro_frames).max(1);
                let scaled_intro =
                    (intro_ms * (rem_intro as f32 / intro_frames.max(1) as f32) / speed).max(50.0);
                let scaled_loop = (loop_ms * (rem_loop as f32 / orig_loop as f32) / speed).max(50.0);
                PlaybackMode::IntroLoop {
                    intro_ms: scaled_intro,
                    loop_ms: scaled_loop,
                    intro_frames: rem_intro,
                }
            } else if hi < intro_frames {
                let rem_intro = (hi - lo) + 1;
                let seg_ms = (intro_ms * (rem_intro as f32 / intro_frames.max(1) as f32) / speed).max(50.0);
                if loops {
                    PlaybackMode::Loop { duration_ms: seg_ms }
                } else {
                    PlaybackMode::OneShot {
                        duration_ms: seg_ms,
                        reset_on_end: false,
                    }
                }
            } else {
                let rem_loop = (hi - lo) + 1;
                let orig_loop = total_frames.saturating_sub(intro_frames).max(1);
                let seg_ms = (loop_ms * (rem_loop as f32 / orig_loop as f32) / speed).max(50.0);
                if loops {
                    PlaybackMode::Loop { duration_ms: seg_ms }
                } else {
                    PlaybackMode::OneShot {
                        duration_ms: seg_ms,
                        reset_on_end: false,
                    }
                }
            }
        },
        PlaybackMode::Phased {
            forward_ms,
            reverse_ms,
            forward_count,
        } => {
            if matches!(playback.repeat, RepeatMode::Auto) && lo == 0 && hi == total_frames.saturating_sub(1)
            {
                PlaybackMode::Phased {
                    forward_ms: (forward_ms.max(50.0) / speed).max(50.0),
                    reverse_ms: (reverse_ms.max(50.0) / speed).max(50.0),
                    forward_count,
                }
            } else {
                let raw_ms =
                    phased_clipped_raw_ms(forward_ms, reverse_ms, forward_count, total_frames, lo, hi, loops);
                let dur_ms = (raw_ms / speed).max(50.0);
                if loops {
                    PlaybackMode::Loop { duration_ms: dur_ms }
                } else {
                    PlaybackMode::OneShot {
                        duration_ms: dur_ms,
                        reset_on_end: false,
                    }
                }
            }
        },
        PlaybackMode::Reversible {
            forward_ms,
            reverse_ms,
            forward_easing,
            reverse_easing,
        } => {
            let fwd_ms = reversible_clipped_pass_secs(forward_ms, total_frames, lo, hi, speed) * 1000.0;
            let rev_ms = reversible_clipped_pass_secs(reverse_ms, total_frames, lo, hi, speed) * 1000.0;
            match playback.repeat {
                RepeatMode::Auto => PlaybackMode::Reversible {
                    forward_ms: fwd_ms,
                    reverse_ms: rev_ms,
                    forward_easing,
                    reverse_easing,
                },
                RepeatMode::Loop => PlaybackMode::Loop { duration_ms: fwd_ms },
                RepeatMode::Once => PlaybackMode::OneShot {
                    duration_ms: fwd_ms,
                    reset_on_end: false,
                },
            }
        },
        _ => {
            let base_secs = (spec.duration_ms() / 1000.0).max(0.0);
            let span_ratio = if loops {
                let total = total_frames.max(1);
                ((hi.saturating_sub(lo) + 1) as f32 / total as f32).min(1.0)
            } else {
                let last = total_frames.saturating_sub(1).max(1);
                ((hi.saturating_sub(lo)).max(1) as f32 / last as f32).min(1.0)
            };
            let dur_ms = (base_secs * span_ratio / speed).max(0.05) * 1000.0;
            let reset_on_end = matches!(
                spec.mode,
                PlaybackMode::OneShot {
                    reset_on_end: true,
                    ..
                }
            ) && lo == 0
                && hi + 1 >= total_frames;
            if loops {
                PlaybackMode::Loop { duration_ms: dur_ms }
            } else {
                PlaybackMode::OneShot {
                    duration_ms: dur_ms,
                    reset_on_end,
                }
            }
        },
    };
    (AnimationSpec::new(mode, clipped_count), loops)
}
