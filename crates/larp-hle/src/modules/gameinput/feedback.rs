//! The title scales its own effects. At zero it can still submit nonzero
//! GameInput levels, trigger effects and PadHaptics audio. Mute all three,
//! without applying a second gain curve at any other slider position.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use super::{haptics, playstation};

// Even generations are audible. Invalidate requests on each edge so even
// a mute/unmute between worker ticks cannot replay a held effect.
static GENERATION: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Feedback(u32);

impl Feedback {
    pub(super) fn current() -> Self {
        Self(GENERATION.load(Ordering::Acquire))
    }

    pub(super) fn enabled(self) -> bool {
        self.0 & 1 == 0
    }

    pub(super) fn allows(self) -> bool {
        self.enabled() && self == Self::current()
    }

    fn with_strength(self, strength: u32) -> Self {
        if strength <= 10 && (strength != 0) != self.enabled() {
            Self(self.0.wrapping_add(1))
        } else {
            self
        }
    }

    pub(super) fn motors(self, low: u16, high: u16) -> Motors {
        if !self.enabled() {
            return Motors::default();
        }
        // Even generation leaves bit 32 available as a pending flag.
        Motors((u64::from(self.0 | 1) << 32) | (u64::from(low) << 16) | u64::from(high))
    }
}

/// Only the title's settings manager publishes this value. Hardware I/O
/// stays on the output threads, even when the title stops issuing requests.
pub(crate) fn set_feedback_strength(strength: u32) {
    let previous = Feedback::current();
    let next = previous.with_strength(strength);
    if previous != next {
        GENERATION.store(next.0, Ordering::Release);
        if !next.enabled() {
            playstation::clear_triggers();
            haptics::clear_pending();
        }
        tracing::info!(
            strength,
            muted = !next.enabled(),
            "controller feedback: applied in-game Vibration & Haptics Strength"
        );
    }
}

/// Latest motor request. Zero is an empty mailbox, distinct from an
/// explicit stop. A stale request resolves to a stop at the output device.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Motors(pub(super) u64);

impl Motors {
    pub(super) fn speeds(self) -> (u16, u16) {
        self.at(Feedback::current())
    }

    fn at(self, now: Feedback) -> (u16, u16) {
        if now.enabled() && (self.0 >> 32) as u32 == (now.0 | 1) {
            ((self.0 >> 16) as u16, self.0 as u16)
        } else {
            (0, 0)
        }
    }

    pub(super) fn needs_send(self, previous: &mut Feedback, now: Feedback) -> bool {
        let changed = *previous != now;
        *previous = now;
        changed || self.0 != 0
    }
}

/// Optional DualSense motor rumble tuning (`LARP_DS_RUMBLE_GAIN`,
/// `LARP_DS_MIRROR_MOTORS`, `LARP_DS_RUMBLE_SHAPE`).
///
/// Light surface effects such as walking through grass leave the heavy
/// (low-frequency) motor at 0 (e.g. `(0, 2559)`), which feels faint on
/// DualSense. `LARP_DS_RUMBLE_GAIN` (clamped to `1..=8`, default `1`) scales
/// both motors, and `LARP_DS_MIRROR_MOTORS=1` (default `0`) mirrors the light
/// motor onto the heavy motor (`low = low.max(high)`).
///
/// `LARP_DS_RUMBLE_SHAPE=1` (default `0`) replaces the linear gain with a
/// shaped curve: light cues still get the boost (capped), the mid band that
/// carries the engine/acceleration pulses is damped, and large spikes
/// (collisions) still reach full force.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DualSenseRumbleTuning {
    pub(super) gain: f32,
    pub(super) mirror_motors: bool,
    pub(super) shaped: bool,
}

impl Default for DualSenseRumbleTuning {
    fn default() -> Self {
        Self {
            gain: 1.0,
            mirror_motors: false,
            shaped: false,
        }
    }
}

