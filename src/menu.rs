//! Hachimi menu section: start / stop, the link, the encoder, auto start.

use std::ffi::{c_char, c_void};
use std::sync::Mutex;

use crate::stream::{self, State};
use crate::{api, settings};

unsafe fn label(ui: *mut c_void, text: &str) {
    let t = api::cstr(text);
    (api::get().gui_ui_label)(ui, t.as_ptr());
}

unsafe fn small(ui: *mut c_void, text: &str) {
    let t = api::cstr(text);
    (api::get().gui_ui_small)(ui, t.as_ptr());
}

unsafe fn button(ui: *mut c_void, text: &str) -> bool {
    let t = api::cstr(text);
    (api::get().gui_ui_button)(ui, t.as_ptr())
}

/// The saved stream ID; made on first use, and again if the file holds a bad one.
pub fn stream_id() -> String {
    settings::get_string(settings::STREAM_ID).filter(|id| stream::valid_stream_id(id)).unwrap_or_else(random_id)
}

fn random_id() -> String {
    let id = stream::new_stream_id();
    settings::set_value(settings::STREAM_ID, &id);
    id
}

fn state_text(state: State, viewers: usize) -> String {
    match state {
        State::Idle => "Not streaming".to_owned(),
        State::Starting => "Connecting to VDO.Ninja...".to_owned(),
        State::Live => format!("LIVE, {viewers} watching"),
        State::Reconnecting => format!("Connection to VDO.Ninja lost, trying again... ({viewers} watching)"),
        State::Stopping => "Stopping...".to_owned(),
    }
}

pub fn draw(ui: *mut c_void) {
    unsafe {
        let heading = api::cstr("Stream to VDO.Ninja");
        (api::get().gui_ui_heading)(ui, heading.as_ptr());
        let status = stream::status();
        let viewers = stream::media().map_or(0, |m| m.viewers());
        label(ui, &state_text(status.state, viewers));
        if !status.error.is_empty() {
            label(ui, &format!("Problem: {}", status.error));
        }

        if status.state == State::Live && !crate::audio::hearing() {
            small(ui, "No sound from the game yet");
        }

        let on = !matches!(status.state, State::Idle | State::Stopping);
        if on {
            if button(ui, "Stop streaming") {
                stream::stop();
            }
        } else if button(ui, "Start streaming") {
            stream::start(stream::Config::new(stream_id()));
        }

        let url = stream::view_url(&stream_id());
        label(ui, &url);
        if button(ui, "Copy URL") {
            #[cfg(windows)]
            let copied = crate::sys::copy_text(&url);
            #[cfg(not(windows))]
            let copied = false;
            api::notify(if copied { "Stream URL copied" } else { "The clipboard is busy, try again" });
        }
        if button(ui, "Random stream ID") {
            let id = random_id();
            if on {
                // The old link stops working at once.
                stream::start(stream::Config::new(id));
            }
        }
        small(ui, "Anyone with the URL can watch. A new ID makes the old URL useless.");

        let mut auto = settings::get_bool(settings::AUTO_START, false);
        let text = api::cstr("Start streaming when the game starts");
        if (api::get().gui_ui_checkbox)(ui, text.as_ptr(), &mut auto) {
            settings::set_value(settings::AUTO_START, auto);
        }
        #[cfg(windows)]
        encoder_choice(ui);
    }
}

#[cfg(windows)]
unsafe fn encoder_choice(ui: *mut c_void) {
    use crate::encoder;
    let cards = encoder::cards();
    let saved = settings::get_string(settings::ENCODER).unwrap_or_else(|| encoder::AUTO.to_owned());
    let mut choices = vec![
        (encoder::AUTO.to_owned(), "Automatic".to_owned()),
        (encoder::CPU.to_owned(), "CPU (slower game)".to_owned()),
    ];
    choices.extend(cards.iter().map(|c| (c.clone(), c.clone())));
    let mut selected = match choices.iter().position(|(key, _)| *key == saved) {
        Some(i) => i,
        None => {
            choices.push((saved.clone(), format!("{saved} (not connected)")));
            choices.len() - 1
        }
    } as i32;
    label(ui, "Video encoder");
    let labels: Vec<&str> = choices.iter().map(|(_, l)| l.as_str()).collect();
    if combo(ui, "uma-vdo-ninja-encoder", &mut selected, &labels) {
        if let Some((key, _)) = choices.get(selected as usize) {
            settings::set_value(settings::ENCODER, key);
            crate::capture::settings_changed();
        }
    }
    if button(ui, "Look for encoders again") {
        encoder::refresh_cards();
    }
    let active = encoder::active();
    if !active.is_empty() {
        small(ui, &format!("Encoding on {active}"));
    }
}

unsafe fn combo(ui: *mut c_void, id: &str, selected: &mut i32, items: &[&str]) -> bool {
    static SEARCH: Mutex<[u8; 64]> = Mutex::new([0; 64]);
    let id = api::cstr(id);
    let items: Vec<_> = items.iter().map(|i| api::cstr(i)).collect();
    let pointers: Vec<*const c_char> = items.iter().map(|i| i.as_ptr()).collect();
    let mut search = SEARCH.lock().unwrap_or_else(|e| e.into_inner());
    (api::get().gui_ui_combo_menu)(
        ui,
        id.as_ptr(),
        selected,
        pointers.as_ptr(),
        pointers.len(),
        search.as_mut_ptr() as *mut c_char,
        search.len(),
    )
}
