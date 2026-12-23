// SPDX-License-Identifier: GPL-3.0-or-later
//! One frame recorder for every host that runs Rush Hour. The host calls
//! [`present`] once per real title Present; nothing here knows which layer it
//! is in, so the measured interval, clock and file format are the same in all
//! of them. Rows stay in memory until the route ends: no I/O while scoring.
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

struct Row {
    at_us: u64,
    dt_us: u32,
    draws: u32,
}

struct Pose {
    at_us: u64,
    at: [f32; 3],
}

struct Recording {
    epoch: Instant,
    last: Option<Instant>,
    rows: Vec<Row>,
    poses: Vec<Pose>,
    notes: Vec<(u64, String)>,
}

static OUT: OnceLock<Option<PathBuf>> = OnceLock::new();
static MEASURING: AtomicBool = AtomicBool::new(false);
static RECORDING: Mutex<Option<Recording>> = Mutex::new(None);

fn out() -> Option<&'static PathBuf> {
    OUT.get_or_init(|| std::env::var_os("RUSH_HOUR_OUT").map(PathBuf::from))
        .as_ref()
}

fn with(f: impl FnOnce(&mut Recording)) {
    if let Some(r) = RECORDING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        f(r);
    }
}

/// The measured 150 seconds start now. Later calls do nothing.
pub(super) fn begin() {
    if out().is_none() {
        return;
    }
    let mut recording = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
    if recording.is_none() {
        *recording = Some(Recording {
            epoch: Instant::now(),
            last: None,
            rows: Vec::with_capacity(32_768),
            poses: Vec::with_capacity(1_024),
            notes: Vec::new(),
        });
        MEASURING.store(true, Ordering::Release);
        // Tells the runner when the route's clock started, for pictures at the same route time.
        if let Some(path) = out() {
            let _ = std::fs::write(path.with_extension("begin"), b"");
        }
    }
}

/// One real frame of the title was handed over for display, with the draws
/// it recorded (0 where the host does not count them). Generated frames must
/// not call this.
pub fn present(draws: u64) {
    if !MEASURING.load(Ordering::Acquire) {
        return;
    }
    let now = Instant::now();
    with(|r| {
        if let Some(last) = r.last.replace(now) {
            r.rows.push(Row {
                at_us: now.duration_since(r.epoch).as_micros() as u64,
                dt_us: now.duration_since(last).as_micros().min(u32::MAX as u128) as u32,
                draws: draws.min(u32::MAX as u64) as u32,
            });
        }
    });
}

pub(super) fn pose(at: [f32; 3]) {
    with(|r| {
        let at_us = r.epoch.elapsed().as_micros() as u64;
        if r.poses.last().is_none_or(|p| at_us - p.at_us >= 500_000) {
            r.poses.push(Pose { at_us, at });
        }
    });
}

/// A disturbance the route saw, kept beside the frames it may explain.
pub(super) fn note(text: String) {
    with(|r| {
        let at_us = r.epoch.elapsed().as_micros() as u64;
        r.notes.push((at_us, text));
    });
}

/// The route ended: writes `<RUSH_HOUR_OUT>` whole, then renames it into place.
pub fn end(outcome: &str) {
    MEASURING.store(false, Ordering::Release);
    let Some(path) = out() else { return };
    let recording = RECORDING.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut text = format!("rush-hour 1\noutcome {outcome}\n");
    if let Some(r) = recording {
        for (at, note) in &r.notes {
            let _ = writeln!(text, "note {at} {}", note.replace('\n', " "));
        }
        for p in &r.poses {
            let _ = writeln!(text, "pose {} {:.2} {:.2} {:.2}", p.at_us, p.at[0], p.at[1], p.at[2]);
        }
        for row in &r.rows {
            let _ = writeln!(text, "frame {} {} {}", row.at_us, row.dt_us, row.draws);
        }
    }
    let part = path.with_extension("part");
    let wrote = std::fs::write(&part, text).and_then(|()| std::fs::rename(&part, path));
    match wrote {
        Ok(()) => tracing::info!(path = %path.display(), "Rush Hour recording written"),
        Err(e) => tracing::error!("Rush Hour recording not written: {e}"),
    }
}
