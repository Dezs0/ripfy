//! Registro mínimo a archivo (%APPDATA%\ripfy\ripfy.log), para saber qué pasó si algo falla.

use std::{
    fs::File,
    io::{BufWriter, Write},
    path::Path,
    sync::Mutex,
};

struct FileLog(Mutex<BufWriter<File>>);

/// Se activa cuando Spotify niega la clave de audio (librespot no puede descifrar).
pub static KEY_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl log::Log for FileLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        // Nuestro código y librespot a nivel info; el resto solo avisos y errores.
        let t = m.target();
        if t.starts_with("symphonia") {
            return m.level() <= log::Level::Error;
        }
        if t.starts_with("ripfy") || t.starts_with("librespot") {
            m.level() <= log::Level::Info
        } else {
            m.level() <= log::Level::Warn
        }
    }

    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        if r.target().starts_with("librespot_core::audio_key") && r.level() <= log::Level::Error {
            KEY_REFUSED.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut f) = self.0.lock() {
            let _ = writeln!(f, "{secs} {:<5} {}: {}", r.level(), r.target(), r.args());
            if r.level() <= log::Level::Warn {
                let _ = f.flush();
            }
        }
    }

    fn flush(&self) {
        if let Ok(mut f) = self.0.lock() {
            let _ = f.flush();
        }
    }
}

pub fn init(path: &Path) {
    if let Ok(f) = File::create(path) {
        let l = Box::leak(Box::new(FileLog(Mutex::new(BufWriter::new(f)))));
        if log::set_logger(l).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
    }
}
