//! Ripfy: cliente de Spotify mínimo para Windows.
//! Interfaz Win32 nativa (controles del sistema, sin GPU, sin colores propios, sin animaciones).
//! Solo se actualiza cuando pasa algo; mientras suena, el reloj se refresca 1 vez por segundo.

#![windows_subsystem = "windows"]

mod api;
mod log_file;
mod settings;
mod discord;
mod soloist;
mod theme;

static RECONNECTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SOLO_AUTHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn show_window(w: &nwg::Window) {
    w.set_visible(true);
    w.restore();
    w.set_focus();
}

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use api::{Item, Kind};
use librespot_core::{
    authentication::Credentials, cache::Cache, config::SessionConfig, session::Session,
    spotify_uri::SpotifyUri,
};
use librespot_oauth::OAuthClientBuilder;
use librespot_playback::{
    audio_backend,
    config::{AudioFormat, Bitrate, PlayerConfig},
    mixer::{self, Mixer, MixerConfig},
    player::{Player, PlayerEvent},
};
use log::{error, info};
use native_windows_gui as nwg;
use tokio::runtime::Handle;

const OAUTH_SCOPES: &[&str] = &[
    "streaming",
    "user-read-private",
    "user-read-email",
    "user-library-read",
    "user-library-modify",
    "playlist-read-private",
    "playlist-read-collaborative",
    "user-read-playback-state",
    "user-modify-playback-state",
    "user-read-currently-playing",
];

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("ripfy")
}

// ---------------------------------------------------------------- mensajes entre hilos

/// Salida de audio vacía (cuando suena Soloist o no hay dispositivo).
struct NullSink;
impl audio_backend::Sink for NullSink {
    fn write(
        &mut self,
        _p: librespot_playback::decoder::AudioPacket,
        _c: &mut librespot_playback::convert::Converter,
    ) -> audio_backend::SinkResult<()> {
        Ok(())
    }
}

struct Engine {
    session: Session,
    player: Arc<Player>,
    mixer: Arc<dyn Mixer>,
}

enum Msg {
    Ready(Engine),
    LoginFailed(String),
    Player(PlayerEvent),
    Loaded { title: String, items: Vec<Item>, root: bool },
    Status(String),
    /// Soloist listo (canal de comandos) o falló.
    SoloistReady(tokio::sync::mpsc::UnboundedSender<serde_json::Value>),
    SoloistFailed(String),
    SoloistEvent(serde_json::Value),
}

/// Cola de mensajes hacia el hilo de la interfaz + aviso para despertarlo.
#[derive(Clone)]
struct Bus {
    q: Arc<Mutex<Vec<Msg>>>,
    notice: nwg::NoticeSender,
}

// NoticeSender solo guarda un HWND; enviarlo entre hilos es lo que está diseñado para hacer.
unsafe impl Send for Bus {}
unsafe impl Sync for Bus {}

impl Bus {
    fn send(&self, m: Msg) {
        if let Ok(mut q) = self.q.lock() {
            q.push(m);
        }
        self.notice.notice();
    }
    fn drain(&self) -> Vec<Msg> {
        self.q.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }
}

// ---------------------------------------------------------------- login + motor de audio

fn start_engine(rt: Handle, bus: Bus, force_login: bool) {
    std::thread::Builder::new()
        .name("login".into())
        .spawn(move || match build_engine(&rt, &bus, force_login) {
            Ok(e) => bus.send(Msg::Ready(e)),
            Err(e) => {
                error!("login: {e}");
                bus.send(Msg::LoginFailed(e))
            }
        })
        .expect("hilo login");
}

fn build_engine(rt: &Handle, bus: &Bus, force_login: bool) -> Result<Engine, String> {
    let dir = data_dir();
    let cred_file = dir.join("credentials.json");
    if force_login {
        let _ = std::fs::remove_file(&cred_file);
    }
    let cache = Cache::new(Some(&dir), Some(&dir), None, None).map_err(|e| format!("caché: {e}"))?;
    let session_config = SessionConfig::default();

    let (creds, from_cache) = match cache.credentials() {
        Some(c) => (c, true),
        None => {
            bus.send(Msg::Status(
                "Inicia sesión en el navegador que se abrió y vuelve aquí...".into(),
            ));
            info!("OAuth: iniciando");
            let client = OAuthClientBuilder::new(
                &session_config.client_id,
                "http://127.0.0.1:8898/login",
                OAUTH_SCOPES.to_vec(),
            )
            .open_in_browser()
            .with_custom_message("Listo. Ya puedes cerrar esta pestaña y volver a Ripfy.")
            .build()
            .map_err(|e| format!("OAuth: {e}"))?;
            let tok = client.get_access_token().map_err(|e| format!("OAuth: {e}"))?;
            api::set_oauth_token(tok.access_token.clone());
            info!("OAuth: token obtenido");
            (Credentials::with_access_token(tok.access_token), false)
        }
    };

    bus.send(Msg::Status("Conectando con Spotify...".into()));
    // Session::new necesita estar dentro del runtime de tokio (usa Handle::current()).
    let session = rt.block_on(async { Session::new(session_config, Some(cache.clone())) });
    const NEED_PREMIUM: &str = "Ripfy necesita una cuenta de Spotify Premium. Spotify no deja reproducir desde programas externos con cuentas gratuitas (tampoco con su propio reproductor oficial para desarrolladores).";
    if let Err(e) = rt.block_on(session.connect(creds, true)) {
        let _ = std::fs::remove_file(&cred_file);
        let es = e.to_string();
        if es.to_lowercase().contains("premium") {
            return Err(NEED_PREMIUM.into());
        }
        return Err(if from_cache {
            format!("La sesión guardada ya no es válida ({e}). Pulsa \"Iniciar sesión\".")
        } else {
            format!("No se pudo conectar: {e}. ¿La cuenta es Premium?")
        });
    }
    info!("Conectado como {}", session.username());
    if let Some(t) = session.get_user_attribute("type") {
        info!("tipo de cuenta: {t}");
        if !t.eq_ignore_ascii_case("premium") {
            session.shutdown();
            let _ = std::fs::remove_file(&cred_file);
            return Err(NEED_PREMIUM.into());
        }
    }

    let mixer_fn = mixer::find(Some("softvol")).ok_or("sin mezclador")?;
    let mixer = mixer_fn(MixerConfig::default()).map_err(|e| format!("mezclador: {e}"))?;
    mixer.set_volume(cache.volume().unwrap_or(u16::MAX / 10 * 7));

    let player_config = PlayerConfig {
        bitrate: Bitrate::Bitrate320, // máximo de Spotify (Ogg Vorbis 320 kbps)
        gapless: true,
        normalisation: false, // señal sin procesar
        ditherer: None,       // salida en coma flotante: no hace falta dither
        ..Default::default()
    };
    let backend = audio_backend::find(None).ok_or("sin salida de audio")?;
    // Con el reproductor oficial (Soloist) configurado, librespot no abre la tarjeta de sonido.
    let use_device = settings::soloist_key().is_none();
    let player = {
        let _g = rt.enter();
        // F32: es el formato nativo de WASAPI en modo compartido (evita conversiones y fallos).
        Player::new(player_config, session.clone(), mixer.get_soft_volume(), move || {
            if !use_device {
                return Box::new(NullSink) as Box<dyn audio_backend::Sink>;
            }
            // Si no hay salida de audio utilizable, no se cae: sigue sin sonido y lo registra.
            match std::panic::catch_unwind(|| backend(None, AudioFormat::F32)) {
                Ok(s) => s,
                Err(_) => {
                    error!("no se pudo abrir la salida de audio de Windows");
                    Box::new(NullSink)
                }
            }
        })
    };

    let mut ch = player.get_player_event_channel();
    let b = bus.clone();
    rt.spawn(async move {
        while let Some(ev) = ch.recv().await {
            b.send(Msg::Player(ev));
        }
    });

    Ok(Engine { session, player, mixer })
}

// ---------------------------------------------------------------- interfaz

