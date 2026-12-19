//! Timing for the swap chain driven by the frame generator.

use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("LARP_MACOS_PACING").as_deref() != Ok("0"))
}

/// A long shader wait leaves no useful midpoint between the old scene
/// and the next real picture. Compare against the pre-stall estimate so
/// this same outlier cannot raise its own cutoff (MetalWatch v3.10).
pub(super) fn severe_gap(interval: Duration, step: Duration) -> bool {
    step > Duration::from_millis(80) && step > interval.saturating_mul(2)
}

pub(super) fn reset_on_gap() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("LARP_MACOS_FG_HITCH_RESET").as_deref() == Ok("1"))
}

/// An opt-in minimum display time per picture for slow 2x MVFG pairs.
/// Keep the decision fixed for the pair, including a late real picture.
#[derive(Default)]
pub(super) struct Refresh {
    checked: Option<Instant>,
    hz: u32,
    refused: bool,
    pub(super) active: bool,
}

fn current_hz(hwnd: HWND) -> Option<u32> {
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW,
        MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
    };
    if hwnd.0.is_null() {
        return None;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: both structures have their required sizes. The device
    // name from GetMonitorInfoW stays live through the mode query.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
            return None;
        }
        EnumDisplaySettingsW(windows::core::PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode)
            .as_bool().then_some(mode.dmDisplayFrequency)
    }
}

impl Refresh {
    fn update(&mut self, now: Instant, interval: Duration, read_hz: impl FnOnce() -> Option<u32>) {
        self.active = false;
        // Five refreshes take 41.67 ms. Leave headroom so that this
        // mode disengages before the game reaches 25 FPS.
        if self.refused || interval < Duration::from_millis(46) {
            return;
        }
        // The window may move to another display. Avoid asking Wine
        // about display modes on every frame.
        if self.checked.is_none_or(|at| now.duration_since(at) >= Duration::from_secs(1)) {
            let hz = read_hz().unwrap_or(0);
            if self.checked.is_none() || self.hz != hz {
                tracing::info!(hz, eligible = hz == 120, "macOS MVFG refresh pacing");
            }
            self.hz = hz;
            self.checked = Some(now);
        }
        self.active = self.hz == 120;
    }

    pub(super) fn begin_pair(&mut self, hwnd: HWND, now: Instant, interval: Duration) {
        static USE: OnceLock<bool> = OnceLock::new();
        if *USE.get_or_init(|| {
            std::env::var("LARP_MACOS_PACING").as_deref() == Ok("refresh")
                && std::env::var_os("LARP_VSYNC").is_none()
        }) {
            self.update(now, interval, || current_hz(hwnd));
        }
    }

    // On the 120 Hz Mac panel, a two-refresh request for both
    // pictures still produced alternating short and long intervals.
    // Asking for three on the real picture narrowed that spread.
    pub(super) fn minimum(&self, generated: bool) -> Option<u32> {
        self.active.then_some(if generated { 2 } else { 3 })
    }

    pub(super) fn rejected(&mut self, hr: windows::core::HRESULT) -> bool {
        use windows::Win32::Foundation::E_INVALIDARG;
        use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_INVALID_CALL, DXGI_ERROR_UNSUPPORTED};
        if matches!(hr, E_INVALIDARG | DXGI_ERROR_INVALID_CALL | DXGI_ERROR_UNSUPPORTED) {
            self.active = false;
            self.refused = true;
            tracing::warn!(?hr, "macOS 2x display pacing refused, restoring regular presentation");
            return true;
        }
        false
    }
}

/// On Mac 2x, move the estimate only as far as the last two samples agree.
/// A single stall otherwise delays the next real picture and leaves almost
/// no time before the following generated picture. Keep the original
/// smoothing and bounds for sustained changes in scene cost.
pub(super) fn estimate(interval: Duration, previous: Duration, step: Duration, robust: bool) -> Duration {
    let sample = if robust {
        step.clamp(interval.min(previous), interval.max(previous))
    } else {
        step
    };
    (interval + sample.clamp(Duration::from_millis(4), Duration::from_millis(100))) / 2
}

/// Successful Present returns, serialized by the presenter's existing lock.
/// These measure submission spacing, independent of the display refresh.
#[derive(Default)]
pub(super) struct Cadence {
    generated: Option<Instant>,
    real: Option<Instant>,
    pairs: u32,
    total: Duration,
    worst: Duration,
}

impl Cadence {
    pub(super) fn disconnect(&mut self) {
        self.generated = None;
        self.real = None;
    }

