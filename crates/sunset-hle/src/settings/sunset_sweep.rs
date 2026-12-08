// Sunset: a test sweep of the F1 options the menu marks untested, to tell which ones the title takes and
// what they change on this host. Off unless SUNSET_SETTINGS_SWEEP="<wait s>,<step s>[,now|reset|all]":
// <wait s> after the settings manager is hooked, each option is set to its lowest choice, then to its
// highest, then back to what the file had, <step s> apart, through the menu's own path (menu::change).
// Every step prints "sweep          <unix time> <key> -> <choice>"; the title's answer follows as the
// usual "given at once..." line. Frame-reset options ("reset") are left out by default: several resets in
// a row once hung the NVIDIA driver (user-26). Included by settings.rs (tools/sunset/hooks.py).

fn sunset_sweep_start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    let Ok(spec) = std::env::var("SUNSET_SETTINGS_SWEEP") else { return };
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut it = spec.split(',').map(str::trim);
    let wait: u64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(120);
    let step: u64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(8).max(3);
    let which = it.next().unwrap_or("now").to_owned();
    let _ = std::thread::Builder::new().name("sunset-sweep".into()).spawn(move || sunset_sweep(wait, step, &which));
}

fn sunset_sweep(wait: u64, step: u64, which: &str) {
    use sunset_game::settings::Page;
    let sleep = |s: u64| std::thread::sleep(std::time::Duration::from_secs(s));
    sleep(wait);
    let plan: Vec<(usize, &'static str, Vec<Pick>)> = {
        let guard = state();
        let Some(s) = guard.as_ref() else { return };
        s.opts
            .iter()
            .enumerate()
            .filter(|(_, o)| o.def.page == Page::Untested && o.def.choices.len() > 1)
            .filter_map(|(i, o)| {
                let w = o.when(s.live);
                let take = matches!((w, which), (When::Now, "now" | "all") | (When::Reset, "reset" | "all"));
                if !take {
                    println!("sweep          skip {} ({w:?})", o.def.key);
                    return None;
                }
                Some((i, o.def.key, vec![Some(0), Some(o.def.choices.len() - 1), o.wanted]))
            })
            .collect()
    };
    println!("sweep          {} options, {step} s a step", plan.len());
    for (i, key, picks) in plan {
        for pick in picks {
            let text = {
                let mut guard = state();
                let Some(s) = guard.as_mut() else { return };
                menu::change(s, i, pick);
                pick.map_or("title", |c| s.opts[i].def.choices[c].text)
            };
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
            println!("sweep          {t:.1} {key} -> {text}");
            sleep(step);
        }
    }
    println!("sweep          done");
}
