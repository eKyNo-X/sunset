//! Lines the start adds to a notice at the top of the picture (the update
//! check's "a newer version is out", `apps/sunset` `play.rs`): shown from the
//! first present, once the pipelines' progress has left the top (or after
//! [`WAIT_FOR_TOP`] at most), for [`SHOWN_FOR`] after the last line came.
//! Ported from Sunset's sunset-gpu `start_notice.rs`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::{Band, Panel, Row, Span, Tone};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// A thread shows the lines (one at a time).
static SHOWING: AtomicBool = AtomicBool::new(false);

/// How long the notice stays after its last line was added.
const SHOWN_FOR: Duration = Duration::from_secs(20);
/// How long the notice waits for the top to be free after the first present.
const WAIT_FOR_TOP: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(250);

/// Adds `lines` to the notice. From any thread, before or after the title's
/// first frame.
pub fn add(lines: &[&str]) {
    if lines.is_empty() {
        return;
    }
    LINES.lock().unwrap_or_else(|e| e.into_inner()).extend(lines.iter().map(|l| (*l).to_owned()));
    start_showing();
}

/// A thread to show the lines, unless one does.
fn start_showing() {
    if SHOWING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("sunset: start notice".into()).spawn(show);
    if let Err(e) = spawned {
        SHOWING.store(false, Ordering::Release);
        tracing::warn!(error = %e, "start notice: no thread to show it");
    }
}

/// What [`add`] was given, in order.
fn lines() -> Vec<String> {
    LINES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn panel(lines: &[String]) -> Panel {
    let widest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let columns = (widest + 2).clamp(40, 110) as u16;
    Panel {
        columns,
        rows: lines
            .iter()
            .map(|l| Row { band: Band::Plain, spans: vec![Span { column: 1, text: l.clone(), tone: Tone::Heading }] })
            .collect(),
    }
}

fn show() {
    while super::perf::presents() == 0 {
        std::thread::sleep(POLL);
    }
    let first = Instant::now();
    while super::top_shown() && first.elapsed() < WAIT_FOR_TOP {
        std::thread::sleep(POLL);
    }
    let mut shown = lines();
    let mut number = super::show_at_top(panel(&shown));
    let mut since = Instant::now();
    loop {
        std::thread::sleep(POLL);
        let now = lines();
        if now.len() != shown.len() {
            shown = now;
            number = super::show_at_top(panel(&shown));
            since = Instant::now();
        }
        if since.elapsed() >= SHOWN_FOR {
            break;
        }
    }
    super::hide_top_if(number);
    // Lines added since are shown again by a thread of their own.
    let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
    let n = shown.len().min(lines.len());
    lines.drain(..n);
    let more = !lines.is_empty();
    SHOWING.store(false, Ordering::Release);
    drop(lines);
    if more {
        start_showing();
    }
}
