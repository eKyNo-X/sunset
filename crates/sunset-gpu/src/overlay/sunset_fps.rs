//! Sunset Linux (hand patch): the frame-rate line, a one-row box in the output's top left corner
//! ("FPS 40.0"), as Sunset c8258f9 drew it (`host/menu.rs` `fps_line`; post-merge has none).
//! On unless `SUNSET_FPS_LINE=0` (c8258f9's name and default), switched at once by F1's
//! FPS COUNTER row (Stats page). Fed once a second by the host's meter (`crate::host`,
//! beside [`super::perf::second`]); while frame generation presents more than the title
//! renders, the presented rate follows in brackets, as in the performance panel. Left out
//! while the F1 menu, the performance panel (F4) or the stats panel (F3) shows
//! (`super::copy::record`): they have the corner, and say the same.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use super::{Band, Panel, Place, Row, Span, Tone};

fn on() -> &'static AtomicBool {
    static ON: std::sync::OnceLock<AtomicBool> = std::sync::OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(std::env::var("SUNSET_FPS_LINE").map_or(true, |v| v.trim() != "0")))
}

/// Whether the line is wanted.
pub fn is_on() -> bool {
    on().load(Ordering::Relaxed)
}

/// F1's row: the line from the next second on, or none from the next present on.
pub fn set_on(shown: bool) {
    on().store(shown, Ordering::Relaxed);
    if !shown {
        super::take_away(Place::Line);
    }
}

/// The times between the title's frames over the last minute (ms), for the 1% low.
static TIMES: Mutex<(Option<Instant>, std::collections::VecDeque<f32>, f32)> =
    Mutex::new((None, std::collections::VecDeque::new(), 0.0));

/// Each title frame (the host's meter, beside the performance panel's): its time since the one before.
pub(crate) fn frame() {
    let now = Instant::now();
    let mut t = TIMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(before) = t.0.replace(now) {
        let ms = now.duration_since(before).as_secs_f32() * 1000.0;
        t.1.push_back(ms);
        t.2 += ms;
        while t.1.len() > 1 && t.2 - t.1[0] >= 60_000.0 {
            t.2 -= t.1.pop_front().unwrap_or(0.0);
        }
    }
}

/// The last minute's 1% low as a rate: the mean time of its slowest hundredth of frames.
fn one_percent_low() -> Option<f64> {
    let t = TIMES.lock().unwrap_or_else(|e| e.into_inner());
    super::perf::frame_lows(t.1.iter().copied()).map(|[one, _, _]| 1000.0 / f64::from(one.max(0.001)))
}

/// The swap chain's presents at the last second, for frame generation's rate.
static LAST: Mutex<Option<(Instant, u64)>> = Mutex::new(None);

/// The host's meter: the title's frames a second over the last second.
pub(crate) fn second(fps: f64) {
    let now = Instant::now();
    let presents = super::perf::presents();
    let before = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace((now, presents));
    if !is_on() {
        return;
    }
    let shown = before.and_then(|(at, n)| {
        let secs = now.duration_since(at).as_secs_f64();
        (secs > 0.0).then(|| presents.saturating_sub(n) as f64 / secs)
    });
    super::put(Place::Line, panel(fps, shown, one_percent_low()));
}

/// The box: "FPS 40.0  25.0 MS  1% 18.0", and "(80.0)" after the rate while frame generation shows more.
fn panel(fps: f64, shown: Option<f64>, low: Option<f64>) -> Panel {
    let mut text = format!("{fps:.1}");
    if let Some(shown) = shown.filter(|&s| s > fps * 1.3) {
        text.push_str(&format!(" ({shown:.1})"));
    }
    let ms = if fps > 0.0 { format!("{:.1}", 1000.0 / fps) } else { "-".to_owned() };
    let at_ms = 4 + text.chars().count() as u16 + 2;
    let mut spans = vec![
        Span { column: 0, text: "FPS".to_owned(), tone: Tone::Dim },
        Span { column: 4, text: text.clone(), tone: Tone::Value },
        Span { column: at_ms, text: ms.clone(), tone: Tone::Value },
        Span { column: at_ms + ms.chars().count() as u16 + 1, text: "MS".to_owned(), tone: Tone::Dim },
    ];
    let mut columns = at_ms + ms.chars().count() as u16 + 3;
    if let Some(low) = low {
        let low = format!("{low:.1}");
        spans.push(Span { column: columns + 1, text: "1%".to_owned(), tone: Tone::Dim });
        spans.push(Span { column: columns + 4, text: low.clone(), tone: Tone::Value });
        columns += 4 + low.chars().count() as u16;
    }
    Panel { columns, rows: vec![Row { band: Band::Plain, spans }] }
}

#[cfg(test)]
mod tests {
    use super::panel;

    #[test]
    fn the_line_says_the_rate() {
        let p = panel(40.04, Some(40.0), None);
        assert_eq!(p.rows[0].spans[1].text, "40.0");
        assert_eq!(p.rows[0].spans[2].text, "25.0"); // the milliseconds
        assert_eq!(p.rows[0].spans[3].text, "MS");
        assert_eq!(p.columns, 8 + 2 + 4 + 3);
        assert_eq!(panel(40.0, Some(80.0), None).rows[0].spans[1].text, "40.0 (80.0)");
        let low = panel(40.0, None, Some(18.04));
        assert_eq!(low.rows[0].spans[4].text, "1%");
        assert_eq!(low.rows[0].spans[5].text, "18.0");
    }
}
