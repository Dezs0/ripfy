//! Acceso a datos.
//!
//! Biblioteca, listas, álbumes, "Me gusta" y búsqueda de canciones van por la API interna
//! de Spotify (la que usa la app oficial, vía librespot): no sufre el límite 429 de la Web API
//! pública. Solo la búsqueda de álbumes/listas usa la Web API, con tiempo límite y sin reintentos.

use std::{collections::HashMap, sync::Mutex, time::Duration};

use bytes::Bytes;
use librespot_core::{session::Session, spotify_id::SpotifyId, spotify_uri::SpotifyUri};
use librespot_metadata::{Album, Metadata, Track};
use librespot_protocol::{
    context_page::ContextPage,
    extended_metadata::{BatchedEntityRequest, EntityRequest, ExtensionQuery},
    extension_kind::ExtensionKind,
    metadata::Track as TrackProto,
    playlist4_external::SelectedListContent as SelectedListContentProto,
};
use log::{info, warn};
use protobuf::{EnumOrUnknown, Message};
use serde_json::Value;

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

pub fn fmt_ms(ms: u32) -> String {
    let s = ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

pub type Res<T> = Result<T, String>;

fn es<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// Token OAuth del último inicio de sesión (sirve para la Web API durante ~1 h).
static OAUTH_TOKEN: Mutex<Option<String>> = Mutex::new(None);

pub fn set_oauth_token(t: String) {
    if let Ok(mut g) = OAUTH_TOKEN.lock() {
        *g = Some(t);
    }
}

// ------------------------------------------------------------------ metadatos de canciones

/// Caché de canciones ya vistas (uri -> item), en memoria y en disco
/// (%LOCALAPPDATA%\\ripfy\\canciones.tsv), para que "Me gusta" y las playlists carguen al instante.
static TRACK_CACHE: Mutex<Option<HashMap<String, Item>>> = Mutex::new(None);

fn cache_file() -> std::path::PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(crate::data_dir)
        .join("ripfy")
        .join("canciones.tsv")
}

fn with_cache<R>(f: impl FnOnce(&mut HashMap<String, Item>) -> R) -> Option<R> {
    let mut g = TRACK_CACHE.lock().ok()?;
    if g.is_none() {
        let mut m = HashMap::new();
        if let Ok(t) = std::fs::read_to_string(cache_file()) {
            for l in t.lines() {
                let mut p = l.split('\t');
                if let (Some(u), Some(n), Some(a), Some(d)) = (p.next(), p.next(), p.next(), p.next()) {
                    m.insert(
                        u.to_string(),
                        Item {
                            kind: Kind::Track,
                            uri: u.to_string(),
                            name: n.to_string(),
                            sub: a.to_string(),
                            duration_ms: d.parse().unwrap_or(0),
                        },
                    );
                }
            }
        }
        *g = Some(m);
    }
    g.as_mut().map(f)
}

fn cache_get(uri: &str) -> Option<Item> {
    with_cache(|m| m.get(uri).cloned()).flatten()
}

fn cache_put(items: &[Item]) {
    if items.is_empty() {
        return;
    }
    with_cache(|m| {
        for i in items {
            m.insert(i.uri.clone(), i.clone());
        }
    });
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    let txt: String = items
        .iter()
        .map(|i| format!("{}\t{}\t{}\t{}\n", i.uri, clean(&i.name), clean(&i.sub), i.duration_ms))
        .collect();
    let path = cache_file();
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(txt.as_bytes());
    }
}

fn proto_item(uri: &str, t: &TrackProto) -> Item {
    Item {
        kind: Kind::Track,
        uri: uri.to_string(),
        name: t.name().to_string(),
        sub: t.artist.iter().map(|a| a.name()).collect::<Vec<_>>().join(", "),
        duration_ms: t.duration().max(0) as u32,
    }
}

