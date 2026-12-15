//! Motor de audio oficial de Spotify (Spotify Soloist).
//!
//! Se usa cuando Spotify niega las claves de audio a librespot. Ripfy descarga Soloist desde
//! los servidores de Spotify (no se redistribuye), lo arranca oculto con la clave del propio
//! usuario y lo controla por su API WebSocket local (127.0.0.1).
//! Docs: https://developer.spotify.com/documentation/soloist

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::Duration,
};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use log::{info, warn};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMsg;

pub const DOWNLOAD_URL: &str =
    "https://soloist-builds.spotifycdn.com/soloist_release_windows_x86_64.zip";
pub const KEY_PAGE: &str = "https://developer.spotify.com/dashboard/soloist";
const EXIT_EXPIRED: i32 = 10;

fn base() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(crate::data_dir)
        .join("ripfy")
}
fn bin_dir() -> PathBuf {
    base().join("soloist")
}
fn data_dir() -> PathBuf {
    base().join("soloist-data")
}
fn cache_dir() -> PathBuf {
    base().join("soloist-cache")
}

fn find_exe(dir: &Path) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(x) = find_exe(&p) {
                return Some(x);
            }
        } else if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("soloist.exe")) {
            return Some(p);
        }
    }
    None
}

pub fn installed_exe() -> Option<PathBuf> {
    find_exe(&bin_dir())
}

/// Descarga y descomprime Soloist desde el CDN de Spotify.
pub async fn download(session: &librespot_core::session::Session) -> Result<PathBuf, String> {
    info!("soloist: descargando {DOWNLOAD_URL}");
    let req = http::Request::builder()
        .method("GET")
        .uri(DOWNLOAD_URL)
        .body(Bytes::new())
        .map_err(|e| e.to_string())?;
    let zip_bytes = session
        .http_client()
        .request_body(req)
        .await
        .map_err(|e| format!("descarga de Soloist: {e}"))?;
    let dir = bin_dir();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes.to_vec()))
        .map_err(|e| format!("zip de Soloist: {e}"))?;
    for i in 0..z.len() {
        let mut f = z.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = f.enclosed_name() else { continue };
        let out = dir.join(rel);
        if f.is_dir() {
            let _ = std::fs::create_dir_all(&out);
            continue;
        }
        if let Some(p) = out.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let mut w = std::fs::File::create(&out).map_err(|e| e.to_string())?;
        std::io::copy(&mut f, &mut w).map_err(|e| e.to_string())?;
    }
    let exe = find_exe(&dir).ok_or("el zip de Soloist no trae soloist.exe")?;
    info!("soloist: instalado en {}", exe.display());
    Ok(exe)
}

static CHILD: Mutex<Option<Child>> = Mutex::new(None);

pub fn kill() {
    if let Ok(mut g) = CHILD.lock() {
        if let Some(mut c) = g.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Resultado de arrancar: o un canal de comandos, o "caducado" para descargar de nuevo.
pub enum Started {
    Ok(mpsc::UnboundedSender<Value>),
    Expired,
}

/// Arranca soloist.exe oculto y conecta por WebSocket. Los eventos se entregan a `on_event`.
pub async fn start<F>(exe: &Path, api_key: &str, volume: u8, on_event: F) -> Result<Started, String>
where
    F: Fn(Value) + Send + 'static,
{
    kill();
    // Por si quedó uno huérfano de una sesión anterior de Ripfy (mismo directorio de datos).
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/IM", "soloist.exe", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .status();
    }
    let data = data_dir();
    let _ = std::fs::create_dir_all(&data);
    let _ = std::fs::create_dir_all(cache_dir());
    let _ = std::fs::remove_file(data.join("ws.port"));
    let _ = std::fs::remove_file(data.join("ws.addr"));
    let log_path = crate::data_dir().join("soloist.log");
    let logf = std::fs::File::create(&log_path).map_err(|e| e.to_string())?;

    let mut cmd = Command::new(exe);
    cmd.args(["--device-name", "Ripfy", "--api-key", api_key])
        .arg("--data-dir")
        .arg(&data)
        .arg("--cache-dir")
        .arg(cache_dir())
        .args(["--cache-size", "100", "--initial-volume", &volume.to_string(), "--ws", "127.0.0.1:0"])
        .stdin(Stdio::null())
        .stdout(logf.try_clone().map_err(|e| e.to_string())?)
        .stderr(logf);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // La clave va en los argumentos: no se registra en el log.
    info!("soloist: arrancando {}", exe.display());
    let child = cmd.spawn().map_err(|e| format!("no se pudo arrancar Soloist: {e}"))?;
    *CHILD.lock().map_err(|_| "lock")? = Some(child);

    // Esperar a que publique el puerto del WebSocket.
    let mut port = None;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if let Ok(p) = std::fs::read_to_string(data.join("ws.port")) {
            if let Ok(n) = p.trim().parse::<u16>() {
                port = Some(n);
                break;
            }
        }
        let exited = CHILD
            .lock()
            .ok()
            .and_then(|mut g| g.as_mut().and_then(|c| c.try_wait().ok().flatten()));
        if let Some(st) = exited {
            let code = st.code().unwrap_or(-1);
            let tail = std::fs::read_to_string(&log_path).unwrap_or_default();
            let tail: String = tail.lines().rev().take(5).collect::<Vec<_>>().join(" | ");
            warn!("soloist: salió con código {code}: {tail}");
            if code == EXIT_EXPIRED {
                return Ok(Started::Expired);
            }
            return Err(format!("Soloist se cerró (código {code}). {tail}"));
        }
    }
    let port = port.ok_or("Soloist no abrió su puerto local a tiempo")?;
    let url = format!("ws://127.0.0.1:{port}");
    let (ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .map_err(|e| format!("conexión con Soloist: {e}"))?;
    info!("soloist: conectado a {url}");
    let (mut wr, mut rd) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

    tokio::spawn(async move {
        while let Some(v) = rx.recv().await {
            if wr.send(WsMsg::Text(v.to_string().into())).await.is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(Ok(m)) = rd.next().await {
            if let WsMsg::Text(t) = m {
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    on_event(v);
                }
            }
        }
        warn!("soloist: WebSocket cerrado");
        on_event(json!({"type": "event", "event": "ripfy_disconnected"}));
    });
    let _ = tx.send(json!({"type": "command", "command": "get_auth_state"}));
    let _ = tx.send(json!({"type": "command", "command": "get_state"}));
    Ok(Started::Ok(tx))
}

pub fn cmd(name: &str) -> Value {
    json!({"type": "command", "command": name})
}
