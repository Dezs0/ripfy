//! Ajustes mínimos guardados en %APPDATA%\ripfy\ajustes.txt (clave=valor).

fn path() -> std::path::PathBuf {
    crate::data_dir().join("ajustes.txt")
}

/// Por defecto, la X minimiza a la bandeja.
pub fn close_to_tray() -> bool {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("bandeja=").map(|v| v.trim() != "0")))
        .unwrap_or(true)
}

pub fn save_close_to_tray(v: bool) {
    let _ = std::fs::write(path(), format!("bandeja={}\n", if v { 1 } else { 0 }));
}