async fn batch_one(session: &Session, chunk: &[String]) -> Vec<Item> {
    let req = BatchedEntityRequest {
        entity_request: chunk
            .iter()
            .map(|u| EntityRequest {
                entity_uri: u.clone(),
                query: vec![ExtensionQuery {
                    extension_kind: EnumOrUnknown::new(ExtensionKind::TRACK_V4),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let mut out = Vec::new();
    match session.spclient().get_extended_metadata(req).await {
        Ok(res) => {
            for arr in &res.extended_metadata {
                for d in &arr.extension_data {
                    if let Some(any) = d.extension_data.as_ref() {
                        if let Ok(t) = TrackProto::parse_from_bytes(&any.value) {
                            out.push(proto_item(&d.entity_uri, &t));
                        }
                    }
                }
            }
        }
        Err(e) => warn!("metadatos por lote: {e}"),
    }
    out
}

/// Pide los datos de muchas canciones en lotes de 100, 4 lotes a la vez.
async fn batch_tracks(session: &Session, uris: &[String]) -> HashMap<String, Item> {
    use futures_util::StreamExt;
    let chunks: Vec<Vec<String>> = uris.chunks(100).map(|c| c.to_vec()).collect();
    let results: Vec<Vec<Item>> = futures_util::stream::iter(chunks)
        .map(|c| {
            let s = session.clone();
            async move { batch_one(&s, &c).await }
        })
        .buffer_unordered(4)
        .collect()
        .await;
    results.into_iter().flatten().map(|i| (i.uri.clone(), i)).collect()
}

/// Convierte una lista de URIs de canciones en items, manteniendo el orden.
async fn resolve_tracks(session: &Session, uris: Vec<String>) -> Vec<Item> {
    let uris: Vec<String> = uris.into_iter().filter(|u| u.starts_with("spotify:track:")).collect();
    let missing: Vec<String> = uris.iter().filter(|u| cache_get(u).is_none()).cloned().collect();
    if !missing.is_empty() {
        let mut got = batch_tracks(session, &missing).await;
        // Respaldo: una por una para lo que el lote no devolvió.
        let rest: Vec<String> = missing.iter().filter(|u| !got.contains_key(*u)).cloned().collect();
        for u in rest.iter().take(300) {
            if let Ok(su) = SpotifyUri::from_uri(u) {
                if let Ok(t) = Track::get(session, &su).await {
                    got.insert(
                        u.clone(),
                        Item {
                            kind: Kind::Track,
                            uri: u.clone(),
                            name: t.name.clone(),
                            sub: t.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "),
                            duration_ms: t.duration.max(0) as u32,
                        },
                    );
                }
            }
        }
        let v: Vec<Item> = got.into_values().collect();
        cache_put(&v);
    }
    uris.iter().filter_map(|u| cache_get(u)).collect()
}

// ------------------------------------------------------------------ biblioteca

pub async fn library(session: &Session) -> Res<Vec<Item>> {
    let mut out = vec![Item {
        kind: Kind::Liked,
        uri: String::new(),
        name: "Canciones que te gustan".into(),
        sub: String::new(),
        duration_ms: 0,
    }];
    let me = session.username();
    let mut from = 0;
    let mut skipped = 0;
    loop {
        let bytes = session.spclient().get_rootlist(from, Some(200)).await.map_err(es)?;
        let proto = SelectedListContentProto::parse_from_bytes(&bytes).map_err(es)?;
        let total = proto.length.unwrap_or(0).max(0) as usize;
        let Some(c) = proto.contents.as_ref() else { break };
        let aligned = c.meta_items.len() == c.items.len();
        let mut pl_idx = 0;
        for (i, it) in c.items.iter().enumerate() {
            let uri = it.uri.clone().unwrap_or_default();
            // Solo listas; las carpetas (start-group/end-group) y lo demás se saltan.
            if !uri.starts_with("spotify:playlist:") && !uri.contains(":playlist:") {
                skipped += 1;
                continue;
            }
            let meta = if aligned { c.meta_items.get(i) } else { c.meta_items.get(pl_idx) };
            pl_idx += 1;
            let name = meta
                .and_then(|m| m.attributes.as_ref())
                .and_then(|a| a.name.clone())
                .unwrap_or_default();
            let owner = meta.and_then(|m| m.owner_username.clone()).unwrap_or_default();
            // Normalizar spotify:user:x:playlist:ID -> spotify:playlist:ID
            let id = uri.rsplit(':').next().unwrap_or("").to_string();
            out.push(Item {
                kind: Kind::Playlist,
                uri: format!("spotify:playlist:{id}"),
                name: if name.is_empty() { "(sin nombre)".into() } else { name },
                sub: if owner.is_empty() || owner == me { String::new() } else { owner },
                duration_ms: 0,
            });
        }
        from += c.items.len();
        if c.items.is_empty() || from >= total {
            break;
        }
    }
    // Nombres que no vinieron en el rootlist: se piden a cada playlist.
    for it in out.iter_mut().filter(|i| i.kind == Kind::Playlist && i.name == "(sin nombre)").take(200) {
        if let Some(n) = playlist_name(session, &it.uri).await {
            it.name = n;
        }
    }
    info!("biblioteca: {} playlists ({} entradas saltadas)", out.len() - 1, skipped);
    Ok(out)
}

/// URIs de canciones de un "contexto" (Me gusta, búsqueda...), siguiendo sus páginas.
async fn context_uris(session: &Session, uri: &str, max: usize) -> Res<Vec<String>> {
    let ctx = session.spclient().get_context(uri).await.map_err(es)?;
    let mut uris = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    for p in &ctx.pages {
        if p.tracks.is_empty() {
            if let Some(u) = p.page_url.clone().or(p.next_page_url.clone()) {
                pending.push(u);
            }
        } else {
            uris.extend(p.tracks.iter().filter_map(|t| t.uri.clone()));
            if let Some(u) = p.next_page_url.clone() {
                pending.push(u);
            }
        }
    }
    while let Some(u) = pending.pop() {
        if uris.len() >= max {
            break;
        }
        let bytes = session.spclient().get_next_page(&u).await.map_err(es)?;
        let txt = String::from_utf8_lossy(&bytes);
        let page: ContextPage = protobuf_json_mapping::parse_from_str_with_options(
            &txt,
            &protobuf_json_mapping::ParseOptions { ignore_unknown_fields: true, ..Default::default() },
        )
        .map_err(es)?;
        uris.extend(page.tracks.iter().filter_map(|t| t.uri.clone()));
        if let Some(n) = page.next_page_url.clone() {
            pending.push(n);
        }
    }
    uris.truncate(max);
    Ok(uris)
}

pub async fn liked(session: &Session) -> Res<Vec<Item>> {
    let user = session.username();
    let mut last = String::new();
    for uri in [
        format!("spotify:user:{user}:collection"),
        "spotify:collection:tracks".to_string(),
        format!("spotify:user:{user}:collection:tracks"),
    ] {
        match context_uris(session, &uri, 20_000).await {
            Ok(uris) if !uris.is_empty() => {
                info!("me gusta: {} canciones vía {uri}", uris.len());
                return Ok(resolve_tracks(session, uris).await);
            }
            Ok(_) => last = format!("{uri}: vacío"),
            Err(e) => {
                warn!("me gusta vía {uri}: {e}");
                last = e;
            }
        }
    }
    Err(format!("no se pudieron cargar tus Me gusta ({last})"))
}

async fn playlist_name(session: &Session, uri: &str) -> Option<String> {
    let id = SpotifyId::from_base62(uri.rsplit(':').next()?).ok()?;
    let bytes = session.spclient().get_playlist(&id).await.ok()?;
    let proto = SelectedListContentProto::parse_from_bytes(&bytes).ok()?;
    proto.attributes.as_ref()?.name.clone().filter(|n| !n.is_empty())
}

pub async fn playlist(session: &Session, uri: &str) -> Res<Vec<Item>> {
    let b62 = uri.rsplit(':').next().unwrap_or("");
    let id = SpotifyId::from_base62(b62).map_err(|e| format!("lista {uri}: {e}"))?;
    let bytes = session.spclient().get_playlist(&id).await.map_err(es)?;
    let proto = SelectedListContentProto::parse_from_bytes(&bytes).map_err(es)?;
    let uris: Vec<String> = proto
        .contents
        .as_ref()
        .map(|c| c.items.iter().filter_map(|i| i.uri.clone()).collect())
        .unwrap_or_default();
    Ok(resolve_tracks(session, uris).await)
}

pub async fn album(session: &Session, uri: &str) -> Res<Vec<Item>> {
    let auri = SpotifyUri::from_uri(uri).map_err(es)?;
    let al = Album::get(session, &auri).await.map_err(es)?;
    let uris: Vec<String> = al.tracks().filter_map(|u| u.to_uri().ok()).collect();
    Ok(resolve_tracks(session, uris).await)
}

// ------------------------------------------------------------------ búsqueda

fn enc(q: &str, space_plus: bool) -> String {
    let mut o = String::new();
    for b in q.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            b' ' if space_plus => o.push('+'),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

pub async fn search(session: &Session, q: &str) -> Res<Vec<Item>> {
    // Canciones: contexto de búsqueda interno (sin límite 429).
    let ctx_uri = format!("spotify:search:{}", enc(q, true));
    let mut out = match context_uris(session, &ctx_uri, 50).await {
        Ok(uris) => resolve_tracks(session, uris).await,
        Err(e) => {
            warn!("búsqueda interna: {e}");
            Vec::new()
        }
    };
    // Álbumes y listas: Web API, como extra (si Spotify la limita, se omite).
    match tokio::time::timeout(Duration::from_secs(8), web_search(session, q)).await {
        Ok(Ok(mut extra)) => {
            if out.is_empty() {
                // Si la búsqueda interna falló, la Web API también trae canciones.
                out.append(&mut extra);
            } else {
                out.extend(extra.into_iter().filter(|i| i.kind != Kind::Track));
            }
        }
        Ok(Err(e)) => warn!("búsqueda Web API: {e}"),
        Err(_) => warn!("búsqueda Web API: sin respuesta en 8 s (límite de Spotify)"),
    }
    if out.is_empty() {
        return Err("Spotify no devolvió resultados (o está limitando las búsquedas). Prueba en un momento.".into());
    }
    Ok(out)
}

async fn web_token(session: &Session) -> Res<String> {
    if let Some(t) = OAUTH_TOKEN.lock().ok().and_then(|g| g.clone()) {
        return Ok(t);
    }
    session.login5().auth_token().await.map(|t| t.access_token).map_err(es)
}

async fn get_json(session: &Session, url: &str) -> Res<Value> {
    let tok = web_token(session).await?;
    let req = http::Request::builder()
        .method("GET")
        .uri(url)
        .header("Authorization", format!("Bearer {tok}"))
        .header("Accept", "application/json")
        .body(Bytes::new())
        .map_err(es)?;
    let body = session.http_client().request_body(req).await.map_err(es)?;
    serde_json::from_slice(&body).map_err(es)
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn artists(v: &Value) -> String {
    v.get("artists")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.get("name").and_then(Value::as_str)).collect::<Vec<_>>().join(", "))
        .unwrap_or_default()
}

async fn web_search(session: &Session, q: &str) -> Res<Vec<Item>> {
    let url = format!("{API}/search?q={}&type=track,album,playlist&limit=10", enc(q, false));
    let v = get_json(session, &url).await?;
    let arr = |k: &str| {
        v.get(k).and_then(|x| x.get("items")).and_then(Value::as_array).cloned().unwrap_or_default()
    };
    let mut out = Vec::new();
    for t in arr("tracks") {
        let uri = s(&t, "uri");
        if uri.starts_with("spotify:track:") {
            out.push(Item {
                kind: Kind::Track,
                uri,
                name: s(&t, "name"),
                sub: artists(&t),
                duration_ms: t.get("duration_ms").and_then(Value::as_u64).unwrap_or(0) as u32,
            });
        }
    }
    for a in arr("albums").iter().filter(|a| !a.is_null()) {
        out.push(Item { kind: Kind::Album, uri: s(a, "uri"), name: s(a, "name"), sub: artists(a), duration_ms: 0 });
    }
    for p in arr("playlists").iter().filter(|p| !p.is_null()) {
        out.push(Item {
            kind: Kind::Playlist,
            uri: s(p, "uri"),
            name: s(p, "name"),
            sub: p.get("owner").map(|o| s(o, "display_name")).unwrap_or_default(),
            duration_ms: 0,
        });
    }
    Ok(out)
}

// ------------------------------------------------------------------ portada

/// Descarga la portada (solo cuando el usuario la pide) y la abre con el visor del sistema.
pub async fn cover(session: &Session, track_uri: &str) -> Res<()> {
    let uri = SpotifyUri::from_uri(track_uri).map_err(es)?;
    let t = Track::get(session, &uri).await.map_err(es)?;
    let img = t.album.covers.iter().max_by_key(|i| i.width).ok_or("sin portada")?.clone();
    let data = session.spclient().get_image(&img.id).await.map_err(es)?;
    let path = std::env::temp_dir().join("ripfy_portada.jpg");
    std::fs::write(&path, &data).map_err(es)?;
    open::that_detached(&path).map_err(es)?;
    Ok(())
}
