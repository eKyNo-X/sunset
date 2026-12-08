// Sunset (included by stats.rs through tools/sunset/hooks.py): what the stats box adds to Darner's,
// from larp's performance panel (the 1 % and 0.1 % lows over the last minute, the layer's memory by
// pool), and the SUNSET lettering on top, drawn block by block.

/// The label of the row that stands for the lettering (`draw_row`, `row_step`).
const SUNSET_LETTERING: &str = "\u{1}SUNSET";

/// The last minute of frame times (ms), for the lows.
static SUNSET_TIMES: std::sync::Mutex<std::collections::VecDeque<f32>> = std::sync::Mutex::new(std::collections::VecDeque::new());

/// A frame's time, from the box's own count (`Stats::frame`).
fn sunset_frame_ms(ms: f64) {
    let mut t = SUNSET_TIMES.lock().unwrap_or_else(|e| e.into_inner());
    t.push_back(ms as f32);
    while t.len() > 3600 {
        t.pop_front();
    }
}

/// The rows after LONGEST: the 1 % and 0.1 % lows, as larp's panel gives them.
fn sunset_low_rows(group: &mut Vec<StatRow>) {
    let t = SUNSET_TIMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some([one, tenth, _]) = super::perf::frame_lows(t.iter().copied()) {
        let both = |ms: f32| format!("{:.0} FPS {:.1} MS", 1000.0 / ms.max(0.001), ms);
        group.push(metric("1% LOW", both(one), theme::TEXT));
        group.push(metric("0.1% LOW", both(tenth), theme::MUTED));
    }
}

/// The layer's memory on the card by pool, largest first (larp's panel lists them).
fn sunset_pool_rows() -> Vec<StatRow> {
    let a = crate::hostmem::now();
    a.largest(crate::hostmem::Place::Card)
        .into_iter()
        .take(8)
        .map(|(pool, bytes)| {
            let (_, full, color) = look(pool);
            let size = if bytes >= 1 << 30 { format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64) } else { format!("{} MB", bytes >> 20) };
            StatRow::Metric { label: full.to_owned(), value: size, color, bold: false, small: true }
        })
        .collect()
}

const SUNSET_ART: [&str; 6] = [
    "███████╗██╗   ██╗███╗   ██╗███████╗███████╗████████╗",
    "██╔════╝██║   ██║████╗  ██║██╔════╝██╔════╝╚══██╔══╝",
    "███████╗██║   ██║██╔██╗ ██║███████╗█████╗     ██║",
    "╚════██║██║   ██║██║╚██╗██║╚════██║██╔══╝     ██║",
    "███████║╚██████╔╝██║ ╚████║███████║███████╗   ██║",
    "╚══════╝ ╚═════╝ ╚═╝  ╚═══╝╚══════╝╚══════╝   ╚═╝",
];

/// The height the lettering's row takes: three text rows.
fn sunset_lettering_step(m: &StatsMeasures) -> u32 {
    m.step * 3
}

/// The lettering, centred in the box: full blocks in the accent, box strokes as the shadow.
fn sunset_draw_lettering(c: &mut Canvas, y: u32, w: u32, m: &StatsMeasures) {
    let rows = SUNSET_ART.len() as u32;
    let cols = SUNSET_ART.iter().map(|l| l.chars().count()).max().unwrap_or(1) as u32;
    let ch = ((sunset_lettering_step(m) * 9 / 10) / rows).max(2);
    let cw = (ch * 6 / 10).max(1).min((w - 2 * m.pad) / cols);
    let x0 = (w - cols * cw) / 2;
    let t = (cw / 3).max(1);
    for (r, line) in SUNSET_ART.iter().enumerate() {
        for (k, glyph) in line.chars().enumerate() {
            let (x, yy) = (x0 + k as u32 * cw, y + r as u32 * ch);
            let (mx, my) = (x + cw / 2, yy + ch / 2);
            let sides = match glyph {
                '█' => { c.fill_rect(x, yy, x + cw, yy + ch, theme::PINK); continue; }
                '═' => (true, true, false, false),
                '║' => (false, false, true, true),
                '╗' => (true, false, false, true),
                '╝' => (true, false, true, false),
                '╚' => (false, true, true, false),
                '╔' => (false, true, false, true),
                _ => continue,
            };
            let (l, rt, u, d) = sides;
            let s = theme::BORDER;
            if l { c.fill_rect(x, my, mx + t, my + t, s); }
            if rt { c.fill_rect(mx, my, x + cw, my + t, s); }
            if u { c.fill_rect(mx, yy, mx + t, my + t, s); }
            if d { c.fill_rect(mx, my, mx + t, yy + ch, s); }
        }
    }
}
