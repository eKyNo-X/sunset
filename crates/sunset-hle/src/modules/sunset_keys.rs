// Sunset (included by gameinput.rs through tools/sunset/hooks.py): the menu's letter keys by keyboard
// layout, beside the arrows. SUNSET_KEYBOARD_LAYOUT=azerty (the default) or qwerty, set by the
// launcher from the desktop's keyboard:
//   AZERTY: Z up, S down, Q left, D right, A and E the tabs;
//   QWERTY: W up, S down, A left, D right, Q and E the tabs (upstream's Q and E).

fn sunset_azerty() -> bool {
    static AZERTY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AZERTY.get_or_init(|| std::env::var("SUNSET_KEYBOARD_LAYOUT").map_or(true, |v| !v.trim().eq_ignore_ascii_case("qwerty")))
}

/// `held` with the layout's letter keys added (and upstream's Q tab taken back on AZERTY, where Q is left).
fn sunset_menu_keys(mut held: u32, keys: &[KeyState]) -> u32 {
    use crate::settings as menu;
    let down = |vk: u8| keys.iter().any(|k| k.virtual_key == vk);
    let (up, left, prev) = if sunset_azerty() { (0x5A, 0x51, 0x41) } else { (0x57, 0x41, 0x51) };
    if sunset_azerty() && down(0x51) {
        held &= !menu::PREV_PAGE; // Q is left here, not the previous tab
    }
    for (vk, action) in [(up, menu::UP), (0x53, menu::DOWN), (left, menu::LEFT), (0x44, menu::RIGHT), (prev, menu::PREV_PAGE)] {
        if down(vk) {
            held |= action;
        }
    }
    held
}
