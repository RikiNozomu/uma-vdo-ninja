//! Notices that the game is closing, to end the stream first (window thread).
//! Everything is passed on to the game and to the other plugins.

#![cfg(windows)]

use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use crate::{api, stream, sys};

const WM_DESTROY: u32 = 0x0002;
const WM_ENDSESSION: u32 = 0x0016;
/// The most the game's exit may be held up.
const GOODBYE: Duration = Duration::from_millis(1500);

static PREV: AtomicIsize = AtomicIsize::new(0);

/// At game ready. Without it the stream still dies with the game's process;
/// viewers only notice some seconds later.
pub fn install() {
    if PREV.load(Ordering::Acquire) != 0 {
        return;
    }
    match sys::game_window().map(|hwnd| sys::subclass(hwnd, wnd_proc)) {
        Some(prev) if prev != 0 => PREV.store(prev, Ordering::Release),
        _ => api::warn("game window not found: viewers are not told when the game closes"),
    }
}

unsafe extern "system" fn wnd_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    // Not WM_CLOSE: the game may still ask "are you sure?".
    if msg == WM_DESTROY || (msg == WM_ENDSESSION && wparam != 0) {
        let _ = std::panic::catch_unwind(|| stream::shutdown(GOODBYE));
    }
    sys::call_window_proc(PREV.load(Ordering::Acquire), hwnd, msg, wparam, lparam)
}
