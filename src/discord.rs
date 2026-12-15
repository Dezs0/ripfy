//! Discord Rich Presence mínimo (IPC local por named pipe, sin dependencias).
//! Apagado por defecto. Solo se envía algo al cambiar de canción o al pausar.

use std::{
    io::{Read, Write},
    sync::{Mutex, mpsc},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

/// Application ID de la app "Ripfy" en Discord (público, no es un secreto).
/// Se puede cambiar con `discord_app_id=` en ajustes.txt.
pub const DEFAULT_APP_ID: &str = "";
pub const REPO_URL: &str = "https://github.com/Dezs0/ripfy";

pub enum Update {
    Playing { title: String, artist: String, elapsed_ms: u32, duration_ms: u32 },
    Paused { title: String, artist: String },
    Clear,
}

static TX: Mutex<Option<mpsc::Sender<Update>>> = Mutex::new(None);

pub fn send(u: Update) {
    if let Ok(g) = TX.lock() {
        if let Some(tx) = g.as_ref() {
            let _ = tx.send(u);
        }
    }
}

pub fn stop() {
    if let Ok(mut g) = TX.lock() {
        if let Some(tx) = g.take() {
            let _ = tx.send(Update::Clear);
        }
    }
}

pub fn start(app_id: String) {
    if app_id.is_empty() {
        log::warn!("discord: falta el Application ID");
        return;
    }
    let (tx, rx) = mpsc::channel::<Update>();
    if let Ok(mut g) = TX.lock() {
        *g = Some(tx);
    }
    std::thread::Builder::new()
        .name("discord".into())
        .spawn(move || run(app_id, rx))
        .ok();
}

fn frame(op: u32, v: &Value) -> Vec<u8> {
    let body = v.to_string().into_bytes();
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&op.to_le_bytes());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn read_frame(f: &mut std::fs::File) -> Option<Value> {
    let mut hdr = [0u8; 8];
    f.read_exact(&mut hdr).ok()?;
    let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    let mut body = vec![0u8; len.min(1 << 20)];
    f.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn connect(app_id: &str) -> Option<std::fs::File> {
    for i in 0..10 {
        let path = format!(r"\\.\pipe\discord-ipc-{i}");
        if let Ok(mut f) = std::fs::OpenOptions::new().read(true).write(true).open(&path) {
            if f.write_all(&frame(0, &json!({"v": 1, "client_id": app_id}))).is_ok()
                && read_frame(&mut f).is_some()
            {
                log::info!("discord: conectado ({path})");
                return Some(f);
            }
        }
    }
    None
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn activity(u: &Update) -> Value {
    let buttons = json!([{ "label": "Ripfy: Spotify ultraligero", "url": REPO_URL }]);
    match u {
        Update::Playing { title, artist, elapsed_ms, duration_ms } => {
            let start = now_ms().saturating_sub(*elapsed_ms as u64);
            let mut ts = json!({ "start": start });
            if *duration_ms > 0 {
                ts["end"] = json!(start + *duration_ms as u64);
            }
            json!({
                "type": 2,
                "details": trunc(title),
                "state": trunc(&format!("de {artist}")),
                "timestamps": ts,
                "buttons": buttons,
            })
        }
        Update::Paused { title, artist } => json!({
            "type": 2,
            "details": trunc(title),
            "state": trunc(&format!("En pausa - {artist}")),
            "buttons": buttons,
        }),
        Update::Clear => Value::Null,
    }
}

fn trunc(s: &str) -> String {
    let t: String = s.chars().take(120).collect();
    if t.chars().count() < 2 { format!("{t}  ") } else { t }
}

fn run(app_id: String, rx: mpsc::Receiver<Update>) {
    let mut pipe: Option<std::fs::File> = None;
    let mut nonce = 0u64;
    while let Ok(mut u) = rx.recv() {
        // Quedarse solo con la última actualización pendiente.
        while let Ok(n) = rx.try_recv() {
            u = n;
        }
        let clear = matches!(u, Update::Clear);
        if pipe.is_none() {
            pipe = connect(&app_id);
        }
        if let Some(f) = pipe.as_mut() {
            nonce += 1;
            let mut args = json!({ "pid": std::process::id() });
            let act = activity(&u);
            if !act.is_null() {
                args["activity"] = act;
            }
            let msg = json!({ "cmd": "SET_ACTIVITY", "args": args, "nonce": nonce.to_string() });
            if f.write_all(&frame(1, &msg)).is_err() || read_frame(f).is_none() {
                pipe = None; // Discord cerrado: se reintenta en la próxima actualización.
            }
        }
        if clear {
            // Dar tiempo a que se envíe y salir si ya no hay emisor.
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
