//! Private benchmark launches only. Replay the final pad readings, downstream
//! of host input, stick shaping and keyboard emulation, exactly once.
use super::{PadState, lock};
use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static SESSION: OnceLock<Mutex<Session>> = OnceLock::new();

struct Session {
    drive: bool,
    duration: u64,
    start: Option<u64>,
    deadline: Instant,
    replay: Option<Track>,
    logged: u64,
    last_pad: Option<PadState>,
    ready: Ready,
    next_check: u64,
    finished: bool,
}

#[derive(Default)]
struct Track {
    events: Vec<(u64, PadState)>,
    index: usize,
    current: PadState,
}

impl Track {
    // Microseconds relative to control unlock. Every event replaces the entire
    // pad, including releases. No commands, key names or executable content.
    fn read(text: &str, duration: u64) -> Option<Self> {
        let mut track = Self::default();
        for row in text.lines() {
            let mut fields = row.split_ascii_whitespace();
            let time: u64 = fields.next()?.parse().ok()?;
            let buttons: u32 = fields.next()?.parse().ok()?;
            if time >= duration
                || buttons > 0x3fff
                || track.events.len() >= 100_000
                || track.events.last().is_some_and(|(last, _)| time <= *last)
            {
                return None;
            }
            let mut axis = |min| {
                fields
                    .next()?
                    .parse::<f32>()
                    .ok()
                    .filter(|v| (min..=1.).contains(v))
            };
            let pad = PadState {
                buttons,
                left_trigger: axis(0.)?,
                right_trigger: axis(0.)?,
                left_x: axis(-1.)?,
                left_y: axis(-1.)?,
                right_x: axis(-1.)?,
                right_y: axis(-1.)?,
            };
            if fields.next().is_some() {
                return None;
            }
            track.events.push((time, pad));
        }
        (!track.events.is_empty()).then_some(track)
    }

    fn at(&mut self, us: u64) -> PadState {
        while let Some(&(at, pad)) = self.events.get(self.index) {
            if at > us {
                break;
            }
            // Coalesce continuous steering samples, but keep a short button
            // press visible for a poll even if both edges are overdue.
            let edge = pad.buttons != self.current.buttons;
            self.current = pad;
            self.index += 1;
            if edge {
                break;
            }
        }
        self.current
    }
}

fn finish(why: &'static str) {
    tracing::info!("benchmark end {why}");
    crate::modules::lifecycle::end_title(why, Box::new(|| {}));
}

pub(super) fn arm() {
    if std::env::var("LARP_MACOS_BENCHMARK").as_deref() != Ok("1") || !larp_core::host::on_macos() {
        return;
    }
    let drive = match std::env::var("LARP_MACOS_ROUTE").as_deref() {
        Ok("drive") => true,
        Ok("run") => false,
        _ => return,
    };
    let Some(seconds @ 10..=600) = std::env::var("LARP_MACOS_ROUTE_SECONDS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    else {
        return finish("invalid route duration");
    };
    let duration = seconds * 1_000_000;
    let replay = if std::env::var("LARP_MACOS_RECORD_PAD").as_deref() == Ok("1") {
        None
    } else {
        let track = std::env::var_os("LARP_MACOS_ROUTE_FILE")
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| Track::read(&text, duration));
        if track.is_none() {
            return finish("invalid replay");
        }
        track
    };
    let _ = SESSION.set(Mutex::new(Session {
        drive,
        duration,
        start: None,
        deadline: Instant::now() + Duration::from_secs(300),
        replay,
        logged: 0,
        last_pad: None,
        ready: Ready::default(),
        next_check: 0,
        finished: false,
    }));
}

pub(super) fn picker() -> bool {
    let Some(session) = SESSION.get() else {
        return false;
    };
    let state = lock(session);
    let route = if state.drive { "Drive" } else { "Run" };
    let action = if state.replay.is_some() {
        "Replay"
    } else {
        "Record"
    };
    let seconds = state.duration / 1_000_000;
    let row = |band, tone, text| Row {
        band,
        spans: vec![Span {
            column: 2,
            text,
            tone,
        }],
    };
    overlay::show(Panel {
        columns: 54,
        rows: vec![
            row(
                Band::Title,
                Tone::Heading,
                "VODKA  /  SERIES X BENCHMARK".into(),
            ),
            row(
                Band::Selected,
                Tone::Value,
                format!("{action}  /  {route}  /  {seconds} seconds"),
            ),
            row(
                Band::Plain,
                Tone::Text,
                "1080p native    Hardware RT    30 FPS cap".into(),
            ),
            row(
                Band::Plain,
                Tone::Dim,
                "Using a save copy. Player A starts automatically.".into(),
            ),
        ],
    });
    tracing::info!("benchmark picker {action} {route}");
    true
}

pub(crate) fn active() -> bool {
    SESSION.get().is_some()
}

