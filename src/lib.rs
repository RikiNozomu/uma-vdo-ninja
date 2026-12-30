//! uma-vdo-ninja — Hachimi Edge plugin (API v3) for Umamusume (Global, Windows).
//!
//! Streams the game's picture and sound straight to VDO.Ninja: no OBS, no
//! browser on this side. See `stream.rs` (connection), `capture.rs` and
//! `encoder.rs` (picture), `audio.rs` (sound).

// Off Windows only the stream itself is used (tests, `examples/fake_game.rs`).
#![cfg_attr(not(windows), allow(dead_code))]

mod api;
pub mod audio;
#[cfg(windows)]
pub mod capture;
#[cfg(windows)]
pub mod encoder;
mod fanout;
mod h264;
mod menu;
pub mod settings;
pub mod stream;
#[cfg(windows)]
mod sys;
#[cfg(windows)]
mod wndproc;

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Once;

use api::{Api, GetApiFn};

pub const TAG: &str = "uma-vdo-ninja";
const REQUIRED_API_VERSION: i32 = 3;

/// Entry point. Hachimi looks this symbol up after LoadLibrary.
#[no_mangle]
pub extern "C" fn hachimi_init_v3(get_api: Option<GetApiFn>, version: i32) -> i32 {
    let Some(get_api) = get_api else { return 0 };
    if version < REQUIRED_API_VERSION {
        return 0;
    }
    let Some(api) = Api::load(get_api) else { return 0 };
    let api = api::set(api);
    settings::load();
    unsafe {
        (api.gui_register_menu_section)(Some(menu_section), std::ptr::null_mut());
        #[cfg(windows)]
        if !(api.hachimi_register_present_callback)(Some(capture::on_present), std::ptr::null_mut()) {
            api::error("present callback unavailable: this Hachimi cannot run the plugin");
        }
    }
    api::info("plugin loaded");
    1
}

/// With the first picture the game shows: its window exists by then.
#[cfg_attr(not(windows), allow(dead_code))]
fn first_frame() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        #[cfg(windows)]
        {
            wndproc::install();
            encoder::refresh_cards();
        }
        if settings::get_bool(settings::AUTO_START, false) {
            stream::start(stream::Config::new(menu::stream_id()));
        }
    });
}

extern "C" fn menu_section(ui: *mut c_void, _userdata: *mut c_void) {
    if catch_unwind(AssertUnwindSafe(|| menu::draw(ui))).is_err() {
        api::error("menu panicked");
    }
}
