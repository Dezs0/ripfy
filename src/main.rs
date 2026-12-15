//! Ripfy: cliente de Spotify mínimo. Sin colores, sin animaciones, sin letras.
//! Redibuja solo cuando pasa algo (tecla, evento del reproductor o 1 vez/seg mientras suena).

mod api;

use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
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
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    crossterm::{
        event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
        execute,
        terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
    },
    layout::{Constraint, Layout},
    style::{Modifier, Style},
    text::Line,
    widgets::{List, ListItem, ListState, Paragraph},
};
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

enum Msg {
    Key(KeyEvent),
    Redraw,
    Player(PlayerEvent),
    Loaded { title: String, items: Vec<Item>, root: bool },
    Status(String),
}

struct View {
    title: String,
    items: Vec<Item>,
    state: ListState,
}

impl View {
    fn new(title: String, items: Vec<Item>) -> Self {
        let mut state = ListState::default();
        if !items.is_empty() {
            state.select(Some(0));
        }
        View { title, items, state }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Repeat {
    Off,
    All,
    One,
}

struct App {
    session: Session,
    player: Arc<Player>,
    mixer: Arc<dyn Mixer>,
    rt: Handle,
    tx: mpsc::Sender<Msg>,
    views: Vec<View>,
    queue: Vec<Item>,
    qidx: usize,
    playing: bool,
    pos_ms: u32,
    pos_at: Instant,
    shuffle: bool,
    repeat: Repeat,
    rng: u64,
    status: String,
    input: Option<String>,
    cache_dir: PathBuf,
    quit: bool,
}

fn cache_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("ripfy")
}

fn main() {
    // Pocos hilos: el reproductor tiene el suyo propio; la red necesita poco.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio");

    let dir = cache_dir();
    if std::env::args().any(|a| a == "--logout") {
        let _ = std::fs::remove_file(dir.join("credentials.json"));
        println!("Sesión borrada.");
    }
    // Solo credenciales y volumen en caché; sin caché de audio (sin escrituras a disco).
    let cache = Cache::new(Some(&dir), Some(&dir), None, None).expect("cache");

    let session_config = SessionConfig::default();
    let creds = match cache.credentials() {
        Some(c) => c,
        None => {
            println!("Ripfy: inicia sesión en el navegador que se va a abrir (requiere Spotify Premium).");
            let client = OAuthClientBuilder::new(
                &session_config.client_id,
                "http://127.0.0.1:8898/login",
                OAUTH_SCOPES.to_vec(),
            )
            .open_in_browser()
            .build()
            .unwrap_or_else(|e| fatal(&format!("OAuth: {e}")));
            let tok = client
                .get_access_token()
                .unwrap_or_else(|e| fatal(&format!("OAuth: {e}")));
            Credentials::with_access_token(tok.access_token)
        }
    };

    let session = Session::new(session_config, Some(cache.clone()));
    println!("Conectando...");
    if let Err(e) = rt.block_on(session.connect(creds, true)) {
        let _ = std::fs::remove_file(dir.join("credentials.json"));
        fatal(&format!(
            "No se pudo conectar: {e}\nSe borró la sesión guardada; vuelve a abrir Ripfy para iniciar sesión de nuevo."
        ));
    }

    let mixer_fn = mixer::find(Some("softvol")).expect("softvol");
    let mixer = mixer_fn(MixerConfig::default()).expect("mixer");
    mixer.set_volume(cache.volume().unwrap_or(u16::MAX / 10 * 7));

    let player_config = PlayerConfig {
        bitrate: Bitrate::Bitrate320, // máxima calidad disponible en Spotify (Ogg Vorbis 320)
        gapless: true,
        normalisation: false, // señal tal cual, sin procesar
        ..Default::default()
    };
    let backend = audio_backend::find(None).expect("audio backend");
    let player = {
        let _g = rt.enter();
        Player::new(player_config, session.clone(), mixer.get_soft_volume(), move || {
            backend(None, AudioFormat::default())
        })
    };

    let (tx, rx) = mpsc::channel::<Msg>();

    // Eventos del reproductor -> UI.
    {
        let mut ch = player.get_player_event_channel();
        let tx = tx.clone();
        rt.spawn(async move {
            while let Some(ev) = ch.recv().await {
                if tx.send(Msg::Player(ev)).is_err() {
                    break;
                }
            }
        });
    }
    // Teclado -> UI (hilo bloqueado en read: 0% CPU en reposo).
    {
        let tx = tx.clone();
        std::thread::spawn(move || loop {
            match event::read() {
                Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => {
                    if tx.send(Msg::Key(k)).is_err() {
                        break;
                    }
                }
                Ok(Event::Resize(..)) => {
                    let _ = tx.send(Msg::Redraw);
                }
                Ok(_) => {}
                Err(_) => break,
            }
        });
    }

    let mut app = App {
        session,
        player,
        mixer,
        rt: rt.handle().clone(),
        tx,
        views: vec![View::new("Biblioteca".into(), vec![])],
        queue: vec![],
        qidx: 0,
        playing: false,
        pos_ms: 0,
        pos_at: Instant::now(),
        shuffle: false,
        repeat: Repeat::Off,
        rng: seed(),
        status: "Cargando biblioteca...".into(),
        input: None,
        cache_dir: dir,
        quit: false,
    };
    app.load_library();

    enable_raw_mode().expect("raw mode");
    let mut out = std::io::stdout();
    let _ = execute!(out, EnterAlternateScreen);
    let mut term = Terminal::new(CrosstermBackend::new(out)).expect("terminal");
    let _ = term.clear();

    let mut dirty = true;
    while !app.quit {
        if dirty {
            let _ = term.draw(|f| app.draw(f));
        }
        let wait = if app.playing { Duration::from_secs(1) } else { Duration::from_secs(3600) };
        match rx.recv_timeout(wait) {
            Ok(m) => {
                app.handle(m);
                // Vaciar lo pendiente antes de dibujar una sola vez.
                while let Ok(m) = rx.try_recv() {
                    app.handle(m);
                }
                dirty = true;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => dirty = app.playing,
            Err(_) => break,
        }
    }

    let _ = disable_raw_mode();
    let _ = execute!(term.backend_mut(), LeaveAlternateScreen);
    let _ = term.show_cursor();
    if let Some(c) = app.session.cache() {
        c.save_volume(app.mixer.volume());
    }
    app.player.stop();
    app.session.shutdown();
    let _ = &app.cache_dir;
    // Salida inmediata, sin esperar hilos.
    std::process::exit(0);
}

fn fatal(msg: &str) -> ! {
    eprintln!("{msg}");
    eprintln!("Pulsa Enter para salir.");
    let mut s = String::new();
    let _ = std::io::stdin().read_line(&mut s);
    std::process::exit(1);
}

fn seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E3779B97F4A7C15)
        | 1
}