#[derive(Default)]
struct Ui {
    window: nwg::Window,
    btn_lib: nwg::Button,
    btn_back: nwg::Button,
    search: nwg::TextInput,
    btn_search: nwg::Button,
    list: nwg::ListView,
    lbl_now: nwg::Label,
    btn_prev: nwg::Button,
    btn_play: nwg::Button,
    btn_next: nwg::Button,
    btn_rew: nwg::Button,
    btn_fwd: nwg::Button,
    chk_shuffle: nwg::CheckBox,
    btn_repeat: nwg::Button,
    btn_cover: nwg::Button,
    btn_login: nwg::Button,
    lbl_vol: nwg::Label,
    vol: nwg::TrackBar,
    status: nwg::Label,
    btn_theme: nwg::Button,
    notice: nwg::Notice,
    timer: nwg::AnimationTimer,
    embed: nwg::EmbedResource,
    icon: nwg::Icon,
    tray: nwg::TrayNotification,
    tray_menu: nwg::Menu,
    tm_show: nwg::MenuItem,
    tm_play: nwg::MenuItem,
    tm_next: nwg::MenuItem,
    tm_to_tray: nwg::MenuItem,
    tm_dark: nwg::MenuItem,
    tm_sep: nwg::MenuSeparator,
    tm_quit: nwg::MenuItem,
    tm_soloist: nwg::MenuItem,
    tm_discord: nwg::MenuItem,
    sw: nwg::Window,
    sw_text: nwg::Label,
    sw_open: nwg::Button,
    sw_key: nwg::TextInput,
    sw_save: nwg::Button,
}

#[derive(Clone, Copy, PartialEq)]
enum Repeat {
    Off,
    All,
    One,
}

struct View {
    title: String,
    items: Vec<Item>,
    sel: Option<usize>,
}

struct App {
    ui: Rc<Ui>,
    rt: Handle,
    bus: Bus,
    engine: Option<Engine>,
    views: Vec<View>,
    queue: Vec<Item>,
    qidx: usize,
    playing: bool,
    pos_ms: u32,
    pos_at: Instant,
    repeat: Repeat,
    rng: u64,
    loaded: bool,
    close_to_tray: bool,
    load_at: Instant,
    fast_ends: u32,
    /// Motor oficial (Soloist) activo: canal de comandos.
    solo: Option<tokio::sync::mpsc::UnboundedSender<serde_json::Value>>,
    solo_starting: bool,
    solo_expected: String,
    /// Paso del tutorial de primer inicio (0 = cerrado).
    wiz: u8,
    logged_in: bool,
    paired: bool,
    discord_last: (String, bool),
    solo_authed: bool,
    /// Aviso modal pendiente: se muestra fuera del manejador (un modal dentro bloquea eventos).
    alert: Option<(String, bool)>,
    pair_hint_shown: bool,
    vol_sent: u32,
    vol_user_at: Instant,
}

impl App {
    fn status(&self, s: &str) {
        self.ui.status.set_text(s);
    }

