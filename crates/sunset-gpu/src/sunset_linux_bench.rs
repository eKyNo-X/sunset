//! sunset_linux: the per-present rows of `SUNSET_BENCH_CSV`.
//!
//! c8258f9's Sunset wrote a row a present into the file that switch names, and Sunset Linux's
//! run tools read it (`tools/linux/run-watch.py`: the menu's rates; `run-align.py`: two
//! runs aligned on their draws). Post-merge has no such file. This writes the columns
//! those tools need, under c8258f9's names, so a run of this engine is compared the same
//! way: `elapsed_ms` since the first present, `frame_ms` since the present before, and the
//! draws and dispatches run on the host in between (`crate::draw`'s counts). The other
//! columns of c8258f9's file (its own meters: preparation, card lists, copies, pipelines)
//! have no counterpart here and are not written.
//!
//! One line a present, written through at once (a run is stopped by a signal).

use std::io::Write;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Bench {
    file: std::io::LineWriter<std::fs::File>,
    started: Instant,
    last: Instant,
    drawn: u64,
    dispatched: u64,
    presents: u64,
}

static BENCH: Mutex<Option<Option<Bench>>> = Mutex::new(None);

fn open() -> Option<Bench> {
    let path = std::env::var_os("SUNSET_BENCH_CSV").filter(|p| !p.is_empty())?;
    let made = std::fs::File::create(&path).and_then(|file| {
        let mut file = std::io::LineWriter::new(file);
        writeln!(file, "present,unix_us,elapsed_ms,frame_ms,draws,dispatches")?;
        Ok(file)
    });
    match made {
        Ok(file) => {
            tracing::info!(path = %std::path::Path::new(&path).display(), "bench: a row a present (SUNSET_BENCH_CSV)");
            let now = Instant::now();
            Some(Bench { file, started: now, last: now, drawn: crate::draw::drawn(), dispatched: crate::draw::dispatched(), presents: 0 })
        }
        Err(error) => {
            tracing::warn!(%error, "bench: SUNSET_BENCH_CSV cannot be written; no rows");
            None
        }
    }
}

/// The title presented a frame (`crate::queue`'s present, at its end).
pub(crate) fn presented() {
    let mut slot = BENCH.lock().unwrap_or_else(|e| e.into_inner());
    let Some(bench) = slot.get_or_insert_with(open) else { return };
    let now = Instant::now();
    let (drawn, dispatched) = (crate::draw::drawn(), crate::draw::dispatched());
    bench.presents += 1;
    let unix_us = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros());
    let _ = writeln!(
        bench.file,
        "{},{},{:.3},{:.3},{},{}",
        bench.presents,
        unix_us,
        now.duration_since(bench.started).as_secs_f64() * 1e3,
        now.duration_since(bench.last).as_secs_f64() * 1e3,
        drawn - bench.drawn,
        dispatched - bench.dispatched,
    );
    bench.last = now;
    bench.drawn = drawn;
    bench.dispatched = dispatched;
}
