//! The few Win32 calls the plugin needs besides Direct3D, declared by hand.

#![cfg(windows)]

use std::ffi::{c_char, c_void};

/// Window procedure (`WNDPROC`), handles as isize.
pub type WndProc = unsafe extern "system" fn(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    fn GetCurrentProcessId() -> u32;
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    fn GlobalLock(memory: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(memory: *mut c_void) -> i32;
    fn GlobalFree(memory: *mut c_void) -> *mut c_void;
}

#[link(name = "user32")]
extern "system" {
    fn EnumWindows(cb: unsafe extern "system" fn(hwnd: isize, lparam: isize) -> i32, lparam: isize) -> i32;
    fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    fn GetClassNameW(hwnd: isize, buf: *mut u16, max: i32) -> i32;
    fn IsWindowVisible(hwnd: isize) -> i32;
    fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    fn CallWindowProcW(prev: isize, hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn OpenClipboard(owner: isize) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, memory: *mut c_void) -> *mut c_void;
    fn CloseClipboard() -> i32;
}

const GWLP_WNDPROC: i32 = -4;
const GMEM_MOVEABLE: u32 = 2;
const CF_UNICODETEXT: u32 = 13;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Handle of an already loaded DLL, if it is loaded.
pub fn module(name: &str) -> Option<*mut c_void> {
    let h = unsafe { GetModuleHandleW(wide(name).as_ptr()) };
    (!h.is_null()).then_some(h)
}

/// Address of an export, if present.
pub fn export(module: *mut c_void, name: &str) -> Option<usize> {
    let name = std::ffi::CString::new(name).ok()?;
    let p = unsafe { GetProcAddress(module, name.as_ptr()) };
    (!p.is_null()).then_some(p as usize)
}

unsafe extern "system" fn find_cb(hwnd: isize, out: isize) -> i32 {
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid != GetCurrentProcessId() || IsWindowVisible(hwnd) == 0 {
        return 1;
    }
    let mut buf = [0u16; 64];
    let n = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
    if String::from_utf16_lossy(&buf[..n]) == "UnityWndClass" {
        *(out as *mut isize) = hwnd;
        return 0;
    }
    1
}

/// The game's main window (Unity's, in this process), if it exists yet.
pub fn game_window() -> Option<isize> {
    let mut found: isize = 0;
    unsafe { EnumWindows(find_cb, &mut found as *mut isize as isize) };
    (found != 0).then_some(found)
}

/// Installs `proc` as the window procedure; returns the previous one (0 = failed).
pub fn subclass(hwnd: isize, proc: WndProc) -> isize {
    unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc as usize as isize) }
}

pub fn call_window_proc(prev: isize, hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    unsafe {
        if prev == 0 {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        } else {
            CallWindowProcW(prev, hwnd, msg, wparam, lparam)
        }
    }
}

/// Puts text on the clipboard.
pub fn copy_text(text: &str) -> bool {
    let text = wide(text);
    unsafe {
        if OpenClipboard(game_window().unwrap_or(0)) == 0 {
            return false;
        }
        EmptyClipboard();
        let memory = GlobalAlloc(GMEM_MOVEABLE, text.len() * 2);
        let target = if memory.is_null() { memory } else { GlobalLock(memory) };
        let mut done = false;
        if !target.is_null() {
            std::ptr::copy_nonoverlapping(text.as_ptr(), target as *mut u16, text.len());
            GlobalUnlock(memory);
            // The clipboard owns the memory from here on.
            done = !SetClipboardData(CF_UNICODETEXT, memory).is_null();
        }
        if !done && !memory.is_null() {
            GlobalFree(memory);
        }
        CloseClipboard();
        done
    }
}