/// Shaped motor response on the normalised level `x` (0..1) with the boost
/// `gain`. Continuous and monotonic: light cues at 4% land near 20% (the
/// frontier #1087 grass level), levels around 20–52% stay below half scale,
/// and from 70% up the motors run at full force as the linear gain did.
pub(super) fn shape_level(x: f32, gain: f32) -> f32 {
    const LOW: f32 = 0.10;
    const LOW_CAP: f32 = 0.20;
    const HIGH: f32 = 0.60;
    const FULL: f32 = 0.70;
    const MID_SLOPE: f32 = 0.5;
    let x = if x.is_finite() { x.clamp(0.0, 1.0) } else { 0.0 };
    // Match the low-band value at x = LOW so the curve is continuous for
    // every gain (gain 5 saturates LOW_CAP; gain 1 gives min(0.1*gain, 0.2)).
    let low_end = (LOW * gain).min(LOW_CAP);
    let mid_end = low_end + (HIGH - LOW) * MID_SLOPE;
    if x < LOW {
        (x * gain).min(LOW_CAP)
    } else if x < HIGH {
        low_end + (x - LOW) * MID_SLOPE
    } else if x < FULL {
        mid_end + (x - HIGH) * (1.0 - mid_end) / (FULL - HIGH)
    } else {
        1.0
    }
}

/// Whether the larger of the two raw motor levels is below the in-vehicle
/// floor `floor` (0..1 of full scale; 0 disables the gate).
fn below_vehicle_floor(low: u16, high: u16, floor: f32) -> bool {
    floor > 0.0 && f32::from(low.max(high)) / f32::from(u16::MAX) < floor
}

/// `LARP_DS_VEHICLE_MOTOR_FLOOR`: in-vehicle motor hum floor (fraction 0..1,
/// default 0 = off; recommended 0.16: below it levels are attenuated by
/// LARP_DS_VEHICLE_MOTOR_ATTEN, above it they pass unchanged).
fn vehicle_motor_floor() -> f32 {
    static FLOOR: std::sync::LazyLock<f32> = std::sync::LazyLock::new(|| {
        std::env::var("LARP_DS_VEHICLE_MOTOR_FLOOR")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(0.0, |v| v.clamp(0.0, 1.0))
    });
    *FLOOR
}

/// `LARP_DS_VEHICLE_MOTOR_MUTE=1`: mute all classic motor rumble while in a
/// vehicle (default off), leaving the voice-coil PadHaptics feedback only.
fn vehicle_motor_muted() -> bool {
    static MUTED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var("LARP_DS_VEHICLE_MOTOR_MUTE")
            .ok()
            .is_some_and(|s| {
                let v = s.trim();
                v == "1"
                    || v.eq_ignore_ascii_case("on")
                    || v.eq_ignore_ascii_case("true")
                    || v.eq_ignore_ascii_case("yes")
            })
    });
    *MUTED
}

/// `LARP_DS_ONFOOT_MOTOR_FLOOR`: raw motor floor 0..1 for on-foot /
/// non-vehicular classic rumble (default 0 = off; recommended 0.5): reports
/// below it are muted so only certain strong effects (impacts, weapons,
/// collisions) keep their classic motors on foot, like vehicles mute theirs.
fn onfoot_motor_floor() -> f32 {
    static FLOOR: std::sync::LazyLock<f32> = std::sync::LazyLock::new(|| {
        std::env::var("LARP_DS_ONFOOT_MOTOR_FLOOR")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(0.0, |v| v.clamp(0.0, 1.0))
    });
    *FLOOR
}

/// `LARP_DS_ONFOOT_MOTOR_ATTEN`: multiplier 0..=1 for on-foot classic motors
/// above the floor (default 1 = no change; recommended 0.35 softens the kept
/// effects).
fn onfoot_motor_atten() -> f32 {
    static ATTEN: std::sync::LazyLock<f32> = std::sync::LazyLock::new(|| {
        std::env::var("LARP_DS_ONFOOT_MOTOR_ATTEN")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map_or(1.0, |v| v.clamp(0.0, 1.0))
    });
    *ATTEN
}

/// `LARP_DS_VEHICLE_MOTOR_ATTEN`: multiplier 0..=1 applied to in-vehicle
/// motor levels below the floor (default 1 = no change; recommended 0.35).
fn vehicle_motor_atten() -> f32 {
    static ATTEN: std::sync::LazyLock<f32> = std::sync::LazyLock::new(|| {
        std::env::var("LARP_DS_VEHICLE_MOTOR_ATTEN")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map_or(1.0, |v| v.clamp(0.0, 1.0))
    });
    *ATTEN
}