    fn rand(&mut self, n: usize) -> usize {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng % n.max(1) as u64) as usize
    }

    fn shuffle(&self) -> bool {
        self.ui.chk_shuffle.check_state() == nwg::CheckBoxState::Checked
    }

    fn session(&self) -> Option<Session> {
        let e = self.engine.as_ref()?;
        if e.session.is_invalid() {
            self.reconnect();
            return None;
        }
        Some(e.session.clone())
    }

    /// Si Spotify cerró la conexión, se vuelve a conectar con la sesión guardada.
    fn reconnect(&self) {
        if self.reconnecting_flag() {
            return;
        }
        self.status("Se perdió la conexión con Spotify. Reconectando...");
        log::warn!("sesión inválida: reconectando");
        RECONNECTING.store(true, std::sync::atomic::Ordering::SeqCst);
        start_engine(self.rt.clone(), self.bus.clone(), false);
    }

    fn reconnecting_flag(&self) -> bool {
        RECONNECTING.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn spawn_load<F, Fut>(&self, title: String, root: bool, f: F)
    where
        F: FnOnce(Session) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = api::Res<Vec<Item>>> + Send + 'static,
    {
        let Some(s) = self.session() else { return };
        let bus = self.bus.clone();
        self.rt.spawn(async move {
            let m = match f(s).await {
                Ok(items) => Msg::Loaded { title, items, root },
                Err(e) => {
                    error!("carga: {e}");
                    Msg::Status(format!("Error: {e}"))
                }
            };
            bus.send(m);
        });
    }

    fn load_library(&self) {
        self.status("Cargando biblioteca...");
        self.spawn_load("Biblioteca".into(), true, |s| async move { api::library(&s).await });
    }

    fn show_view(&self) {
        let ui = &self.ui;
        let Some(v) = self.views.last() else { return };
        ui.list.set_redraw(false);
        ui.list.clear();
        for it in &v.items {
            let tag = match it.kind {
                Kind::Album => "[Álbum] ",
                Kind::Playlist if self.views.len() > 1 => "[Playlist] ",
                _ => "",
            };
            let dur = if it.duration_ms > 0 { api::fmt_ms(it.duration_ms) } else { String::new() };
            ui.list
                .insert_items_row(None, &[format!("{tag}{}", it.name), it.sub.clone(), dur]);
        }
        if let Some(s) = v.sel.filter(|&s| s < v.items.len()) {
            ui.list.select_item(s, true);
        }
        if let Some(h) = ui.list.handle.hwnd() {
            theme::list_colors(h);
        }
        ui.list.set_redraw(true);
        let path: Vec<&str> = self.views.iter().map(|v| v.title.as_str()).collect();
        ui.window.set_text(&format!("Ripfy - {}", path.join(" > ")));
        ui.btn_back.set_enabled(self.views.len() > 1);
    }

    fn save_sel(&mut self) {
        let s = self.ui.list.selected_item();
        if let Some(v) = self.views.last_mut() {
            v.sel = s;
        }
    }

    fn back(&mut self) {
        if self.views.len() > 1 {
            self.views.pop();
            self.show_view();
        }
    }

    fn search(&mut self) {
        let q = self.ui.search.text().trim().to_string();
        if q.is_empty() {
            return;
        }
        self.status("Buscando...");
        let qq = q.clone();
        self.spawn_load(format!("Buscar: {q}"), false, move |s| async move {
            api::search(&s, &qq).await
        });
    }

    fn activate(&mut self) {
        let Some(sel) = self.ui.list.selected_item() else { return };
        let Some(v) = self.views.last() else { return };
        let Some(it) = v.items.get(sel).cloned() else { return };
        match it.kind {
            Kind::Track => {
                // La cola son las canciones de la vista actual.
                self.queue = v.items.iter().filter(|i| i.kind == Kind::Track).cloned().collect();
                let idx = v.items[..sel].iter().filter(|i| i.kind == Kind::Track).count();
                self.play_index(idx);
            }
            Kind::Liked => {
                self.status("Cargando...");
                self.spawn_load(it.name, false, |s| async move { api::liked(&s).await });
            }
            Kind::Playlist => {
                self.status("Cargando playlist...");
                let uri = it.uri.clone();
                self.spawn_load(it.name, false, move |s| async move { api::playlist(&s, &uri).await });
            }
            Kind::Album => {
                self.status("Cargando álbum...");
                let uri = it.uri.clone();
                self.spawn_load(it.name, false, move |s| async move { api::album(&s, &uri).await });
            }
        }
    }

    fn play_index(&mut self, i: usize) {
        if self.session().is_none() {
            return;
        }
        let Some(t) = self.queue.get(i) else { return };
        if self.solo.is_none() && settings::soloist_key().is_some() {
            // Motor oficial configurado pero no arrancado: arrancar y tocar al estar listo.
            self.qidx = i;
            self.solo_expected = t.uri.clone();
            self.start_soloist();
            self.update_now();
            return;
        }
        if self.solo.is_some() && !self.solo_authed {
            self.qidx = i;
            self.solo_expected = t.uri.clone();
            self.status("Esperando a que el reproductor oficial quede emparejado (elige \"Ripfy\" en la app de Spotify)...");
            self.update_now();
            return;
        }
        if let Some(tx) = &self.solo {
            self.qidx = i;
            self.solo_expected = t.uri.clone();
            let _ = tx.send(serde_json::json!({"type": "command", "command": "play", "uri": t.uri}));
            self.load_at = Instant::now();
            self.pos_ms = 0;
            self.pos_at = Instant::now();
            self.status("Cargando canción...");
            self.update_now();
            return;
        }
        let Some(e) = &self.engine else { return };
        self.qidx = i;
        match SpotifyUri::from_uri(&t.uri) {
            Ok(u) => {
                log_file::KEY_REFUSED.store(false, std::sync::atomic::Ordering::SeqCst);
                self.load_at = Instant::now();
                e.player.load(u, true, 0);
                self.pos_ms = 0;
                self.pos_at = Instant::now();
                self.status("Cargando canción...");
            }
            Err(err) => self.status(&format!("URI inválida: {err}")),
        }
        self.update_now();
    }

    fn next_index(&mut self, manual: bool) -> Option<usize> {
        let n = self.queue.len();
        if n == 0 {
            return None;
        }
        if self.repeat == Repeat::One && !manual {
            return Some(self.qidx);
        }
        if self.shuffle() && n > 1 {
            let mut j = self.rand(n);
            if j == self.qidx {
                j = (j + 1) % n;
            }
            return Some(j);
        }
        if self.qidx + 1 < n {
            Some(self.qidx + 1)
        } else if self.repeat != Repeat::Off || manual {
            Some(0)
        } else {
            None
        }
    }

    /// ¿Spotify negó el audio? (clave rechazada o pistas que "terminan" al instante).
    /// En ese caso se detiene todo en vez de saltar canciones en bucle.
    fn audio_refused(&mut self) -> bool {
        let quick = self.load_at.elapsed() < Duration::from_secs(4) && !self.playing;
        if quick {
            self.fast_ends += 1;
        } else {
            self.fast_ends = 0;
        }
        let refused = log_file::KEY_REFUSED.load(std::sync::atomic::Ordering::SeqCst);
        if refused || self.fast_ends >= 2 {
            self.fast_ends = 0;
            if let Some(e) = &self.engine {
                e.player.stop();
            }
            self.playing = false;
            self.loaded = false;
            self.ui.timer.stop();
            log::error!("audio denegado por Spotify: se detiene la reproducción");
            if settings::soloist_key().is_some() {
                self.status("Spotify niega el audio a librespot: usando el motor oficial (Soloist)...");
                self.start_soloist();
            } else {
                self.status("Spotify no entrega el audio a librespot para tu cuenta. Configura el motor oficial (Soloist).");
                self.show_soloist_setup();
            }
            return true;
        }
        false
    }

    fn position(&self) -> u32 {
        if self.playing {
            self.pos_ms + self.pos_at.elapsed().as_millis() as u32
        } else {
            self.pos_ms
        }
    }

    fn toggle(&mut self) {
        if let Some(tx) = &self.solo {
            if self.playing {
                let _ = tx.send(soloist::cmd("pause"));
            } else if !self.solo_expected.is_empty() {
                let _ = tx.send(soloist::cmd("play"));
            } else if !self.queue.is_empty() {
                let i = self.qidx;
                self.play_index(i);
            }
            return;
        }
        let Some(e) = &self.engine else { return };
        if self.playing {
            e.player.pause();
        } else if !self.queue.is_empty() {
            e.player.play();
        }
    }

    fn next(&mut self) {
        if let Some(j) = self.next_index(true) {
            self.play_index(j);
        }
    }

    fn prev(&mut self) {
        let Some(e) = &self.engine else { return };
        if self.queue.is_empty() {
            return;
        }
        if self.position() > 3000 && self.loaded {
            if let Some(tx) = &self.solo {
                let _ = tx.send(serde_json::json!({"type": "command", "command": "seek", "position_ms": 0}));
                return;
            }
            e.player.seek(0);
        } else {
            let j = if self.qidx == 0 { self.queue.len() - 1 } else { self.qidx - 1 };
            self.play_index(j);
        }
    }

    fn seek_rel(&mut self, d: i64) {
        if !self.loaded {
            return;
        }
        let p = (self.position() as i64 + d).max(0) as u32;
        if let Some(tx) = &self.solo {
            let _ = tx.send(serde_json::json!({"type": "command", "command": "seek", "position_ms": p}));
            return;
        }
        let Some(e) = &self.engine else { return };
        e.player.seek(p);
    }

    fn set_volume_from_bar(&mut self) {
        let v = self.ui.vol.pos().min(100) as u32;
        self.vol_user_at = Instant::now();
        if let Some(tx) = &self.solo {
            // Solo si cambió de verdad (evita bucles y deriva).
            if v != self.vol_sent && self.solo_authed {
                let _ = tx.send(serde_json::json!({"type": "command", "command": "set_volume", "volume": v}));
                self.vol_sent = v;
            }
        }
        let Some(e) = &self.engine else { return };
        e.mixer.set_volume((v * u16::MAX as u32 / 100) as u16);
        self.ui.lbl_vol.set_text(&format!("Vol {v}%"));
    }

    /// Abre el tutorial (también sirve para configurar Soloist más tarde).
    fn show_soloist_setup(&mut self) {
        let step = if !self.logged_in { 1 } else { 2 };
        self.wizard(step);
    }

    /// Tutorial de primer inicio: 1 sesión, 2 clave Soloist, 3 emparejar, 4 listo.
    fn wizard(&mut self, step: u8) {
        let ui = self.ui.clone();
        self.wiz = step;
        let (title, text, open_txt, next_txt, key) = match step {
            1 => (
                "Paso 1 de 4: inicia sesión",
                if self.logged_in {
                    "Ya iniciaste sesión en Spotify. Pulsa Siguiente.".to_string()
                } else {
                    "Ripfy necesita tu cuenta de Spotify Premium.\r\n\r\nSe abrió (o se abrirá) el navegador para iniciar sesión. Acepta y vuelve aquí: este paso avanza solo.\r\n\r\nSi no se abrió, pulsa \"Iniciar sesión\".".to_string()
                },
                Some("Iniciar sesión"),
                "Siguiente",
                false,
            ),
            2 => (
                "Paso 2 de 4: clave del reproductor oficial",
                "Spotify ya no deja reproducir a programas como librespot con muchas cuentas, así que Ripfy usa el reproductor oficial de Spotify (Soloist).\r\n\r\n1. Pulsa \"Abrir página\" y entra con tu cuenta Premium.\r\n2. Acepta los términos y crea una clave.\r\n3. Pégala abajo y pulsa Guardar. Se guarda solo en este PC.".to_string(),
                Some("Abrir página"),
                "Guardar",
                true,
            ),
            3 => (
                "Paso 3 de 4: emparejar (solo una vez)",
                "Ripfy está descargando y arrancando el reproductor oficial.\r\n\r\n1. Abre la app de Spotify en tu celular (mismo wifi) o en este PC.\r\n2. Toca el icono de dispositivos (abajo).\r\n3. Elige \"Ripfy\".\r\n\r\nEste paso avanza solo cuando quede emparejado.".to_string(),
                None,
                "Ya lo hice",
                false,
            ),
            _ => (
                "Paso 4 de 4: listo",
                "Todo listo. Ya puedes cerrar la app de Spotify y usar Ripfy.\r\n\r\nConsejos: doble clic en una playlist para abrirla y en una canción para tocarla. Las teclas multimedia del teclado funcionan dentro de los juegos. La X manda Ripfy a la bandeja.\r\n\r\nPuedes volver a ver esto desde el menú de la bandeja.".to_string(),
                None,
                "Empezar",
                false,
            ),
        };
        ui.sw.set_text(&format!("Ripfy - {title}"));
        ui.sw_text.set_text(&text);
        match open_txt {
            Some(t) => {
                ui.sw_open.set_text(t);
                ui.sw_open.set_visible(true);
            }
            None => ui.sw_open.set_visible(false),
        }
        ui.sw_save.set_text(next_txt);
        ui.sw_save.set_enabled(step != 1 || self.logged_in);
        ui.sw_key.set_visible(key);
        if key {
            ui.sw_key.set_text(&settings::soloist_key().unwrap_or_default());
        }
        ui.sw.set_visible(true);
        ui.sw.set_focus();
    }

    fn wizard_open(&mut self) {
        match self.wiz {
            1 => {
                self.status("Abriendo el navegador para iniciar sesión...");
                start_engine(self.rt.clone(), self.bus.clone(), true);
            }
            2 => {
                let _ = open::that_detached(soloist::KEY_PAGE);
            }
            _ => {}
        }
    }

    fn wizard_next(&mut self) {
        match self.wiz {
            1 => self.wizard(if settings::soloist_key().is_some() && self.paired { 4 } else { 2 }),
            2 => self.save_soloist_key(),
            3 => self.wizard(4),
            _ => self.wizard_close(),
        }
    }

    fn wizard_close(&mut self) {
        if self.wiz == 4 {
            settings::save_wizard_done();
        }
        self.wiz = 0;
        self.ui.sw.set_visible(false);
        self.ui.window.set_visible(true);
        self.ui.window.set_focus();
    }

    fn save_soloist_key(&mut self) {
        let k = self.ui.sw_key.text().trim().to_string();
        if k.len() < 8 {
            self.alert = Some(("Pega la clave de Soloist que creaste en la página de Spotify.".into(), true));
            return;
        }
        settings::save_soloist_key(&k);
        if self.solo.is_some() {
            // Clave nueva: reiniciar el motor.
            self.solo = None;
            soloist::kill();
        }
        self.start_soloist();
        if self.wiz != 0 {
            if self.paired { self.wizard(4) } else { self.wizard(3) }
        } else {
            self.ui.sw.set_visible(false);
        }
    }

    /// Descarga (si hace falta) y arranca el motor oficial.
    fn start_soloist(&mut self) {
        if self.solo_starting || self.solo.is_some() {
            return;
        }
        let Some(key) = settings::soloist_key() else {
            self.show_soloist_setup();
            return;
        };
        let Some(session) = self.engine.as_ref().map(|e| e.session.clone()) else { return };
        if let Some(e) = &self.engine {
            e.player.stop();
        }
        if let Some(t) = self.queue.get(self.qidx) {
            self.solo_expected = t.uri.clone();
        }
        self.solo_starting = true;
        self.status("Preparando el motor oficial de Spotify (Soloist)...");
        let bus = self.bus.clone();
        let vol = self.ui.vol.pos().min(100) as u8;
        self.rt.spawn(async move {
            let mut tries = 0;
            loop {
                tries += 1;
                let exe = match soloist::installed_exe() {
                    Some(x) if tries == 1 => x,
                    _ => {
                        bus.send(Msg::Status("Descargando el motor oficial de Spotify (Soloist)...".into()));
                        match soloist::download(&session).await {
                            Ok(x) => x,
                            Err(e) => return bus.send(Msg::SoloistFailed(e)),
                        }
                    }
                };
                bus.send(Msg::Status("Arrancando Soloist...".into()));
                let b2 = bus.clone();
                match soloist::start(&exe, &key, vol, move |v| b2.send(Msg::SoloistEvent(v))).await {
                    Ok(soloist::Started::Ok(tx)) => return bus.send(Msg::SoloistReady(tx)),
                    Ok(soloist::Started::Expired) if tries < 2 => continue, // caducó: bajar otra vez
                    Ok(soloist::Started::Expired) => {
                        return bus.send(Msg::SoloistFailed("la versión de Soloist caducó".into()));
                    }
                    Err(e) => return bus.send(Msg::SoloistFailed(e)),
                }
            }
        });
    }

    fn soloist_event(&mut self, v: serde_json::Value) {
        use serde_json::Value;
        let txt = v.to_string();
        let repeated_auth = txt.contains("auth_state") && self.solo_authed && txt.contains("true");
        if repeated_auth {
            return;
        }
        let noisy = txt.contains("queue_changed") || txt.contains("context_changed") || txt.contains("position_sync");
        let cut = if noisy { 120 } else { 400 };
        let cut = (0..=cut.min(txt.len())).rev().find(|i| txt.is_char_boundary(*i)).unwrap_or(0);
        log::info!("soloist evento: {}", &txt[..cut]);
        fn find<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
            match v {
                Value::Object(m) => m.get(k).or_else(|| m.values().find_map(|x| find(x, k))),
                Value::Array(a) => a.iter().find_map(|x| find(x, k)),
                _ => None,
            }
        }
        let name = ["event", "name", "type"]
            .iter()
            .filter_map(|k| v.get(*k).and_then(Value::as_str))
            .find(|n| *n != "event" && *n != "command" && *n != "response")
            .unwrap_or("")
            .to_string();
        let bool_of = |keys: &[&str]| keys.iter().find_map(|k| find(&v, k).and_then(Value::as_bool));
        match name.as_str() {
            "auth_state" => {
                let ok = bool_of(&["authenticated", "is_authenticated", "logged_in", "paired"])
                    .or_else(|| {
                        find(&v, "state").and_then(Value::as_str).map(|s| {
                            let s = s.to_lowercase();
                            s.contains("authenticated") && !s.contains("not") && !s.contains("un")
                                || s.contains("logged_in")
                        })
                    });
                if ok == Some(true) && !self.solo_authed {
                    self.solo_authed = true;
                    SOLO_AUTHED.store(true, std::sync::atomic::Ordering::SeqCst);
                    let v = self.ui.vol.pos().min(100) as u32;
                    if let Some(tx) = &self.solo {
                        let _ = tx.send(serde_json::json!({"type": "command", "command": "set_volume", "volume": v}));
                    }
                    self.vol_sent = v;
                    if !self.queue.is_empty() && !self.solo_expected.is_empty() {
                        let i = self.qidx;
                        self.play_index(i);
                    }
                }
                if ok == Some(true) {
                    self.paired = true;
                    if self.wiz == 3 {
                        self.wizard(4);
                    }
                }
                if ok == Some(false) && self.wiz != 0 {
                    self.paired = false;
                    if self.wiz != 3 {
                        self.wizard(3);
                    }
                } else if ok == Some(false) {
                    self.status("Empareja Soloist: abre la app de Spotify (celular en el mismo wifi o PC) y elige el dispositivo \"Ripfy\". Solo se hace una vez.");
                    if !self.pair_hint_shown {
                        self.pair_hint_shown = true;
                        log::info!("soloist: esperando emparejamiento o restauración de sesión");
                    }
                } else if ok == Some(true) {
                    self.status("Motor oficial listo.");
                }
            }
            "volume_changed" => {
                if let Some(vol) = find(&v, "volume").and_then(Value::as_f64) {
                    let pct = if vol > 100.0 { vol / 655.35 } else if vol <= 1.0 && vol > 0.0 { vol * 100.0 } else { vol };
                    let pct = pct.round().clamp(0.0, 100.0) as u32;
                    let bar = self.ui.vol.pos() as u32;
                    if self.vol_user_at.elapsed() > Duration::from_millis(1500) && pct.abs_diff(bar) >= 2 {
                        self.ui.vol.set_pos(pct as usize);
                        self.ui.lbl_vol.set_text(&format!("Vol {pct}%"));
                        self.vol_sent = pct;
                    }
                }
            }
            "position_sync" => {
                if let Some(p) = find(&v, "position_ms").and_then(Value::as_u64) {
                    self.pos_ms = p as u32;
                    self.pos_at = Instant::now();
                }
            }
            "playback_state" | "playback_changed" | "state" => {
                let playing = bool_of(&["is_playing", "playing"])
                    .or_else(|| bool_of(&["is_paused", "paused"]).map(|p| !p))
                    .or_else(|| {
                        find(&v, "status").or_else(|| find(&v, "playback")).and_then(Value::as_str).map(|s| s.eq_ignore_ascii_case("playing"))
                    });
                if let Some(p) = find(&v, "position_ms").and_then(Value::as_u64) {
                    self.pos_ms = p as u32;
                    self.pos_at = Instant::now();
                }
                if let Some(pl) = playing {
                    let was = self.playing;
                    if pl {
                        self.pos_at = Instant::now();
                        self.loaded = true;
                        self.ui.timer.start();
                        self.status("");
                    } else {
                        if was {
                            self.pos_ms = self.position();
                        }
                        self.ui.timer.stop();
                    }
                    self.playing = pl;
                    // ¿Terminó la canción? (se detuvo cerca del final)
                    if !pl && self.loaded {
                        if let Some(t) = self.queue.get(self.qidx) {
                            if t.duration_ms > 0 && self.pos_ms + 2500 >= t.duration_ms {
                                self.loaded = false;
                                if let Some(j) = self.next_index(false) {
                                    self.play_index(j);
                                }
                            }
                        }
                    }
                }
            }
            "track_changed" => {
                let uri = find(&v, "uri").and_then(Value::as_str).unwrap_or("").to_string();
                if !uri.is_empty() && uri != self.solo_expected {
                    if let Some(j) = self.queue.iter().position(|t| t.uri == uri) {
                        self.qidx = j;
                        self.solo_expected = uri;
                    } else if !self.solo_expected.is_empty() {
                        // Spotify siguió con otra cosa (autoplay): seguimos nuestra cola.
                        if let Some(j) = self.next_index(false) {
                            self.play_index(j);
                        }
                    }
                }
            }
            "error" => {
                let m = find(&v, "message").and_then(Value::as_str).unwrap_or("error");
                if !m.contains("requires authentication") {
                    self.status(&format!("Soloist: {m}"));
                }
            }
            "command_result" => {
                if let Some(e) = find(&v, "error").and_then(Value::as_str) {
                    if !e.contains("requires authentication") {
                        self.status(&format!("Soloist: {e}"));
                    }
                }
            }
            "ripfy_disconnected" => {
                self.solo = None;
                self.solo_authed = false;
                SOLO_AUTHED.store(false, std::sync::atomic::Ordering::SeqCst);
                self.playing = false;
                self.ui.timer.stop();
                self.status("Soloist se cerró. Pulsa Play para volver a arrancarlo.");
            }
            _ => {}
        }
        self.update_now();
    }

    fn toggle_discord(&mut self) {
        let on = !settings::discord();
        if on && discord_app_id().is_empty() {
            self.alert = Some(("Falta el Application ID de Discord.\nAñade una línea discord_app_id=TU_ID en %APPDATA%\\ripfy\\ajustes.txt.".into(), false));
            return;
        }
        settings::save_discord(on);
        if on {
            discord::start(discord_app_id());
            self.discord_last = (String::new(), false);
            self.discord_update();
            self.status("Discord: mostrando lo que escuchas.");
        } else {
            discord::stop();
            self.status("Discord: desactivado.");
        }
    }

    /// Envía a Discord solo cuando cambia la canción o play/pausa.
    fn discord_update(&mut self) {
        if !settings::discord_cached() {
            return;
        }
        let Some(t) = self.queue.get(self.qidx) else { return };
        let key = (t.uri.clone(), self.playing);
        if key == self.discord_last || (!self.loaded && !self.playing) {
            return;
        }
        self.discord_last = key;
        if self.playing {
            discord::send(discord::Update::Playing {
                title: t.name.clone(),
                artist: t.sub.clone(),
                elapsed_ms: self.position(),
                duration_ms: t.duration_ms,
            });
        } else {
            discord::send(discord::Update::Paused { title: t.name.clone(), artist: t.sub.clone() });
        }
    }

    fn toggle_dark(&mut self) {
        let dark = !theme::DARK.load(std::sync::atomic::Ordering::Relaxed);
        settings::save_dark(dark);
        if let Some(h) = self.ui.window.handle.hwnd() {
            theme::apply(h, dark);
        }
        if let Some(h) = self.ui.sw.handle.hwnd() {
            theme::apply(h, dark);
        }
    }

    fn cycle_repeat(&mut self) {
        self.repeat = match self.repeat {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        };
        self.ui.btn_repeat.set_text(match self.repeat {
            Repeat::Off => "Repetir: no",
            Repeat::All => "Repetir: todo",
            Repeat::One => "Repetir: una",
        });
    }

    fn cover(&self) {
        let Some(s) = self.session() else { return };
        let uri = self
            .queue
            .get(self.qidx)
            .filter(|_| self.playing || self.pos_ms > 0)
            .map(|i| i.uri.clone())
            .or_else(|| {
                let v = self.views.last()?;
                let sel = self.ui.list.selected_item()?;
                v.items.get(sel).filter(|i| i.kind == Kind::Track).map(|i| i.uri.clone())
            });
        let Some(uri) = uri else {
            self.status("Selecciona una canción para ver su portada");
            return;
        };
        self.status("Descargando portada...");
        let bus = self.bus.clone();
        self.rt.spawn(async move {
            let m = match api::cover(&s, &uri).await {
                Ok(()) => String::new(),
                Err(e) => format!("Portada: {e}"),
            };
            bus.send(Msg::Status(m));
        });
    }

    fn update_now(&mut self) {
        let txt = match self.queue.get(self.qidx) {
            Some(t) if self.playing || self.pos_ms > 0 || !self.queue.is_empty() => {
                let pos = self.position().min(t.duration_ms.max(1));
                format!(
                    "{}  {} - {}   {} / {}",
                    if self.playing { "Sonando:" } else { "En pausa:" },
                    t.name,
                    t.sub,
                    api::fmt_ms(pos),
                    api::fmt_ms(t.duration_ms)
                )
            }
            _ => "Nada sonando".into(),
        };
        self.ui.lbl_now.set_text(&txt);
        self.discord_update();
        let tip: String = txt.chars().take(120).collect();
        self.ui.tray.set_tip(&tip);
        self.ui.btn_play.set_text(if self.playing { "Pausa" } else { "Play" });
    }

    fn on_messages(&mut self) {
        for m in self.bus.drain() {
            match m {
                Msg::Ready(e) => {
                    let v = e.mixer.volume() as u32 * 100 / u16::MAX as u32;
                    self.ui.vol.set_pos(v as usize);
                    self.ui.lbl_vol.set_text(&format!("Vol {v}%"));
                    RECONNECTING.store(false, std::sync::atomic::Ordering::SeqCst);
                    let had = self.engine.take();
                    if let Some(old) = &had {
                        old.player.stop();
                    }
                    self.engine = Some(e);
                    self.loaded = false;
                    self.playing = false;
                    self.ui.timer.stop();
                    self.ui.btn_login.set_visible(false);
                    self.logged_in = true;
                    if self.wiz == 1 {
                        self.wizard(1);
                    }
                    if settings::soloist_key().is_some() && self.solo.is_none() {
                        self.start_soloist();
                    }
                    if had.is_none() || self.views.is_empty() {
                        self.load_library();
                    } else {
                        self.status("Reconectado");
                        self.update_now();
                    }
                }
                Msg::LoginFailed(e) => {
                    RECONNECTING.store(false, std::sync::atomic::Ordering::SeqCst);
                    self.status(&e);
                    self.ui.btn_login.set_visible(true);
                    self.layout();
                    self.alert = Some((format!("No se pudo iniciar sesión.\n\n{e}\n\nPulsa \"Iniciar sesión\" para intentarlo otra vez."), self.wiz != 0));
                }
                Msg::Status(s) => self.status(&s),
                Msg::Loaded { title, items, root } => {
                    self.status(&format!("{} elementos", items.len()));
                    self.save_sel();
                    let v = View { title, items, sel: Some(0) };
                    if root {
                        self.views.truncate(0);
                    }
                    self.views.push(v);
                    self.show_view();
                }
                Msg::Player(ev) => {
                    if self.solo.is_none() {
                        self.player_event(ev)
                    }
                }
                Msg::SoloistReady(tx) => {
                    self.solo_starting = false;
                    self.solo_authed = false;
                    SOLO_AUTHED.store(false, std::sync::atomic::Ordering::SeqCst);
                    // Igual que la 0.4.0 (que restauraba la sesión en ~1 s): mandar el volumen ya.
                    let v = self.ui.vol.pos().min(100) as u32;
                    let _ = tx.send(serde_json::json!({"type": "command", "command": "set_volume", "volume": v}));
                    self.vol_sent = v;
                    // Pedir el estado de sesión cada 2 s hasta que esté lista (máx. ~1 min).
                    let t2 = tx.clone();
                    self.rt.spawn(async move {
                        for _ in 0..30 {
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            if SOLO_AUTHED.load(std::sync::atomic::Ordering::SeqCst) {
                                break;
                            }
                            if t2.send(soloist::cmd("get_auth_state")).is_err() {
                                break;
                            }
                        }
                    });
                    self.solo = Some(tx);
                    self.status("Reproductor oficial arrancado. Comprobando emparejamiento...");
                }
                Msg::SoloistFailed(e) => {
                    self.solo_starting = false;
                    self.solo = None;
                    if self.wiz == 3 {
                        self.wizard(2);
                    }
                    self.status(&format!("Soloist: {e}"));
                    self.alert = Some((format!("No se pudo usar el motor oficial de Spotify (Soloist).\n\n{e}"), self.wiz != 0));
                }
                Msg::SoloistEvent(v) => self.soloist_event(v),
            }
        }
    }

    fn player_event(&mut self, ev: PlayerEvent) {
        match ev {
            PlayerEvent::Playing { position_ms, .. } => {
                self.playing = true;
                self.loaded = true;
                self.pos_ms = position_ms;
                self.pos_at = Instant::now();
                self.ui.timer.start();
                self.status("");
            }
            PlayerEvent::Paused { position_ms, .. } => {
                self.playing = false;
                self.loaded = true;
                self.pos_ms = position_ms;
                self.ui.timer.stop();
            }
            PlayerEvent::Seeked { position_ms, .. }
            | PlayerEvent::PositionCorrection { position_ms, .. } => {
                self.pos_ms = position_ms;
                self.pos_at = Instant::now();
            }
            PlayerEvent::Stopped { .. } => {
                self.playing = false;
                self.loaded = false;
                self.ui.timer.stop();
            }
            PlayerEvent::TimeToPreloadNextTrack { .. } => {
                if !self.shuffle() {
                    if let Some(j) = self.next_index(false) {
                        if let (Some(e), Ok(u)) =
                            (&self.engine, SpotifyUri::from_uri(&self.queue[j].uri))
                        {
                            e.player.preload(u);
                        }
                    }
                }
            }
            PlayerEvent::SessionDisconnected { .. } => self.reconnect(),
            PlayerEvent::EndOfTrack { .. } if self.audio_refused() => {}
            PlayerEvent::EndOfTrack { .. } => match self.next_index(false) {
                Some(j) => self.play_index(j),
                None => {
                    self.playing = false;
                    self.ui.timer.stop();
                    self.status("Fin de la cola");
                }
            },
            PlayerEvent::Unavailable { .. } if self.audio_refused() => {}
            PlayerEvent::Unavailable { .. } => {
                self.status("Canción no disponible, saltando");
                if let Some(j) = self.next_index(true) {
                    if j != self.qidx {
                        self.play_index(j);
                    }
                }
            }
            _ => {}
        }
        self.update_now();
    }

    fn layout(&self) {
        let ui = &self.ui;
        let (w, h) = client_size(&ui.window);
        let (w, h) = (w as i32, h as i32);
        let m = 6;
        let bh = 26;
        let sb = 24; // barra de estado
        // Fila superior
        ui.btn_lib.set_position(m, m);
        ui.btn_lib.set_size(90, bh as u32);
        ui.btn_back.set_position(m + 94, m);
        ui.btn_back.set_size(70, bh as u32);
        ui.btn_theme.set_position(m + 168, m);
        ui.btn_theme.set_size(60, bh as u32);
        ui.btn_login.set_position(m + 232, m);
        ui.btn_login.set_size(100, bh as u32);
        let sx = if ui.btn_login.visible() { m + 336 } else { m + 232 };
        ui.search.set_position(sx, m + 1);
        ui.search.set_size((w - sx - 96).max(50) as u32, (bh - 2) as u32);
        ui.btn_search.set_position(w - 90, m);
        ui.btn_search.set_size(84, bh as u32);
        // Lista
        let ly = m + bh + m;
        let bottom = 2 * bh + 3 * m + sb;
        let lh = (h - ly - bottom).max(40);
        ui.list.set_position(m, ly);
        ui.list.set_size((w - 2 * m).max(50) as u32, lh as u32);
        let cw = (w - 2 * m - 90).max(200);
        ui.list.set_column_width(0, (cw * 6 / 10) as isize);
        ui.list.set_column_width(1, (cw * 4 / 10 - 4) as isize);
        ui.list.set_column_width(2, 70);
        // Sonando
        let ny = ly + lh + m;
        ui.lbl_now.set_position(m, ny + 4);
        ui.lbl_now.set_size((w - 2 * m).max(50) as u32, (bh - 4) as u32);
        // Controles
        let cy = ny + bh + m / 2;
        let mut x = m;
        for (b, bw) in [
            (&ui.btn_prev, 40),
            (&ui.btn_play, 70),
            (&ui.btn_next, 40),
            (&ui.btn_rew, 50),
            (&ui.btn_fwd, 50),
        ] {
            b.set_position(x, cy);
            b.set_size(bw, bh as u32);
            x += bw as i32 + 4;
        }
        ui.chk_shuffle.set_position(x + 6, cy);
        ui.chk_shuffle.set_size(90, bh as u32);
        x += 100;
        ui.btn_repeat.set_position(x, cy);
        ui.btn_repeat.set_size(110, bh as u32);
        x += 114;
        ui.btn_cover.set_position(x, cy);
        ui.btn_cover.set_size(80, bh as u32);
        let vx = (w - m - 160).max(x + 90);
        ui.lbl_vol.set_position(vx - 70, cy + 5);
        ui.lbl_vol.set_size(66, (bh - 6) as u32);
        ui.vol.set_position(vx, cy);
        ui.vol.set_size(160, bh as u32);
        ui.status.set_position(m, h - sb + 2);
        ui.status.set_size((w - 2 * m).max(50) as u32, (sb - 4) as u32);
    }
}

