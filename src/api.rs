//! Acceso a datos: Web API de Spotify con el token de la sesión librespot,
//! y metadatos internos de librespot como respaldo.

use bytes::Bytes;
use librespot_core::{session::Session, spotify_uri::SpotifyUri};
use librespot_metadata::{Metadata, Playlist, Track};
use serde_json::Value;

const SCOPES: &str = "playlist-read-private,playlist-read-collaborative,user-library-read,user-read-private";
const API: &str = "https://api.spotify.com/v1";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Track,
    Album,
    Playlist,
    Liked,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub kind: Kind,
    pub uri: String,
    pub name: String,
    pub sub: String,
    pub duration_ms: u32,
}

impl Item {
    pub fn label(&self) -> String {
        let tag = match self.kind {
            Kind::Track => "",
            Kind::Album => "[album] ",
            Kind::Playlist => "[lista] ",
            Kind::Liked => "",
        };
        let mut s = format!("{tag}{}", self.name);
        if !self.sub.is_empty() {
            s.push_str(" - ");
            s.push_str(&self.sub);
        }
        if self.duration_ms > 0 {
            s.push_str("  ");
            s.push_str(&fmt_ms(self.duration_ms));
        }
        s
    }
}

pub fn fmt_ms(ms: u32) -> String {
    let s = ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

pub type Res<T> = Result<T, String>;

async fn token(session: &Session) -> Res<String> {
    match session.token_provider().get_token(SCOPES).await {
        Ok(t) => Ok(t.access_token),
        Err(e1) => match session.login5().auth_token().await {
            Ok(t) => Ok(t.access_token),
            Err(e2) => Err(format!("token: {e1} / {e2}")),
        },
    }
}

pub async fn get_json(session: &Session, url: &str) -> Res<Value> {
    let tok = token(session).await?;
    let req = http::Request::builder()
        .method("GET")
        .uri(url)
        .header("Authorization", format!("Bearer {tok}"))
        .header("Accept", "application/json")
        .body(Bytes::new())
        .map_err(|e| e.to_string())?;
    let body = session
        .http_client()
        .request_body(req)
        .await
        .map_err(|e| format!("{e}"))?;
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn artists(v: &Value) -> String {
    v.get("artists")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.get("name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn track_item(t: &Value) -> Option<Item> {
    let uri = s(t, "uri");
    if !uri.starts_with("spotify:track:") {
        return None; // locales, episodios, nulos
    }
    Some(Item {
        kind: Kind::Track,
        uri,
        name: s(t, "name"),
        sub: artists(t),
        duration_ms: t.get("duration_ms").and_then(Value::as_u64).unwrap_or(0) as u32,
    })
}

/// Recorre la paginación `next` de la Web API.
async fn paged<F>(session: &Session, first: String, max: usize, mut f: F) -> Res<()>
where
    F: FnMut(&Value),
{
    let mut url = Some(first);
    let mut n = 0;
    while let Some(u) = url.take() {
        let v = get_json(session, &u).await?;
        if let Some(items) = v.get("items").and_then(Value::as_array) {
            for it in items {
                f(it);
            }
            n += items.len();
        }
        if n >= max {
            break;
        }
        url = v.get("next").and_then(Value::as_str).map(str::to_string);
    }
    Ok(())
}

pub async fn library(session: &Session) -> Res<Vec<Item>> {
    let mut out = vec![Item {
        kind: Kind::Liked,
        uri: String::new(),
        name: "Canciones que te gustan".into(),
        sub: String::new(),
        duration_ms: 0,
    }];
    paged(session, format!("{API}/me/playlists?limit=50"), 2000, |p| {
        out.push(Item {
            kind: Kind::Playlist,
            uri: s(p, "uri"),
            name: s(p, "name"),
            sub: String::new(),
            duration_ms: 0,
        });
    })
    .await?;
    Ok(out)
}

pub async fn liked(session: &Session) -> Res<Vec<Item>> {
    let mut out = Vec::new();
    paged(session, format!("{API}/me/tracks?limit=50"), 10000, |it| {
        if let Some(t) = it.get("track").and_then(track_item) {
            out.push(t);
        }
    })
    .await?;
    Ok(out)
}

fn id_of(uri: &str) -> &str {
    uri.rsplit(':').next().unwrap_or(uri)
}

pub async fn playlist(session: &Session, uri: &str) -> Res<Vec<Item>> {
    let id = id_of(uri);
    let mut out = Vec::new();
    let url = format!("{API}/playlists/{id}/items?limit=100&additional_types=track");
    let r = paged(session, url, 10000, |it| {
        // Nuevo formato ("item") y antiguo ("track").
        let t = it.get("item").or_else(|| it.get("track"));
        if let Some(t) = t.and_then(track_item) {
            out.push(t);
        }
    })
    .await;
    if r.is_ok() && !out.is_empty() {
        return Ok(out);
    }
    // Respaldo: metadatos internos (más lento, pero no depende de la Web API).
    playlist_meta(session, uri).await
}

async fn playlist_meta(session: &Session, uri: &str) -> Res<Vec<Item>> {
    let puri = SpotifyUri::from_uri(uri).map_err(|e| e.to_string())?;
    let pl = Playlist::get(session, &puri).await.map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for tid in pl.tracks() {
        if !matches!(tid, SpotifyUri::Track { .. }) {
            continue;
        }
        if let Ok(t) = Track::get(session, tid).await {
            out.push(Item {
                kind: Kind::Track,
                uri: tid.to_uri().unwrap_or_default(),
                name: t.name.clone(),
                sub: t.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "),
                duration_ms: t.duration.max(0) as u32,
            });
        }
    }
    Ok(out)
}

pub async fn album(session: &Session, uri: &str) -> Res<Vec<Item>> {
    let id = id_of(uri);
    let mut out = Vec::new();
    paged(session, format!("{API}/albums/{id}/tracks?limit=50"), 1000, |t| {
        if let Some(t) = track_item(t) {
            out.push(t);
        }
    })
    .await?;
    Ok(out)
}

fn enc(q: &str) -> String {
    let mut o = String::new();
    for b in q.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

pub async fn search(session: &Session, q: &str) -> Res<Vec<Item>> {
    let url = format!(
        "{API}/search?q={}&type=track,album,playlist&limit=10",
        enc(q)
    );
    let v = get_json(session, &url).await?;
    let mut out = Vec::new();
    let arr = |k: &str| {
        v.get(k)
            .and_then(|x| x.get("items"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    for t in arr("tracks") {
        if let Some(t) = track_item(&t) {
            out.push(t);
        }
    }
    for a in arr("albums") {
        if a.is_null() {
            continue;
        }
        out.push(Item {
            kind: Kind::Album,
            uri: s(&a, "uri"),
            name: s(&a, "name"),
            sub: artists(&a),
            duration_ms: 0,
        });
    }
    for p in arr("playlists") {
        if p.is_null() {
            continue;
        }
        out.push(Item {
            kind: Kind::Playlist,
            uri: s(&p, "uri"),
            name: s(&p, "name"),
            sub: p
                .get("owner")
                .map(|o| s(o, "display_name"))
                .unwrap_or_default(),
            duration_ms: 0,
        });
    }
    Ok(out)
}

/// Descarga la portada (solo cuando el usuario la pide) y la abre con el visor del sistema.
pub async fn cover(session: &Session, track_uri: &str) -> Res<()> {
    let uri = SpotifyUri::from_uri(track_uri).map_err(|e| e.to_string())?;
    let t = Track::get(session, &uri).await.map_err(|e| e.to_string())?;
    let img = t
        .album
        .covers
        .iter()
        .max_by_key(|i| i.width)
        .ok_or("sin portada")?
        .clone();
    let data = session
        .spclient()
        .get_image(&img.id)
        .await
        .map_err(|e| e.to_string())?;
    let path = std::env::temp_dir().join("ripfy_portada.jpg");
    std::fs::write(&path, &data).map_err(|e| e.to_string())?;
    open::that_detached(&path).map_err(|e| e.to_string())?;
    Ok(())
}
