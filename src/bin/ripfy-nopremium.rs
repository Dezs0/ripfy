//! Ripfy NOPREMIUM: para cuentas gratuitas de Spotify.
//!
//! Spotify no deja reproducir desde programas externos sin Premium, así que esta variante
//! abre el reproductor web OFICIAL (open.spotify.com, con sus anuncios, sin tocar nada) en una
//! ventana mínima de Microsoft Edge en modo aplicación: sin pestañas, sin barra de direcciones,
//! con un perfil propio (la sesión queda guardada) y con lo mínimo activado para gastar poco.

#![windows_subsystem = "windows"]

use std::{path::PathBuf, process::Command};

fn edge_path() -> Option<PathBuf> {
    let mut cands = Vec::new();
    for var in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(var) {
            cands.push(PathBuf::from(base).join(r"Microsoft\Edge\Application\msedge.exe"));
        }
    }
    cands.into_iter().find(|p| p.exists())
}

fn message(text: &str) {
    use std::os::windows::ffi::OsStrExt;
    let w = |s: &str| std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let (t, c) = (w(text), w("Ripfy NOPREMIUM"));
    unsafe {
        winapi::um::winuser::MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x40);
    }
}

fn main() {
    let Some(edge) = edge_path() else {
        message("No se encontró Microsoft Edge, que viene con Windows 10 y 11.\nInstálalo desde microsoft.com/edge y vuelve a abrir Ripfy NOPREMIUM.");
        return;
    };
    let profile = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(r"ripfy\nopremium-perfil");
    let _ = std::fs::create_dir_all(&profile);

    let mut cmd = Command::new(edge);
    cmd.arg("--app=https://open.spotify.com/")
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--window-size=1000,680",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-sync",
            "--disable-features=msEdgeSidebarV2,msHubApps,msShoppingExp,EdgeCollections,msEdgeTranslate,Translate,msUndersideButton",
            "--force-dark-mode",
            "--enable-features=WebUIDarkMode",
            "--renderer-process-limit=2",
        ]);
    if let Err(e) = cmd.spawn() {
        message(&format!("No se pudo abrir Edge: {e}"));
    }
}