fn client_size(w: &nwg::Window) -> (u32, u32) {
    use winapi::{shared::windef::RECT, um::winuser::GetClientRect};
    let Some(hwnd) = w.handle.hwnd() else { return (800, 500) };
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetClientRect(hwnd, &mut r) };
    ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32)
}

fn build_ui(ui: &mut Ui) -> Result<(), nwg::NwgError> {
    use nwg::{
        Button, CheckBox, Label, ListView, ListViewExFlags, ListViewFlags, ListViewStyle,
        TextInput, TrackBar, Window, WindowFlags,
    };
    Window::builder()
        .title("Ripfy")
        .size((860, 540))
        .position((60, 40))
        .flags(WindowFlags::MAIN_WINDOW | WindowFlags::VISIBLE)
        .build(&mut ui.window)?;
    let p = &ui.window;
    Button::builder().text("Biblioteca").parent(p).build(&mut ui.btn_lib)?;
    Button::builder().text("< Atrás").parent(p).build(&mut ui.btn_back)?;
    Button::builder().text("Iniciar sesión").parent(p).build(&mut ui.btn_login)?;
    TextInput::builder()
        .placeholder_text(Some("Buscar canciones, álbumes o playlists (Enter)"))
        .parent(p)
        .build(&mut ui.search)?;
    Button::builder().text("Buscar").parent(p).build(&mut ui.btn_search)?;
    ListView::builder()
        .list_style(ListViewStyle::Detailed)
        .flags(
            ListViewFlags::VISIBLE
                | ListViewFlags::TAB_STOP
                | ListViewFlags::SINGLE_SELECTION
                | ListViewFlags::ALWAYS_SHOW_SELECTION,
        )
        .ex_flags(ListViewExFlags::FULL_ROW_SELECT)
        // El doble búfer de nwg pinta el fondo de blanco fijo: se usa el nativo de Windows.
        .double_buffer(false)
        .parent(p)
        .build(&mut ui.list)?;
    ui.list.insert_column("Título");
    ui.list.insert_column("Artista / autor");
    ui.list.insert_column("Duración");
    ui.list.set_headers_enabled(true);
    Label::builder().text("Nada sonando").parent(p).build(&mut ui.lbl_now)?;
    Button::builder().text("|<").parent(p).build(&mut ui.btn_prev)?;
    Button::builder().text("Play").parent(p).build(&mut ui.btn_play)?;
    Button::builder().text(">|").parent(p).build(&mut ui.btn_next)?;
    Button::builder().text("-10s").parent(p).build(&mut ui.btn_rew)?;
    Button::builder().text("+10s").parent(p).build(&mut ui.btn_fwd)?;
    CheckBox::builder().text("Aleatorio").parent(p).build(&mut ui.chk_shuffle)?;
    Button::builder().text("Repetir: no").parent(p).build(&mut ui.btn_repeat)?;
    Button::builder().text("Portada").parent(p).build(&mut ui.btn_cover)?;
    Label::builder().text("Vol").parent(p).build(&mut ui.lbl_vol)?;
    TrackBar::builder()
        .range(Some(0..100))
        .pos(Some(70))
        .parent(p)
        .build(&mut ui.vol)?;
    nwg::Label::builder().text("Iniciando...").parent(p).build(&mut ui.status)?;
    Button::builder().text("Tema").parent(p).build(&mut ui.btn_theme)?;
    nwg::Notice::builder().parent(p).build(&mut ui.notice)?;
    ui.embed = nwg::EmbedResource::load(None)?;
    if let Some(i) = ui.embed.icon(1, Some((32, 32))) {
        ui.icon = i;
        ui.window.set_icon(Some(&ui.icon));
    }
    nwg::TrayNotification::builder()
        .parent(p)
        .icon(Some(&ui.icon))
        .tip(Some("Ripfy"))
        .visible(true)
        .build(&mut ui.tray)?;
    nwg::Menu::builder().popup(true).parent(p).build(&mut ui.tray_menu)?;
    let m = &ui.tray_menu;
    nwg::MenuItem::builder().text("Mostrar Ripfy").parent(m).build(&mut ui.tm_show)?;
    nwg::MenuItem::builder().text("Play / Pausa").parent(m).build(&mut ui.tm_play)?;
    nwg::MenuItem::builder().text("Siguiente").parent(m).build(&mut ui.tm_next)?;
    nwg::MenuItem::builder().text("Cerrar con X = minimizar a la bandeja").parent(m).build(&mut ui.tm_to_tray)?;
    nwg::MenuItem::builder().text("Modo oscuro").parent(m).build(&mut ui.tm_dark)?;
    nwg::MenuItem::builder().text("Tutorial / motor oficial de Spotify...").parent(m).build(&mut ui.tm_soloist)?;
    nwg::MenuItem::builder().text("Mostrar en Discord lo que escucho").parent(m).build(&mut ui.tm_discord)?;
    nwg::MenuSeparator::builder().parent(m).build(&mut ui.tm_sep)?;
    nwg::MenuItem::builder().text("Salir").parent(m).build(&mut ui.tm_quit)?;
    nwg::AnimationTimer::builder()
        .parent(p)
        .interval(Duration::from_secs(1))
        .active(false)
        .build(&mut ui.timer)?;
    ui.btn_back.set_enabled(false);
    ui.btn_login.set_visible(false);

    // Ventana para configurar el motor oficial (Soloist).
    nwg::Window::builder()
        .title("Ripfy - Motor oficial de Spotify")
        .size((540, 300))
        .position((160, 120))
        .flags(nwg::WindowFlags::WINDOW)
        .build(&mut ui.sw)?;
    ui.sw.set_icon(Some(&ui.icon));
    nwg::Label::builder()
        .text("Spotify no deja que librespot reproduzca con tu cuenta, así que Ripfy usa el reproductor oficial de Spotify (Soloist).\r\n\r\n1. Pulsa \"Abrir página\", entra con tu cuenta Premium, acepta y crea una clave.\r\n2. Pégala abajo y pulsa Guardar. Ripfy descarga Soloist de Spotify y lo arranca.\r\n3. Solo la primera vez: en la app de Spotify elige el dispositivo \"Ripfy\".")
        .size((516, 170))
        .position((12, 12))
        .parent(&ui.sw)
        .build(&mut ui.sw_text)?;
    nwg::Button::builder().text("Abrir página").size((140, 30)).position((12, 190)).parent(&ui.sw).build(&mut ui.sw_open)?;
    nwg::TextInput::builder()
        .placeholder_text(Some("Clave de Soloist"))
        .password(Some('*'))
        .size((516, 26))
        .position((12, 226))
        .parent(&ui.sw)
        .build(&mut ui.sw_key)?;
    nwg::Button::builder().text("Siguiente").size((140, 30)).position((388, 262)).parent(&ui.sw).build(&mut ui.sw_save)?;
    Ok(())
}

