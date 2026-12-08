//! Where a build keeps what mouse and keyboard reads and hooks
//! (`sunset_hle::mousehook`) and what the button prompts hook
//! (`sunset_hle::prompts`), by the executable's BLAKE3. Ported from Sunset's
//! `sunset-hle/src/mousehook.rs` and `sunset-game/src/lib.rs` (the same
//! build, the same offsets).

/// Offsets in the image of one build.
#[derive(Debug, Clone, Copy)]
pub struct InputHooks {
    pub blake3: &'static str,
    /// `look_pull`: fills the camera's look block (`+0` heading, `+4`
    /// pitch, radians; `+0x30`, `+0x34` the zoom's scale) from the pad, for
    /// both the orbit and the first-person cameras.
    pub look_pull: usize,
    /// Its first whole instructions (push r15, r14, rsi, rdi, rbp, rbx).
    pub look_pull_entry: &'static [u8],
    /// The call of `camFollowAutoCenter::Update(this, flag)` in the vehicle
    /// camera, and its bytes (`E8 rel32`).
    pub auto_centre_call: usize,
    pub auto_centre_call_bytes: [u8; 5],
    pub globals: InputGlobals,
    /// The pointer through which the UI runtime builds a movie's address.
    pub prompt_movie_address_builder: u32,
    /// The UI runtime's string assignment from C text.
    pub prompt_string_assign: u32,
}

/// Globals read (never written) to tell gameplay from menus and to find the
/// player's vehicle seat.
#[derive(Debug, Clone, Copy)]
pub struct InputGlobals {
    /// u32 milliseconds of the title's clock.
    pub engine_time_ms: usize,
    /// Bytes, non-zero while the front end, a user pause, a menu pause or a
    /// system pause is up.
    pub ui_frontend_active: usize,
    pub user_pause: usize,
    pub menu_pause: usize,
    pub sys_pause: usize,
    /// u32, non-zero while some other pause is up.
    pub extra_pause: usize,
    /// The modal UI manager (`+0x14` u32 count of modals up).
    pub ui_modal_manager: usize,
    /// The local player's ped (null before the world).
    pub local_player: usize,
    /// The HUD manager (`+0x20` its components sorted by hash, `+0x28` u16
    /// their count) and the state function of a standard component.
    pub ui_hud_manager: usize,
    pub hud_standard_state_fn: usize,
    /// The ped components' stride (u32), map (u16 slots) and pools.
    pub ped_component_stride: usize,
    pub ped_component_map: usize,
    pub ped_component_pools: usize,
    /// The ped pool, and the entity pools' ped entry.
    pub ped_pool: usize,
    pub entity_pool_ped: usize,
    /// The per-entity-type component registry (stride 0x238).
    pub component_registry: usize,
}

const RETAIL: InputHooks = InputHooks {
    blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    look_pull: 0x00e4_e3d0,
    look_pull_entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
    // 0x1407c5ee1 -> 0x140b69900.
    auto_centre_call: 0x007c_5ee1,
    auto_centre_call_bytes: [0xE8, 0x1A, 0x3A, 0x3A, 0x00],
    globals: InputGlobals {
        engine_time_ms: 0x0abb_ef40,
        ui_frontend_active: 0x0984_8c01,
        user_pause: 0x0abb_e2e0,
        menu_pause: 0x0abb_e2e1,
        sys_pause: 0x0744_6278,
        extra_pause: 0x0745_3ed0,
        ui_modal_manager: 0x09e2_4df8,
        local_player: 0x0ab5_6e38,
        ui_hud_manager: 0x0999_abd8,
        hud_standard_state_fn: 0x04df_8430,
        ped_component_stride: 0x0abb_eecc,
        ped_component_map: 0x0abb_eed8,
        ped_component_pools: 0x0abb_eee8,
        ped_pool: 0x0abb_6918,
        entity_pool_ped: 0x0abb_e7d8,
        component_registry: 0x0abb_f3b0,
    },
    prompt_movie_address_builder: 0x62f_3388,
    prompt_string_assign: 0xeb_ba60,
};

const BUILDS: &[InputHooks] = &[RETAIL];

/// The offsets of the build with this BLAKE3 hash, if we have them.
pub fn hooks(blake3_hex: &str) -> Option<&'static InputHooks> {
    BUILDS.iter().find(|h| h.blake3.eq_ignore_ascii_case(blake3_hex))
}

#[cfg(test)]
mod tests {
    /// The call's displacement reaches `camFollowAutoCenter::Update` at
    /// 0x140b69900.
    #[test]
    fn the_auto_centre_call_names_its_target() {
        let h = super::RETAIL;
        let b = h.auto_centre_call_bytes;
        let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
        assert_eq!(b[0], 0xE8);
        assert_eq!((h.auto_centre_call as i64 + 5 + i64::from(rel)) as usize, 0x00b6_9900);
    }
}