// The title unlocks a temporary camera before it has rendered the street.
// Require continuous control for three seconds *after* the first 1:1 frame.
// This settling time is outside the captured and scored window.
#[derive(Default)]
struct Ready(Option<u64>);

impl Ready {
    fn settled(&mut self, now: u64, rendered: bool, control: bool) -> bool {
        if !rendered || !control {
            self.0 = None;
            return false;
        }
        now.saturating_sub(*self.0.get_or_insert(now)) >= 3_000_000
    }
}

pub(super) fn apply(
    now: u64,
    pad: PadState,
    keys: &mut Vec<super::KeyState>,
    holding: bool,
) -> PadState {
    let Some(session) = SESSION.get() else {
        return pad;
    };
    let mut state = lock(session);
    if state.finished {
        return PadState::default();
    }
    if state.start.is_none() {
        let rendered = larp_gpu::dlss::evaluated_sizes() == Some([1920, 1080, 1920, 1080]);
        if Instant::now() > state.deadline {
            state.finished = true;
            finish("no gameplay");
        } else if rendered && !crate::mouselook::installed() {
            state.finished = true;
            finish("enable NativeAim for camera readiness");
        } else if now >= state.next_check {
            state.next_check = now + 50_000;
            let spawn = rendered.then(crate::vehicle::benchmark_spawn).flatten();
            let control = !holding && spawn.is_some() && crate::mouselook::benchmark_camera_ready();
            if state.ready.settled(now, rendered, control) {
                let layout = crate::native_actions::pad_layout(crate::vehicle::Seat::Driver);
                if state.drive && (layout.source(9) != 9 || layout.source(12) != 12) {
                    state.finished = true;
                    finish("drive benchmark requires LT and RT pedals");
                } else if spawn != Some(state.drive) {
                    state.finished = true;
                    finish("save must start in the selected driving or on-foot state");
                } else {
                    state.start = Some(now);
                    tracing::info!("benchmark begin {now}");
                }
            }
        }
        // Player A must get through at the picker. Once the world is drawn
        // no manual approach can move the start away from the frozen save.
        if rendered && state.start.is_none() {
            keys.clear();
            return PadState::default();
        }
    }
    let Some(start) = state.start else { return pad };
    let us = now.saturating_sub(start);
    if us >= state.duration {
        state.finished = true;
        if state.replay.is_none() {
            tracing::info!("benchmark recorded {}", state.logged);
        }
        finish("complete");
        return PadState::default();
    }
    if let Some(track) = &mut state.replay {
        keys.clear();
        if holding {
            state.finished = true;
            finish("interrupted replay");
            return PadState::default();
        }
        return track.at(us);
    }
    // Include t=0 even if a trigger was held through the loading screen.
    // Only the final pad state is stored, never raw keys or mouse events.
    if state.last_pad != Some(pad) {
        tracing::info!(
            "benchmark pad {now} {} {} {} {} {} {} {}",
            pad.buttons,
            pad.left_trigger,
            pad.right_trigger,
            pad.left_x,
            pad.left_y,
            pad.right_x,
            pad.right_y,
        );
        state.logged += 1;
        state.last_pad = Some(pad);
    }
    pad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_render_then_three_continuous_seconds_of_control() {
        let mut r = Ready::default();
        assert!(!r.settled(0, false, true));
        assert!(!r.settled(14_000_000, false, true));
        assert!(!r.settled(15_000_000, true, false));
        assert!(!r.settled(16_000_000, true, true));
        assert!(!r.settled(18_990_000, true, true));
        assert!(!r.settled(19_000_000, true, false));
        assert!(!r.settled(20_000_000, true, true));
        assert!(r.settled(23_000_000, true, true));
    }

    #[test]
    fn playback_restores_full_state_at_relative_times() {
        let mut t = Track::read("5 4 0 1 -0.7 0 0 0\n13 0 0 0 0 0 0 0\n", 15).unwrap();
        assert_eq!(t.at(4), PadState::default());
        assert_eq!(t.at(5).buttons, 4);
        assert_eq!(t.at(12).left_x, -0.7);
        assert_eq!(t.at(13), PadState::default());
    }

    #[test]
    fn overdue_button_edges_survive_a_late_poll() {
        let mut t = Track::read("5 4 0 0 0 0 0 0\n13 0 0 0 0 0 0 0\n", 30).unwrap();
        assert_eq!(t.at(14).buttons, 4);
        assert_eq!(t.at(22).buttons, 0);
    }

    #[test]
    fn rejects_invalid_routes_before_any_input() {
        for row in [
            "",
            "5 0 0 0 0 0 0",
            "0 0 -1 0 0 0 0 0",
            "6 0 0 0 NaN 0 0 0",
            "8 0 0 0 0 0 0 0",
            "0 16384 0 0 0 0 0 0",
            "2 0 0 0 0 0 0 0\n1 0 0 0 0 0 0 0",
        ] {
            assert!(Track::read(row, 8).is_none());
        }
    }
}