// Teclas multimedia globales (funcionan aunque estés dentro de un juego).
const HK_PLAY: i32 = 1;
const HK_NEXT: i32 = 2;
const HK_PREV: i32 = 3;

fn register_media_keys(w: &nwg::Window) {
    use winapi::um::winuser::{
        RegisterHotKey, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK,
    };
    let Some(hwnd) = w.handle.hwnd() else { return };
    unsafe {
        RegisterHotKey(hwnd, HK_PLAY, 0, VK_MEDIA_PLAY_PAUSE as u32);
        RegisterHotKey(hwnd, HK_NEXT, 0, VK_MEDIA_NEXT_TRACK as u32);
        RegisterHotKey(hwnd, HK_PREV, 0, VK_MEDIA_PREV_TRACK as u32);
    }
}

fn discord_app_id() -> String {
    settings::get("discord_app_id").unwrap_or_else(|| discord::DEFAULT_APP_ID.to_string())
}

fn seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15)
        | 1
}

fn main() {
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    log_file::init(&dir.join("ripfy.log"));
    std::panic::set_hook(Box::new(|p| {
        let msg = format!("Error interno: {p}");
        error!("{msg}");
        log::logger().flush();
        nwg::error_message("Ripfy", &format!("{msg}\n\nDetalles en %APPDATA%\\ripfy\\ripfy.log"));
    }));
    info!("Ripfy {} iniciando", env!("CARGO_PKG_VERSION"));

    // Red: 2 hilos bastan. El reproductor tiene su propio hilo.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio");

    nwg::init().expect("nwg");
    theme::init(settings::dark());
    let mut font = nwg::Font::default();
    let _ = nwg::Font::builder().family("Segoe UI").size(17).build(&mut font);
    nwg::Font::set_global_default(Some(font));

    let mut ui = Ui::default();
    if let Err(e) = build_ui(&mut ui) {
        nwg::error_message("Ripfy", &format!("No se pudo crear la ventana: {e}"));
        return;
    }
    let ui = Rc::new(ui);
    let bus = Bus { q: Arc::new(Mutex::new(Vec::new())), notice: ui.notice.sender() };

    let app = Rc::new(RefCell::new(App {
        ui: ui.clone(),
        rt: rt.handle().clone(),
        bus: bus.clone(),
        engine: None,
        views: vec![],
        queue: vec![],
        qidx: 0,
        playing: false,
        pos_ms: 0,
        pos_at: Instant::now(),
        repeat: Repeat::Off,
        rng: seed(),
        loaded: false,
        close_to_tray: settings::close_to_tray(),
        load_at: Instant::now(),
        fast_ends: 0,
        solo: None,
        solo_starting: false,
        solo_expected: String::new(),
        wiz: 0,
        logged_in: false,
        paired: false,
        discord_last: (String::new(), false),
        solo_authed: false,
        alert: None,
        pair_hint_shown: false,
        vol_sent: 999,
        vol_user_at: Instant::now(),
    }));
    app.borrow().layout();
    register_media_keys(&ui.window);

    let a = app.clone();
    let on_evt_inner: Rc<dyn Fn(nwg::Event, &nwg::EventData, nwg::ControlHandle)> = Rc::new(move |evt, data, h| {
        use nwg::Event as E;
        // Algunas llamadas de Win32 disparan eventos de forma reentrante: se ignoran.
        let Ok(mut app) = a.try_borrow_mut() else { return };
        let ui = app.ui.clone();
        match evt {
            E::OnWindowClose if h == ui.sw.handle => {
                if let nwg::EventData::OnWindowClose(c) = data {
                    c.close(false);
                }
                app.wizard_close();
            }
            E::OnWindowClose if h == ui.window.handle => {
                if app.close_to_tray {
                    if let nwg::EventData::OnWindowClose(c) = data {
                        c.close(false);
                    }
                    ui.window.set_visible(false);
                } else {
                    nwg::stop_thread_dispatch();
                }
            }
            E::OnContextMenu if h == ui.tray.handle => {
                ui.tm_to_tray.set_checked(app.close_to_tray);
                ui.tm_dark.set_checked(theme::DARK.load(std::sync::atomic::Ordering::Relaxed));
                ui.tm_discord.set_checked(settings::discord());
                let (x, y) = nwg::GlobalCursor::position();
                ui.tray_menu.popup(x, y);
            }
            E::OnMousePress(nwg::MousePressEvent::MousePressLeftUp) if h == ui.tray.handle => {
                show_window(&ui.window)
            }
            E::OnMenuItemSelected => {
                if h == ui.tm_show.handle {
                    show_window(&ui.window);
                } else if h == ui.tm_play.handle {
                    app.toggle();
                } else if h == ui.tm_next.handle {
                    app.next();
                } else if h == ui.tm_to_tray.handle {
                    app.close_to_tray = !app.close_to_tray;
                    settings::save_close_to_tray(app.close_to_tray);
                } else if h == ui.tm_discord.handle {
                    app.toggle_discord();
                } else if h == ui.tm_soloist.handle {
                    app.show_soloist_setup();
                } else if h == ui.tm_dark.handle {
                    app.toggle_dark();
                } else if h == ui.tm_quit.handle {
                    nwg::stop_thread_dispatch();
                }
            }
            E::OnResize | E::OnWindowMaximize if h == ui.window.handle => app.layout(),
            E::OnNotice if h == ui.notice.handle => app.on_messages(),
            E::OnTimerTick if h == ui.timer.handle => app.update_now(),
            E::OnListViewItemActivated if h == ui.list.handle => app.activate(),
            E::OnKeyEnter if h == ui.search.handle => app.search(),
            E::OnKeyEnter if h == ui.sw_key.handle => app.wizard_next(),
            E::OnKeyPress if h == ui.list.handle => {
                if let nwg::EventData::OnKey(k) = data {
                    match k {
                        0x08 => app.back(),         // Retroceso
                        0x20 => app.toggle(),       // Espacio
                        0x0D => app.activate(),     // Enter
                        _ => {}
                    }
                }
            }
            E::OnHorizontalScroll if h == ui.vol.handle => app.set_volume_from_bar(),
            E::OnButtonClick => {
                if h == ui.btn_lib.handle {
                    app.load_library();
                } else if h == ui.btn_back.handle {
                    app.back();
                } else if h == ui.btn_search.handle {
                    app.search();
                } else if h == ui.btn_play.handle {
                    app.toggle();
                } else if h == ui.btn_next.handle {
                    app.next();
                } else if h == ui.btn_prev.handle {
                    app.prev();
                } else if h == ui.btn_rew.handle {
                    app.seek_rel(-10_000);
                } else if h == ui.btn_fwd.handle {
                    app.seek_rel(10_000);
                } else if h == ui.btn_repeat.handle {
                    app.cycle_repeat();
                } else if h == ui.sw_open.handle {
                    app.wizard_open();
                } else if h == ui.sw_save.handle {
                    app.wizard_next();
                } else if h == ui.btn_theme.handle {
                    app.toggle_dark();
                } else if h == ui.btn_cover.handle {
                    app.cover();
                } else if h == ui.btn_login.handle {
                    ui.btn_login.set_visible(false);
                    app.status("Abriendo el navegador para iniciar sesión...");
                    start_engine(app.rt.clone(), app.bus.clone(), true);
                }
            }
            _ => {}
        }
        let alert = app.alert.take();
        drop(app);
        let _ = &data;
        if let Some((msg, in_wizard)) = alert {
            let parent = if in_wizard { &ui.sw } else { &ui.window };
            nwg::modal_info_message(parent, "Ripfy", &msg);
        }
    });
    // Un pánico dentro de un callback de Win32 aborta el proceso: se atrapa y se registra.
    let on_evt: Rc<dyn Fn(nwg::Event, nwg::EventData, nwg::ControlHandle)> = Rc::new(move |e, d, h| {
        let f = on_evt_inner.clone();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(e, &d, h))).is_err() {
            error!("error interno en la interfaz (atrapado)");
        }
    });
    let f1 = on_evt.clone();
    let handler = nwg::full_bind_event_handler(&ui.window.handle, move |e, d, h| f1(e, d, h));
    let f2 = on_evt.clone();
    let handler2 = nwg::full_bind_event_handler(&ui.sw.handle, move |e, d, h| f2(e, d, h));

    let a = app.clone();
    let raw = nwg::bind_raw_event_handler(&ui.window.handle, 0x10001, move |hwnd, msg, w, l| {
        if let Some(r) = std::panic::catch_unwind(|| theme::on_msg(hwnd, msg, w, l)).unwrap_or(None) {
            return Some(r);
        }
        if msg == winapi::um::winuser::WM_HOTKEY {
            if let Ok(mut app) = a.try_borrow_mut() {
                match w as i32 {
                    HK_PLAY => app.toggle(),
                    HK_NEXT => app.next(),
                    HK_PREV => app.prev(),
                    _ => {}
                }
            }
            return Some(0);
        }
        None
    });

    if let Some(h) = ui.window.handle.hwnd() {
        theme::apply(h, settings::dark());
    }
    if let Some(h) = ui.sw.handle.hwnd() {
        theme::apply(h, settings::dark());
    }
    let raw2 = nwg::bind_raw_event_handler(&ui.sw.handle, 0x10002, move |hwnd, msg, w, l| {
        std::panic::catch_unwind(|| theme::on_msg(hwnd, msg, w, l)).unwrap_or(None)
    });
    if settings::discord() {
        discord::start(discord_app_id());
    }
    if !settings::wizard_done() {
        ui.window.set_visible(false);
        app.borrow_mut().wizard(1);
    }
    start_engine(rt.handle().clone(), bus, false);
    nwg::dispatch_thread_events();

    nwg::unbind_event_handler(&handler);
    nwg::unbind_event_handler(&handler2);
    soloist::kill();
    if let Ok(r) = raw2 {
        let _ = nwg::unbind_raw_event_handler(&r);
    }
    if let Ok(r) = raw {
        let _ = nwg::unbind_raw_event_handler(&r);
    }
    if let Some(e) = &app.borrow().engine {
        if let Some(c) = e.session.cache() {
            c.save_volume(e.mixer.volume());
        }
        e.player.stop();
    }
    info!("Ripfy cerrado");
    log::logger().flush();
    std::process::exit(0);
}
