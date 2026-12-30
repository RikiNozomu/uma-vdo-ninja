//! Bindings to the Hachimi Edge plugin API (v3, resolved by name through `get_api`).
//! Signatures mirror `src/core/plugin_api.rs` in kairusds/Hachimi-Edge.

use std::ffi::{c_char, c_void, CString};
use std::sync::OnceLock;

pub type GetApiFn = extern "C" fn(name: *const c_char) -> *mut c_void;
pub type UiCallback = extern "C" fn(ui: *mut c_void, userdata: *mut c_void);
pub type PresentCallback = unsafe extern "C" fn(swap_chain: *mut c_void, userdata: *mut c_void);

macro_rules! api_struct {
    ($( $name:ident : $ty:ty ),* $(,)?) => {
        #[allow(dead_code)] // some entries are Windows-only
        pub struct Api { $( pub $name: $ty, )* }

        impl Api {
            /// Resolves every function we use. Returns None if the host lacks one.
            pub fn load(get_api: GetApiFn) -> Option<Api> {
                Some(Api { $(
                    $name: {
                        let p = get_api(concat!(stringify!($name), "\0").as_ptr() as *const c_char);
                        if p.is_null() { return None; }
                        unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
                    },
                )* })
            }
        }
    };
}

api_struct! {
    hachimi_get_base_dir: unsafe extern "C" fn() -> *const c_char,

    // Windows: called on the render thread before every IDXGISwapChain::Present.
    hachimi_register_present_callback:
        unsafe extern "C" fn(cb: Option<PresentCallback>, userdata: *mut c_void) -> bool,

    log: unsafe extern "C" fn(level: i32, target: *const c_char, message: *const c_char),

    gui_register_menu_section:
        unsafe extern "C" fn(cb: Option<UiCallback>, userdata: *mut c_void) -> bool,
    gui_show_notification: unsafe extern "C" fn(message: *const c_char) -> bool,
    gui_ui_heading: unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool,
    gui_ui_label: unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool,
    gui_ui_small: unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool,
    gui_ui_separator: unsafe extern "C" fn(ui: *mut c_void) -> bool,
    gui_ui_checkbox:
        unsafe extern "C" fn(ui: *mut c_void, text: *const c_char, value: *mut bool) -> bool,
    gui_ui_button: unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool,
    // Dropdown (always has a search box). True when the selection changed.
    gui_ui_combo_menu: unsafe extern "C" fn(
        ui: *mut c_void, id: *const c_char, selected_index: *mut i32,
        items: *const *const c_char, item_count: usize,
        search_term: *mut c_char, search_term_len: usize,
    ) -> bool,
}

static API: OnceLock<Api> = OnceLock::new();
pub fn set(api: Api) -> &'static Api {
    API.get_or_init(|| api)
}

/// Panics only if called before `hachimi_init_v3`, which cannot happen:
/// every caller is a callback registered from there.
pub fn try_get() -> Option<&'static Api> {
    API.get()
}

pub fn get() -> &'static Api {
    API.get().expect("api not initialized")
}

/// Lossy CString: interior NULs are dropped instead of failing.
pub fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// Hachimi's log; standard error without a host (tests, examples).
fn log_at(level: i32, msg: &str) {
    let Some(api) = try_get() else {
        eprintln!("{msg}");
        return;
    };
    let (tag, msg) = (cstr(crate::TAG), cstr(msg));
    unsafe { (api.log)(level, tag.as_ptr(), msg.as_ptr()) }
}

pub fn error(msg: &str) {
    log_at(1, msg)
}

pub fn warn(msg: &str) {
    log_at(2, msg)
}

pub fn info(msg: &str) {
    log_at(3, msg)
}

pub fn notify(msg: &str) {
    let msg = cstr(msg);
    unsafe { (get().gui_show_notification)(msg.as_ptr()) };
}