    pub(super) fn record(&mut self, now: Instant, generated: bool) {
        if !generated {
            if self.real.replace(now).is_some() {
                self.disconnect();
            }
            return;
        }
        let (Some(start), Some(real)) = (self.generated.replace(now), self.real.take()) else {
            return;
        };
        // Each real picture is scheduled halfway to the next generated one.
        // Count only complete generated -> real -> generated sequences.
        let error = (real - start).abs_diff(now - real) / 2;
        self.pairs += 1;
        self.total += error;
        self.worst = self.worst.max(error);
        if self.pairs == 120 {
            tracing::info!(
                pairs = self.pairs,
                mean_midpoint_us = (self.total / self.pairs).as_micros() as u64,
                worst_midpoint_us = self.worst.as_micros() as u64,
                robust = enabled(),
                "macOS 2x Present spacing"
            );
            self.pairs = 0;
            self.total = Duration::ZERO;
            self.worst = Duration::ZERO;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn refresh_pacing_requires_slow_pairs_and_current_120_hz_display() {
        let mut r = Refresh::default();
        let now = Instant::now();
        let frame = ms(52);
        r.update(now, ms(40), || panic!());
        assert!(!r.active);
        r.update(now, frame, || Some(120));
        assert!(r.active);
        assert_eq!(r.minimum(true), Some(2));
        assert_eq!(r.minimum(false), Some(3));
        r.update(now + ms(200), ms(46), || panic!());
        assert!(r.active);
        r.update(now + ms(400), ms(45), || panic!());
        assert_eq!(r.minimum(true), None);
        assert_eq!(r.minimum(false), None);
        assert!(!r.active);
        r.update(now + ms(1000), frame, || Some(60));
        assert!(!r.active);
        r.update(now + ms(2000), frame, || Some(120));
        assert!(r.active);
        r.update(now + ms(3000), frame, || None);
        assert!(!r.active);
    }

    #[test]
    fn only_rejected_present_parameters_allow_retry() {
        use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_UNSUPPORTED};
        let mut r = Refresh { active: true, ..Default::default() };
        assert!(!r.rejected(windows::Win32::Foundation::S_OK));
        assert!(!r.rejected(DXGI_ERROR_DEVICE_REMOVED));
        assert!(r.rejected(DXGI_ERROR_UNSUPPORTED));
        assert!(!r.active);
        r.update(Instant::now(), ms(52), || panic!());
        assert!(!r.active);
    }

    #[test]
    fn severe_gap_requires_both_thresholds_and_recovers_on_the_next_frame() {
        assert!(!severe_gap(ms(30), ms(80)));
        assert!(severe_gap(ms(30), ms(81)));
        assert!(!severe_gap(ms(55), ms(110)));
        assert!(severe_gap(ms(55), ms(111)));
        assert!(!severe_gap(ms(90), ms(95)));
        let stall = ms(1558);
        assert!(severe_gap(ms(55), stall));
        let next = estimate(ms(55), ms(55), stall, true);
        assert!(!severe_gap(next, ms(55)));
    }

    #[test]
    fn one_long_frame_does_not_bunch_the_following_pair() {
        let stall = Duration::from_micros(186_500);
        assert_eq!(estimate(ms(40), ms(40), stall, false) / 2, ms(35));
        let after = estimate(ms(40), ms(40), stall, true);
        assert_eq!(after / 2, ms(20));
        assert_eq!(estimate(after, stall, ms(40), true) / 2, ms(20));
        assert_eq!(estimate(ms(40), ms(40), ms(8), true), ms(40));
    }

    #[test]
    fn tracks_sustained_changes_in_both_directions() {
        let mut interval = ms(40);
        let mut last = interval;
        for target in [ms(60), ms(33)] {
            for _ in 0..8 {
                interval = estimate(interval, last, target, true);
                last = target;
            }
            assert!(interval.abs_diff(target) < ms(1));
        }
    }

    #[test]
    fn spacing_requires_adjacent_successful_pairs() {
        let mut cadence = Cadence::default();
        let start = Instant::now();
        for (t, generated) in [(0, true), (20, false), (40, true), (75, false), (80, true)] {
            cadence.record(start + ms(t), generated);
        }
        assert_eq!(cadence.pairs, 2);
        assert_eq!(cadence.total, ms(15));
        assert_eq!(cadence.worst, ms(15));
        cadence.record(start + ms(100), false);
        cadence.disconnect();
        for (t, generated) in [(120, true), (140, false), (160, false), (180, true), (200, true)] {
            cadence.record(start + ms(t), generated);
        }
        assert_eq!(cadence.pairs, 2);
    }
}