impl DualSenseRumbleTuning {
    pub(super) fn parse_gain(raw: Option<&str>) -> f32 {
        raw.and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(1.0, |v| v.clamp(1.0, 8.0))
    }

    pub(super) fn parse_mirror_motors(raw: Option<&str>) -> bool {
        raw.is_some_and(|s| {
            let trimmed = s.trim();
            trimmed == "1"
                || trimmed.eq_ignore_ascii_case("on")
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("yes")
        })
    }

    pub(super) fn parse_shaped(raw: Option<&str>) -> bool {
        Self::parse_mirror_motors(raw)
    }

    #[cfg(windows)]
    pub(super) fn current() -> Self {
        static TUNING: OnceLock<DualSenseRumbleTuning> = OnceLock::new();
        *TUNING.get_or_init(|| {
            let tuning = Self {
                gain: Self::parse_gain(std::env::var("LARP_DS_RUMBLE_GAIN").ok().as_deref()),
                mirror_motors: Self::parse_mirror_motors(
                    std::env::var("LARP_DS_MIRROR_MOTORS").ok().as_deref(),
                ),
                shaped: Self::parse_shaped(
                    std::env::var("LARP_DS_RUMBLE_SHAPE").ok().as_deref(),
                ),
            };
            if tuning != Self::default() {
                tracing::info!(
                    gain = tuning.gain,
                    mirror_motors = tuning.mirror_motors,
                    shaped = tuning.shaped,
                    "dualsense rumble: applying motor tuning (LARP_DS_RUMBLE_GAIN / LARP_DS_MIRROR_MOTORS / LARP_DS_RUMBLE_SHAPE)"
                );
            }
            tuning
        })
    }

