//! D3DMetal can signal every fence while Present takes about 30 seconds
//! per call and returns S_OK. A single long call (e.g. waking a display)
//! is insufficient evidence to end a session.

use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct PresentWatch {
    last_stall: Option<Instant>,
}

impl PresentWatch {
    fn repeated(&mut self, start: Instant, end: Instant, success: bool, bound: Duration) -> bool {
        let previous = self.last_stall.take();
        if !success || end.duration_since(start) < bound {
            return false;
        }
        self.last_stall = Some(end);
        previous.is_some_and(|last| start.saturating_duration_since(last) < bound)
    }

    pub(crate) fn returned(&mut self, start: Instant, end: Instant, success: bool) {
        use super::cardwait::{self, Mode};

        let Some(bound) = cardwait::bound().map(Duration::from_secs) else {
            return;
        };
        if cardwait::mode() == Mode::Off {
            return;
        }
        let repeated = self.repeated(start, end, success, bound);
        if self.last_stall.is_none() {
            return;
        }
        let elapsed = end.duration_since(start);
        tracing::warn!(
            ?elapsed,
            ?bound,
            repeated,
            "macOS: swap chain Present returned success after the GPU wait bound"
        );
        if repeated
            && cardwait::mode() == Mode::Watchdog
            && std::env::var("LARP_MACOS_PRESENT_WATCHDOG").as_deref() == Ok("1")
        {
            super::fail(format_args!(
                "two consecutive successful Present calls each took at least {} s",
                bound.as_secs()
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn present_watch_repeated_slow_success() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut watch = PresentWatch::default();
        let bound = Duration::from_secs(15);
        assert!(!watch.repeated(t, at(30101), true, bound));
        assert!(watch.repeated(at(30151), at(60261), true, bound));
    }

    #[test]
    fn present_watch_recovery_error_and_idle_break_the_streak() {
        let t = Instant::now();
        let bound = Duration::from_secs(15);
        for (delay, success) in [(bound - Duration::from_millis(1), true), (bound, false)] {
            let mut watch = PresentWatch::default();
            assert!(!watch.repeated(t, t + bound, true, bound));
            let next = t + bound + delay;
            assert!(!watch.repeated(t + bound, next, success, bound));
            assert!(!watch.repeated(next, next + bound, true, bound));
            assert!(!watch.repeated(next + bound * 2, next + bound * 3, true, bound));
            assert!(watch.repeated(next + bound * 3, next + bound * 4, true, bound));
        }
    }
}
