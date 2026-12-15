//! Ajustes mínimos guardados en %APPDATA%\ripfy\ajustes.txt (clave=valor).

use std::collections::BTreeMap;

fn path() -> std::path::PathBuf {
    crate::data_dir().join("ajustes.txt")
}

fn load() -> BTreeMap<String, String> {
    std::fs::read_to_string(path())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect()
}

fn set(k: &str, v: &str) {
    let mut m = load();
    m.insert(k.into(), v.into());
    let txt: String = m.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    let _ = std::fs::write(path(), txt);
}

/// Por defecto, la X minimiza a la bandeja.
pub fn close_to_tray() -> bool {
    load().get("bandeja").map(|v| v != "0").unwrap_or(true)
}

pub fn save_close_to_tray(v: bool) {
    set("bandeja", if v { "1" } else { "0" });
}

/// Modo oscuro: si nunca se eligió, sigue a Windows.
pub fn dark() -> bool {
    match load().get("tema").map(String::as_str) {
        Some("oscuro") => true,
        Some("claro") => false,
        _ => crate::theme::system_dark(),
    }
}

pub fn save_dark(v: bool) {
    set("tema", if v { "oscuro" } else { "claro" });
}

/// Clave de Spotify Soloist del propio usuario (solo se guarda en su PC).
pub fn soloist_key() -> Option<String> {
    load().get("soloist_clave").cloned().filter(|k| !k.is_empty())
}

pub fn save_soloist_key(k: &str) {
    set("soloist_clave", k);
}
