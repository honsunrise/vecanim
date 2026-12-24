//! `#![no_std]` interactive puppet controllers: smooth gaze/pointer tracking, organic auto-blink,
//! breathing wave, and lip-sync envelope.

use libm::{expf, sinf};

/// Configuration for automatic periodic eye blinking.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlinkConfig {
    /// Whether automatic blinking is active.
    pub enabled: bool,
    /// Base interval between blinks in seconds (modulated deterministically for natural cadence).
    pub interval_secs: f32,
    /// Total close + open blink duration in seconds.
    pub blink_duration_secs: f32,
}

impl Default for BlinkConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: 3.6,
            blink_duration_secs: 0.16,
        }
    }
}

/// Configuration for subtle idle breathing oscillation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BreathConfig {
    /// Whether idle breathing is active.
    pub enabled: bool,
    /// Breathing frequency in Hz (default `0.28 Hz` ~ 3.6s cycle).
    pub frequency_hz: f32,
}

impl Default for BreathConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            frequency_hz: 0.28,
        }
    }
}

/// Smooth `#![no_std]` interactive controllers driving standard puppet parameters (`Head::YawPitch`,
/// `Eye::Gaze`, `Eye::Blink`, `Mouth::Open`, `Body::Sway`, `Breath`).
#[derive(Clone, Copy, Debug)]
pub struct AutoControllers {
    /// Target normalized pointer / gaze coordinates in `-1.0..=1.0` (`+X` right, `+Y` down).
    pub target_gaze: [f32; 2],
    /// Smoothed current gaze coordinates in `-1.0..=1.0`.
    pub smooth_gaze: [f32; 2],
    /// Exponential damping speed for gaze tracking (1/s).
    pub gaze_smoothing: f32,
    /// Target mouth openness in `0.0..=1.0`.
    pub target_mouth: f32,
    /// Smoothed mouth openness in `0.0..=1.0`.
    pub smooth_mouth: f32,
    /// Manual blink closure override (`0.0..=1.0`) applied directly when `blink.enabled == false`
    /// or combined via `max` with automatic blinks.
    pub manual_blink: f32,
    /// Optional manual breathing phase override (`-1.0..=1.0`) applied when `breath.enabled == false`.
    pub manual_breath: Option<f32>,
    /// Automatic blink settings.
    pub blink: BlinkConfig,
    /// Automatic breathing settings.
    pub breath: BreathConfig,
    /// Current blink closure factor (`0.0` = eyes open, `1.0` = eyes closed).
    pub blink_closed: f32,
    /// Current breathing phase value in `-1.0..=1.0`.
    pub breath_wave: f32,
    auto_blink_closed: f32,
    elapsed_secs: f32,
    blink_timer: f32,
    blink_cycle: u32,
}

impl Default for AutoControllers {
    fn default() -> Self {
        Self {
            target_gaze: [0.0, 0.0],
            smooth_gaze: [0.0, 0.0],
            gaze_smoothing: 10.0,
            target_mouth: 0.0,
            smooth_mouth: 0.0,
            manual_blink: 0.0,
            manual_breath: None,
            blink: BlinkConfig::default(),
            breath: BreathConfig::default(),
            blink_closed: 0.0,
            breath_wave: 0.0,
            auto_blink_closed: 0.0,
            elapsed_secs: 0.0,
            blink_timer: 0.0,
            blink_cycle: 0,
        }
    }
}

impl AutoControllers {
    /// Sets the target look-at / pointer coordinate in normalized `-1.0..=1.0` space.
    #[inline]
    pub fn set_gaze(&mut self, nx: f32, ny: f32) {
        let sx = if nx.is_finite() { nx.clamp(-1.0, 1.0) } else { 0.0 };
        let sy = if ny.is_finite() { ny.clamp(-1.0, 1.0) } else { 0.0 };
        self.target_gaze = [sx, sy];
    }

    /// Sets the target mouth openness in `0.0..=1.0`.
    #[inline]
    pub fn set_mouth(&mut self, open: f32) {
        self.target_mouth = if open.is_finite() {
            open.clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    /// Sets the manual eye-blink closure override in `0.0..=1.0`.
    #[inline]
    pub fn set_blink(&mut self, closed: f32) {
        self.manual_blink = if closed.is_finite() {
            closed.clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    /// Snaps smoothed gaze, mouth, and manual blink/breath values immediately to their targets
    /// without advancing automatic timers (useful when scrubbing controls while paused).
    #[inline]
    pub fn snap_manual_targets(&mut self) {
        self.smooth_gaze = self.target_gaze;
        self.smooth_mouth = self.target_mouth;
        if !self.blink.enabled {
            self.blink_closed = self.manual_blink;
        } else {
            self.blink_closed = self.auto_blink_closed.max(self.manual_blink);
        }
        if !self.breath.enabled {
            self.breath_wave = self.manual_breath.unwrap_or(0.0).clamp(-1.0, 1.0);
        }
    }

    /// Advances all controllers by `dt_secs`.
    pub fn step(&mut self, dt_secs: f32) {
        if !dt_secs.is_finite() {
            return;
        }
        let dt = dt_secs.clamp(0.0, 0.1);
        self.elapsed_secs += dt;

        let alpha = 1.0 - expf(-dt * self.gaze_smoothing.max(0.5));
        self.smooth_gaze[0] += (self.target_gaze[0] - self.smooth_gaze[0]) * alpha;
        self.smooth_gaze[1] += (self.target_gaze[1] - self.smooth_gaze[1]) * alpha;

        let mouth_rate = if self.target_mouth > self.smooth_mouth {
            24.0
        } else {
            12.0
        };
        let m_alpha = 1.0 - expf(-dt * mouth_rate);
        self.smooth_mouth += (self.target_mouth - self.smooth_mouth) * m_alpha;

        if self.breath.enabled {
            let phase = self.elapsed_secs * self.breath.frequency_hz * core::f32::consts::TAU;
            self.breath_wave = sinf(phase);
        } else {
            self.breath_wave = self.manual_breath.unwrap_or(0.0).clamp(-1.0, 1.0);
        }

        if self.blink.enabled {
            let dur = self.blink.blink_duration_secs.max(0.06);
            // Deterministic pseudo-organic variation (+0%, +25%, -15%, +10%) so blinks never feel robotic.
            let jitter = match self.blink_cycle & 3 {
                0 => 1.0,
                1 => 1.25,
                2 => 0.85,
                _ => 1.1,
            };
            let interval = (self.blink.interval_secs * jitter).max(dur + 0.25);
            self.blink_timer += dt;
            if self.blink_timer >= interval {
                self.blink_timer -= interval;
                self.blink_cycle = self.blink_cycle.wrapping_add(1);
            }
            let auto_blink = if self.blink_timer > interval - dur {
                let u = (self.blink_timer - (interval - dur)) / dur;
                // Fast close (0..0.42), smooth open (0.42..1.0).
                if u < 0.42 {
                    let t = u / 0.42;
                    t * t * (3.0 - 2.0 * t)
                } else {
                    let t = 1.0 - (u - 0.42) / 0.58;
                    t * t * (3.0 - 2.0 * t)
                }
            } else {
                0.0
            };
            self.auto_blink_closed = auto_blink;
            self.blink_closed = auto_blink.max(self.manual_blink);
        } else {
            self.auto_blink_closed = 0.0;
            self.blink_closed = self.manual_blink;
        }
    }
}