    pub(super) fn apply(self, low: u16, high: u16) -> (u16, u16) {
        if low == 0 && high == 0 {
            return (0, 0);
        }
        // Vehicle motor mute (`LARP_DS_VEHICLE_MOTOR_MUTE=1`): in a vehicle
        // the classic motors send nothing, leaving the driving feedback to the
        // voice-coil PadHaptics path only.
        let in_vehicle = crate::vehicle::seat() != crate::vehicle::Seat::None;
        if vehicle_motor_muted() && in_vehicle {
            return (0, 0);
        }
        // On-foot / non-driving classic gate: below the floor the classic
        // motors are muted (like in a vehicle); stronger effects pass at
        // LARP_DS_ONFOOT_MOTOR_ATTEN. Crash spikes are re-added by the host
        // loop's crash override regardless.
        if !in_vehicle
            && below_vehicle_floor(low, high, onfoot_motor_floor())
        {
            return (0, 0);
        }
        // In-vehicle low-level attenuation: reports whose larger raw motor is
        // below the floor are scaled by LARP_DS_VEHICLE_MOTOR_ATTEN (default
        // 1 = no change; recommended 0.35) so the constant low humming is weaker
        // without removing the effect. Levels at/above the floor pass as-is.
        let (low, high) = if below_vehicle_floor(low, high, vehicle_motor_floor())
            && crate::vehicle::seat() != crate::vehicle::Seat::None
        {
            let atten = vehicle_motor_atten();
            (
                (f32::from(low) * atten).round().clamp(0.0, f32::from(u16::MAX)) as u16,
                (f32::from(high) * atten).round().clamp(0.0, f32::from(u16::MAX)) as u16,
            )
        } else {
            (low, high)
        };
        let scale = |v: u16| -> u16 {
            if v == 0 {
                return 0;
            }
            if self.shaped {
                let x = f32::from(v) / f32::from(u16::MAX);
                let y = shape_level(x, self.gain).clamp(0.0, 1.0);
                return (y * f32::from(u16::MAX)).round().clamp(0.0, f32::from(u16::MAX)) as u16;
            }
            (f32::from(v) * self.gain)
                .round()
                .clamp(0.0, f32::from(u16::MAX)) as u16
        };
        let mut low = scale(low);
        let high = scale(high);
        if self.mirror_motors {
            low = low.max(high);
        }
        if !in_vehicle && onfoot_motor_atten() < 1.0 {
            let atten = onfoot_motor_atten();
            let scale_out = |v: u16| -> u16 {
                (f32::from(v) * atten).round().clamp(0.0, f32::from(u16::MAX)) as u16
            };
            return (scale_out(low), scale_out(high));
        }
        (low, high)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonzero_strength_preserves_title_levels_and_invalid_values_do_nothing() {
        let initial = Feedback::default();
        let request = initial.motors(0x9876, 0xabcd);
        for strength in 1..=10 {
            assert_eq!(
                request.at(initial.with_strength(strength)),
                (0x9876, 0xabcd)
            );
        }
        let muted = initial.with_strength(0);
        assert_eq!(muted.with_strength(0), muted);
        assert_eq!(muted.with_strength(11), muted);
        assert_eq!(initial.with_strength(u32::MAX), initial);
    }

    #[test]
    fn queued_and_held_requests_cannot_replay_after_mute() {
        let initial = Feedback::default();
        let request = initial.motors(1, u16::MAX);
        let muted = initial.with_strength(0);
        let resumed = muted.with_strength(1);
        assert_eq!(request.at(muted), (0, 0));
        assert_eq!(request.at(resumed), (0, 0));
        assert_eq!(muted.motors(1, 1).at(resumed), (0, 0));
        assert_eq!(resumed.motors(1, 2).at(resumed), (1, 2));
    }

    #[test]
    fn worker_sends_one_stop_even_without_another_title_request() {
        let mut seen = Feedback::default();
        let muted = seen.with_strength(0);
        let empty = Motors::default();
        assert!(empty.needs_send(&mut seen, muted));
        assert_eq!(empty.at(muted), (0, 0));
        assert!(!empty.needs_send(&mut seen, muted));
        let resumed = muted.with_strength(10);
        assert!(empty.needs_send(&mut seen, resumed));
        assert!(resumed.motors(0, 0).needs_send(&mut seen, resumed));
    }

    #[test]
    fn dualsense_rumble_tuning_scales_clamps_and_mirrors_motors() {
        let default = DualSenseRumbleTuning::default();
        assert_eq!(default.apply(0, 2559), (0, 2559));
        assert_eq!(default.apply(0, 0), (0, 0));

        // Issue #1087 grass case: (heavy=0, light=2559) with gain=5.
        let gain_only = DualSenseRumbleTuning { gain: 5.0, mirror_motors: false, shaped: false };
        assert_eq!(gain_only.apply(0, 2559), (0, 12795));

        let mirrored = DualSenseRumbleTuning { gain: 5.0, mirror_motors: true, shaped: false };
        assert_eq!(mirrored.apply(0, 2559), (12795, 12795));
        // Mirroring never weakens a stronger heavy motor and clamps cleanly to u16::MAX.
        assert_eq!(mirrored.apply(20000, 1000), (u16::MAX, 5000));
        assert_eq!(mirrored.apply(0, 0), (0, 0));

        // Mirror-only (gain = 1.0) and fractional gain rounding.
        let mirror_only = DualSenseRumbleTuning { gain: 1.0, mirror_motors: true, shaped: false };
        assert_eq!(mirror_only.apply(0, 2559), (2559, 2559));
        let fractional = DualSenseRumbleTuning { gain: 1.5, mirror_motors: false, shaped: false };
        assert_eq!(fractional.apply(3, 2559), (5, 3839));

        assert_eq!(DualSenseRumbleTuning::parse_gain(None), 1.0);
        assert_eq!(DualSenseRumbleTuning::parse_gain(Some("5")), 5.0);
        assert_eq!(DualSenseRumbleTuning::parse_gain(Some(" 2.5 ")), 2.5);
        assert_eq!(DualSenseRumbleTuning::parse_gain(Some("0.5")), 1.0);
        assert_eq!(DualSenseRumbleTuning::parse_gain(Some("12")), 8.0);
        assert_eq!(DualSenseRumbleTuning::parse_gain(Some("0")), 1.0);
        assert_eq!(DualSenseRumbleTuning::parse_gain(Some("-5")), 1.0);
        assert_eq!(DualSenseRumbleTuning::parse_gain(Some("NaN")), 1.0);
        assert_eq!(DualSenseRumbleTuning::parse_gain(Some("inf")), 1.0);
        assert_eq!(DualSenseRumbleTuning::parse_gain(Some("-inf")), 1.0);
        assert_eq!(DualSenseRumbleTuning::parse_gain(Some("invalid")), 1.0);
        assert!(!DualSenseRumbleTuning::parse_mirror_motors(None));
        assert!(!DualSenseRumbleTuning::parse_mirror_motors(Some("0")));
        assert!(!DualSenseRumbleTuning::parse_mirror_motors(Some("off")));
        assert!(!DualSenseRumbleTuning::parse_mirror_motors(Some("false")));
        assert!(DualSenseRumbleTuning::parse_mirror_motors(Some("1")));
        assert!(DualSenseRumbleTuning::parse_mirror_motors(Some("on")));
        assert!(DualSenseRumbleTuning::parse_mirror_motors(Some("YES")));
        assert!(DualSenseRumbleTuning::parse_mirror_motors(Some(" true ")));
    }

    #[test]
    fn shaped_rumble_keeps_light_cues_damps_mid_band_and_passes_spikes() {
        let shaped = DualSenseRumbleTuning { gain: 5.0, mirror_motors: true, shaped: true };
        // Grass cue (0, 2559 = 3.9%): lifted to ~20% on both motors, like the
        // linear gain + mirror did.
        let (low, high) = shaped.apply(0, 2559);
        assert_eq!(low, high);
        assert!((12700..=12900).contains(&low), "{low}");
        // Single-motor light hum (1-14%): capped at 20%, never amplified to
        // 70% as the linear gain would.
        let (low, high) = shaped.apply(0, 6553); // 10%
        assert_eq!(low, high);
        assert!((13000..=13200).contains(&low), "{low}");
        // Acceleration/engine pulses (20-52%) stay well below full force.
        for pct in [0.20f32, 0.28, 0.34, 0.39, 0.49, 0.52] {
            let v = (pct * 65535.0).round() as u16;
            let (low, high) = shaped.apply(v, v);
            let frac = f32::from(low) / 65535.0;
            let want = 0.20 + (pct - 0.10) * 0.5;
            assert!((frac - want).abs() < 0.005, "{pct}: {frac} vs {want}");
            assert!(frac <= 0.42, "{pct}: {frac}");
            assert_eq!(low, high);
        }
        // Collision spikes (>=70%) reach full force as the linear gain did.
        for pct in [0.70f32, 0.78, 0.98, 1.0] {
            let v = (pct * 65535.0).round() as u16;
            assert_eq!(shaped.apply(v, v), (u16::MAX, u16::MAX), "{pct}");
        }
        assert_eq!(shaped.apply(0, 0), (0, 0));
        // Without mirror each motor is shaped on its own.
        let single = DualSenseRumbleTuning { gain: 5.0, mirror_motors: false, shaped: true };
        let (low, high) = single.apply(0, 2559);
        assert_eq!(low, 0);
        assert!((12700..=12900).contains(&high));
    }

    #[test]
    fn vehicle_floor_drops_low_hum_and_passes_pulses() {
        // 14% raw hum: below the 16% floor; 20% pulse: above it.
        assert!(super::below_vehicle_floor(0, (0.14 * 65535.0) as u16, 0.16));
        assert!(!super::below_vehicle_floor(0, (0.20 * 65535.0) as u16, 0.16));
        assert!(!super::below_vehicle_floor(0, (0.14 * 65535.0) as u16, 0.0));
    }

    #[test]
    fn shape_level_is_continuous_and_monotonic() {
        for gain in [1.0f32, 1.5, 2.0, 5.0] {
            let mut last = 0.0f32;
            for i in 0..=1000 {
                let x = i as f32 / 1000.0;
                let y = super::shape_level(x, gain);
                assert!(y >= last - 1e-6, "gain {gain}: not monotonic at {x}: {y} < {last}");
                assert!((0.0..=1.0).contains(&y));
                if i > 0 {
                    let xp = (i - 1) as f32 / 1000.0;
                    assert!(
                        (y - super::shape_level(xp, gain)).abs() < 0.02,
                        "gain {gain}: jump at {x}"
                    );
                }
                last = y;
            }
            // Continuity across the LOW boundary (x = 0.1).
            let below = super::shape_level(0.099_999, gain);
            let at = super::shape_level(0.1, gain);
            assert!((below - at).abs() < 1e-4, "gain {gain}: {below} vs {at}");
        }
    }
}
