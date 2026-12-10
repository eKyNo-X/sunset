# Sunset's own switches

Set as environment variables (or `--set NAME=VALUE` on `sunset play`). The upstream engine's switches are in
[environment-variables.md](environment-variables.md).

| Switch | Values | Default | What it does |
| --- | --- | --- | --- |
| `SUNSET_CARD_WAIT` | `0`, `report`, `1` | `1` | Waits for the GPU in 1 s slices: a removed device or a wait past `SUNSET_CARD_WAIT_BOUND_S` (30 s) ends the run with a message instead of a freeze. `report` only times the waits. |
| `SUNSET_VIEW_FINISH_GUARD` | `0`, `report`, `1` | `1` | Bounds the game's own lookup that can spin for ever in a view's draw list (the watchdog then ended the game after 30 s); a missing entry is left out for one frame. |
| `SUNSET_WEATHER_FIX` | `0`, `1` | `1` | Dynamic weather and season fixes (from sov87/larp-weather-fix): weather keeps changing as the game's schedule says instead of getting stuck after missions. |
| `SUNSET_PATCH_CLZERO`, `SUNSET_PATCH_WAITS` | `0`, `1`, `report` | `1` | The console's `clzero`, `monitorx` and `mwaitx` instructions, missing on Intel processors, are replaced in the game's code at their first use instead of being emulated at every use (from Gimzzy, credit DropItLikeItsHot). |
| `SUNSET_INFLATE` | `libdeflate`, `zlib-rs` | `libdeflate` | The game's compressed DirectStorage chunks are decoded by libdeflate in one call (about 25 % less worker time, measured by Darner); a chunk it does not take goes through zlib-rs as before (from Darner). |
| `SUNSET_MOUSE_SMOOTH` | `auto`, `off`, `0.35`..`1.0` | `auto` | Mouse look: the camera reads the mouse once per engine tick, small leftovers are carried to the next frame instead of lost (no judder on slow pans), direction changes and flicks pass at once, and the game's "looked lately" state is held 150 ms (from LarpCeption). |
| `SUNSET_THROTTLE_RAMP_MS` | milliseconds | `400` | Keyboard gas while driving and the left-mouse throttle in a pilot's seat rise from 0 to 100 % over this time instead of at once, and drop at once when released. `0`: at once. |
| `SUNSET_TITLE_TEXTURES_IN_HEAPS` | `0`, `1` | `1` on Linux | The game's textures and render targets are placed in memory heaps that stay instead of one allocation each, so a late read of a texture the game freed finds memory instead of crashing the GPU (larp #1181). |
| `SUNSET_KEYBOARD_LAYOUT` | `azerty`, `qwerty` | from the system | Keyboard layout for the menus' keys. |
