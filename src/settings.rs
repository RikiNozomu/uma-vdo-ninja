//! `settings.txt` in the plugin folder (`hachimi\uma-vdo-ninja\`):
//! `key = value` lines. Every save writes all keys.

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::api;

pub const PLUGIN_DIR: &str = "uma-vdo-ninja";
const FILE_NAME: &str = "settings.txt";

/// The stream's ID, kept between runs so the link stays the same.
pub const STREAM_ID: &str = "stream_id";
/// Start streaming with the game (menu toggle).
pub const AUTO_START: &str = "auto_start";
/// Picture height limit; the width follows the game's shape.
pub const HEIGHT: &str = "height";
pub const FPS: &str = "fps";
pub const BITRATE_KBPS: &str = "bitrate_kbps";
/// `auto`, `cpu`, or a graphics card's name.
pub const ENCODER: &str = "encoder";

static VALUES: Mutex<Option<BTreeMap<String, String>>> = Mutex::new(None);

/// Hachimi's folder (`...\UmamusumePrettyDerby\hachimi`); "." without the API (tests).
pub fn hachimi_dir() -> PathBuf {
    let Some(api) = api::try_get() else { return PathBuf::from(".") };
    let base = unsafe { (api.hachimi_get_base_dir)() };
    if base.is_null() {
        PathBuf::from(".")
    } else {
        PathBuf::from(unsafe { CStr::from_ptr(base) }.to_string_lossy().into_owned())
    }
}

pub fn plugin_dir() -> PathBuf {
    hachimi_dir().join(PLUGIN_DIR)
}

fn path() -> PathBuf {
    plugin_dir().join(FILE_NAME)
}

pub fn parse(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .filter(|(k, _)| !k.is_empty() && !k.starts_with('#'))
        .collect()
}

fn format(map: &BTreeMap<String, String>) -> String {
    map.iter().map(|(k, v)| format!("{k} = {v}\n")).collect()
}

fn save(map: &BTreeMap<String, String>) {
    let path = path();
    let result = path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|_| fs::write(&path, format(map)));
    if let Err(e) = result {
        api::warn(&format!("cannot save {}: {e}", path.display()));
    }
}

/// (Re)reads settings.txt.
pub fn load() {
    let map = parse(&fs::read_to_string(path()).unwrap_or_default());
    *VALUES.lock().unwrap_or_else(|e| e.into_inner()) = Some(map);
}

fn with<R>(f: impl FnOnce(&mut BTreeMap<String, String>) -> R) -> R {
    let mut guard = VALUES.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(|| parse(&fs::read_to_string(path()).unwrap_or_default()));
    f(map)
}

pub fn get_bool(key: &str, default: bool) -> bool {
    with(|m| m.get(key).map(|v| v == "true").unwrap_or(default))
}

pub fn get_string(key: &str) -> Option<String> {
    with(|m| m.get(key).cloned())
}

/// A whole number within `range`; `default` when missing or unreadable.
pub fn get_u32(key: &str, default: u32, range: std::ops::RangeInclusive<u32>) -> u32 {
    let value = get_string(key).and_then(|v| v.parse().ok()).unwrap_or(default);
    value.clamp(*range.start(), *range.end())
}

pub fn fps() -> u32 {
    get_u32(FPS, 60, 10..=120)
}

/// Sets one key and saves the whole file.
pub fn set_value(key: &str, value: impl ToString) {
    let map = with(|m| {
        m.insert(key.to_owned(), value.to_string());
        m.clone()
    });
    save(&map);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_key_values() {
        let m = parse("a = true\n# c = 1\nb=0.5\nbad line\n");
        assert_eq!(m.get("a").map(String::as_str), Some("true"));
        assert_eq!(m.get("b").map(String::as_str), Some("0.5"));
        assert_eq!(m.len(), 2);
        assert_eq!(format(&m), "a = true\nb = 0.5\n");
    }
}