impl App {
    fn rand(&mut self, n: usize) -> usize {
        // xorshift64: suficiente para mezclar, sin dependencias.
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng % n.max(1) as u64) as usize
    }

    fn spawn_load<F>(&self, title: String, root: bool, fut: F)
    where
        F: std::future::Future<Output = api::Res<Vec<Item>>> + Send + 'static,
    {
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let m = match fut.await {
                Ok(items) => Msg::Loaded { title, items, root },
                Err(e) => Msg::Status(format!("Error: {e}")),
            };
            let _ = tx.send(m);
        });
    }

    fn load_library(&self) {
        let s = self.session.clone();
        self.spawn_load("Biblioteca".into(), true, async move { api::library(&s).await });
    }

    fn open(&mut self, it: Item) {
        let s = self.session.clone();
        self.status = format!("Cargando {}...", it.name);
        let uri = it.uri.clone();
        match it.kind {
            Kind::Liked => self.spawn_load(it.name, false, async move { api::liked(&s).await }),
            Kind::Playlist => {
                self.spawn_load(it.name, false, async move { api::playlist(&s, &uri).await })
            }
            Kind::Album => {
                self.spawn_load(it.name, false, async move { api::album(&s, &uri).await })
            }
            Kind::Track => {}
        }
    }

    fn view(&mut self) -> &mut View {
        self.views.last_mut().unwrap()
    }

    fn play_index(&mut self, i: usize) {
        if i >= self.queue.len() {
            return;
        }
        self.qidx = i;
        match SpotifyUri::from_uri(&self.queue[i].uri) {
            Ok(u) => {
                self.player.load(u, true, 0);
                self.pos_ms = 0;
                self.pos_at = Instant::now();
                self.status.clear();
            }
            Err(e) => self.status = format!("URI inválida: {e}"),
        }
    }

    fn next_index(&mut self, manual: bool) -> Option<usize> {
        let n = self.queue.len();
        if n == 0 {
            return None;
        }
        if self.repeat == Repeat::One && !manual {
            return Some(self.qidx);
        }
        if self.shuffle && n > 1 {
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

    fn position(&self) -> u32 {
        if self.playing {
            self.pos_ms + self.pos_at.elapsed().as_millis() as u32
        } else {
            self.pos_ms
        }
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Redraw => {}
            Msg::Status(s) => self.status = s,
            Msg::Loaded { title, items, root } => {
                self.status = format!("{} elementos", items.len());
                if root {
                    self.views[0] = View::new(title, items);
                } else {
                    self.views.push(View::new(title, items));
                }
            }
            Msg::Player(ev) => self.player_event(ev),
            Msg::Key(k) => self.key(k),
        }
    }

    fn player_event(&mut self, ev: PlayerEvent) {
        match ev {
            PlayerEvent::Playing { position_ms, .. } => {
                self.playing = true;
                self.pos_ms = position_ms;
                self.pos_at = Instant::now();
            }
            PlayerEvent::Paused { position_ms, .. } => {
                self.playing = false;
                self.pos_ms = position_ms;
            }
            PlayerEvent::Seeked { position_ms, .. }
            | PlayerEvent::PositionCorrection { position_ms, .. } => {
                self.pos_ms = position_ms;
                self.pos_at = Instant::now();
            }
            PlayerEvent::Stopped { .. } => self.playing = false,
            PlayerEvent::TimeToPreloadNextTrack { .. } => {
                if let Some(j) = self.next_index(false) {
                    if !self.shuffle {
                        if let Ok(u) = SpotifyUri::from_uri(&self.queue[j].uri) {
                            self.player.preload(u);
                        }
                    }
                }
            }
            PlayerEvent::EndOfTrack { .. } => match self.next_index(false) {
                Some(j) => self.play_index(j),
                None => {
                    self.playing = false;
                    self.status = "Fin de la cola".into();
                }
            },
            PlayerEvent::Unavailable { .. } => {
                self.status = "Canción no disponible, saltando".into();
                if let Some(j) = self.next_index(true) {
                    if j != self.qidx {
                        self.play_index(j);
                    }
                }
            }
            _ => {}
        }
    }

    fn key(&mut self, k: KeyEvent) {
        // Modo búsqueda: escribir texto.
        if let Some(mut q) = self.input.take() {
            match k.code {
                KeyCode::Enter => {
                    let q2 = q.trim().to_string();
                    if !q2.is_empty() {
                        let s = self.session.clone();
                        self.status = "Buscando...".into();
                        let qq = q2.clone();
                        self.spawn_load(format!("Buscar: {q2}"), false, async move {
                            api::search(&s, &qq).await
                        });
                    }
                    return;
                }
                KeyCode::Esc => return,
                KeyCode::Backspace => {
                    q.pop();
                }
                KeyCode::Char(c) => q.push(c),
                _ => {}
            }
            self.input = Some(q);
            return;
        }

        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('c') if ctrl => self.quit = true,
            KeyCode::Char('/') | KeyCode::Char('b') => self.input = Some(String::new()),
            KeyCode::Up | KeyCode::Char('k') => self.move_sel(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_sel(1),
            KeyCode::PageUp => self.move_sel(-20),
            KeyCode::PageDown => self.move_sel(20),
            KeyCode::Home | KeyCode::Char('g') => self.move_sel(i32::MIN / 2),
            KeyCode::End | KeyCode::Char('G') => self.move_sel(i32::MAX / 2),
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left if self.views.len() > 1 => {
                self.views.pop();
            }
            KeyCode::Enter | KeyCode::Right => self.activate(),
            KeyCode::Char(' ') => {
                if self.playing {
                    self.player.pause();
                } else if !self.queue.is_empty() {
                    self.player.play();
                }
            }
            KeyCode::Char('n') => {
                if let Some(j) = self.next_index(true) {
                    self.play_index(j);
                }
            }
            KeyCode::Char('p') => {
                if self.position() > 3000 || self.queue.is_empty() {
                    self.player.seek(0);
                } else {
                    let j = if self.qidx == 0 { self.queue.len() - 1 } else { self.qidx - 1 };
                    self.play_index(j);
                }
            }
            KeyCode::Char(',') => {
                let p = self.position().saturating_sub(10_000);
                self.player.seek(p);
            }
            KeyCode::Char('.') => {
                let p = self.position() + 10_000;
                self.player.seek(p);
            }
            KeyCode::Char('+') | KeyCode::Char('=') => self.vol(5),
            KeyCode::Char('-') => self.vol(-5),
            KeyCode::Char('s') => self.shuffle = !self.shuffle,
            KeyCode::Char('r') => {
                self.repeat = match self.repeat {
                    Repeat::Off => Repeat::All,
                    Repeat::All => Repeat::One,
                    Repeat::One => Repeat::Off,
                }
            }
            KeyCode::Char('c') => self.cover(),
            KeyCode::Char('R') => {
                if self.views.len() == 1 {
                    self.status = "Recargando...".into();
                    self.load_library();
                }
            }
            _ => {}
        }
    }

    fn vol(&mut self, d: i32) {
        let cur = self.mixer.volume() as i32 * 100 / u16::MAX as i32;
        let v = (cur + d).clamp(0, 100);
        self.mixer.set_volume((v * u16::MAX as i32 / 100) as u16);
    }

    fn move_sel(&mut self, d: i32) {
        let v = self.view();
        let n = v.items.len() as i32;
        if n == 0 {
            return;
        }
        let cur = v.state.selected().unwrap_or(0) as i32;
        let nxt = (cur.saturating_add(d)).clamp(0, n - 1);
        v.state.select(Some(nxt as usize));
    }

    fn activate(&mut self) {
        let v = self.views.last().unwrap();
        let Some(sel) = v.state.selected() else { return };
        let Some(it) = v.items.get(sel).cloned() else { return };
        if it.kind == Kind::Track {
            // La cola son las canciones de la vista actual.
            let tracks: Vec<Item> = v.items.iter().filter(|i| i.kind == Kind::Track).cloned().collect();
            let idx = v.items[..sel].iter().filter(|i| i.kind == Kind::Track).count();
            self.queue = tracks;
            self.play_index(idx);
        } else {
            self.open(it);
        }
    }

    fn cover(&mut self) {
        // Portada de lo que suena; si no suena nada, de la canción seleccionada.
        let uri = self
            .queue
            .get(self.qidx)
            .filter(|_| self.playing || self.pos_ms > 0)
            .map(|i| i.uri.clone())
            .or_else(|| {
                let v = self.views.last().unwrap();
                v.state
                    .selected()
                    .and_then(|s| v.items.get(s))
                    .filter(|i| i.kind == Kind::Track)
                    .map(|i| i.uri.clone())
            });
        let Some(uri) = uri else {
            self.status = "Selecciona una canción".into();
            return;
        };
        self.status = "Abriendo portada...".into();
        let s = self.session.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let m = match api::cover(&s, &uri).await {
                Ok(()) => String::new(),
                Err(e) => format!("Portada: {e}"),
            };
            let _ = tx.send(Msg::Status(m));
        });
    }

    fn draw(&mut self, f: &mut ratatui::Frame) {
        let [top, mid, np, bot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(f.area());

        let path: Vec<&str> = self.views.iter().map(|v| v.title.as_str()).collect();
        f.render_widget(Paragraph::new(format!("Ripfy | {}", path.join(" > "))), top);

        let pos = self.position();
        let vol = self.mixer.volume() as u32 * 100 / u16::MAX as u32;
        let now = match self.queue.get(self.qidx) {
            Some(t) if self.playing || pos > 0 => format!(
                "{} {} - {}  {}/{}  vol {}%{}{}",
                if self.playing { ">" } else { "||" },
                t.name,
                t.sub,
                api::fmt_ms(pos.min(t.duration_ms.max(pos))),
                api::fmt_ms(t.duration_ms),
                vol,
                if self.shuffle { "  [aleatorio]" } else { "" },
                match self.repeat {
                    Repeat::Off => "",
                    Repeat::All => "  [repetir]",
                    Repeat::One => "  [repetir 1]",
                }
            ),
            _ => format!("-  vol {vol}%"),
        };

        let bottom = if let Some(q) = &self.input {
            f.set_cursor_position((bot.x + 8 + q.chars().count() as u16, bot.y));
            format!("Buscar: {q}")
        } else if !self.status.is_empty() {
            self.status.clone()
        } else {
            "Enter abrir/tocar  Esc atrás  / buscar  espacio pausa  n/p sig/ant  ,/. -10s/+10s  +/- vol  s aleat  r repetir  c portada  q salir".into()
        };

        let v = self.views.last_mut().unwrap();
        let items: Vec<ListItem> = v.items.iter().map(|i| ListItem::new(Line::raw(i.label()))).collect();
        let list = List::new(items)
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
            .highlight_symbol("> ");
        f.render_stateful_widget(list, mid, &mut v.state);
        f.render_widget(Paragraph::new(now), np);
        f.render_widget(Paragraph::new(bottom), bot);
    }
}
