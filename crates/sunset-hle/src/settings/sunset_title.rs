// Sunset (included by look.rs through tools/sunset/hooks.py): the menu title as "SUNSET · <rest>", the name
// in the accent colour, the dot dimmed, the rest in white; a title without the name is drawn as upstream does.
fn sunset_title(c: &mut Canvas, geo: Geo, title: &str) {
    let font = (TITLE_FACE, geo.px(37.0), 400);
    let (x, y) = (geo.x(33.0), geo.y(45.0));
    match title.strip_prefix("SUNSET") {
        Some(rest) if !rest.trim().is_empty() => {
            c.text(x, y, "SUNSET", font, PINK);
            let x = x + c.width("SUNSET", font);
            c.text(x, y, "  ·  ", font, DIM);
            let x = x + c.width("  ·  ", font);
            c.text(x, y, rest.trim_start(), font, WHITE);
        }
        _ => c.text(x, y, title, font, WHITE),
    }
}
