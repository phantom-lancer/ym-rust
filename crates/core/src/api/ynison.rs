//! Ynison: сервис Яндекса, в котором официальные клиенты держат, что сейчас играет: очередь,
//! трек и позицию. По нему приложение продолжает с того места, где остановились здесь или в
//! другом клиенте.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::{json, Value};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::player::Repeat;

use super::Res;

mod session;
pub(crate) use session::{Change, Event, Session, Update};

const APP: &str = "yamusic-rs";
const DEVICE: (&str, u8) = if cfg!(target_os = "android") { ("ANDROID", 2) } else { ("WEB_DESKTOP", 9) };

const REDIRECT: &str = "wss://ynison.music.yandex.ru/redirector.YnisonRedirectService/GetRedirectToYnison";

/// Предел на подключение и на чтение и запись при установке соединения.
const TIMEOUT: Duration = Duration::from_secs(10);

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

/// Что последним играло в любом клиенте.
#[derive(Clone, Debug, Default)]
pub struct Playing {
    /// `RADIO`, `PLAYLIST`, `ALBUM`, `ARTIST` или `VARIOUS`.
    pub entity_type: String,
    /// Станция (`user:onyourwave`, `artist:123`) или id списка.
    pub entity_id: String,
    pub track_ids: Vec<String>,
    pub index: usize,
    pub progress_ms: u64,
    pub paused: bool,
    pub repeat: Repeat,
    pub shuffle_indices: Option<Vec<usize>>,
}

impl Playing {
    pub fn track_id(&self) -> Option<&str> {
        self.track_ids.get(self.index).map(String::as_str)
    }
}

/// Постоянный id этого устройства для Ynison.
pub fn device_id() -> String {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(load_device_id).clone()
}

fn load_device_id() -> String {
    let path = crate::config::dir().join("ynison-device");
    if let Ok(id) = std::fs::read_to_string(&path) {
        if !id.trim().is_empty() {
            return id.trim().to_string();
        }
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let id = format!("{:032x}", nanos ^ ((std::process::id() as u128) << 64));
    let _ = std::fs::write(&path, &id);
    id
}

/// Устройство из Ynison, на которое можно перевести воспроизведение.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub active: bool,
}

/// Список других доступных устройств воспроизведения в аккаунте.
pub fn devices(token: &str, my_id: &str) -> Res<Vec<Device>> {
    let ctl = format!("{my_id}-ctl");
    let (mut ws, state) = connect_with(token, &ctl, None, true)?;
    let _ = ws.close(None);
    Ok(parse_devices(&state, my_id))
}

/// Перевести активное воспроизведение на устройство `target_id`.
pub fn transfer(token: &str, my_id: &str, target_id: &str, now: Option<Now>) -> Res<()> {
    let ctl = format!("{my_id}-ctl");
    let (mut ws, state) = connect_with(token, &ctl, None, true)?;
    let mut ts = session::now_ms();
    let active = state["active_device_id_optional"].as_str().unwrap_or_default();
    if let Some(now) = now.filter(|_| active.is_empty() || active == my_id) {
        send_json(&mut ws, player_request(&ctl, ts, Some(&now), now.playback))?;
        check_error(&read_json(&mut ws)?)?;
        ts += 1;
    }
    send_json(&mut ws, transfer_request(&ctl, ts, target_id))?;
    check_error(&read_json(&mut ws)?)?;
    let _ = ws.close(None);
    Ok(())
}

/// Состояние плеера с сервера. Подключаемся «тенью»: в списке устройств нас не видно, и чужое
/// состояние мы не перезаписываем.
pub fn playing(token: &str, device_id: &str) -> Res<Playing> {
    let (mut ws, state) = connect(token, device_id, None)?;
    let _ = ws.close(None);
    parse(&state).ok_or_else(|| "ynison: пустое состояние".into())
}

/// Трек в очереди, которую видят другие клиенты.
pub struct Playable {
    pub id: String,
    pub album_id: String,
    pub title: String,
    pub batch_id: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Playback {
    pub progress_ms: u64,
    pub duration_ms: u64,
    pub paused: bool,
}

impl Playback {
    fn json(self, version: &Value) -> Value {
        json!({
            "duration_ms": self.duration_ms,
            "paused": self.paused,
            "playback_speed": 1,
            "progress_ms": self.progress_ms.min(self.duration_ms),
            "version": version,
        })
    }
}

/// Что играет здесь.
pub struct Now {
    /// `RADIO`, `PLAYLIST`, `ALBUM`, `ARTIST` или `VARIOUS`.
    pub entity_type: &'static str,
    pub entity_id: String,
    pub from: String,
    pub tracks: Vec<Playable>,
    pub index: usize,
    pub playback: Playback,
    pub repeat: Repeat,
    pub shuffle_indices: Option<Vec<usize>>,
    pub session: String,
    pub seeds: Vec<String>,
}

impl Now {
    pub(crate) fn same_queue(&self, p: &Playing) -> bool {
        self.entity_type == p.entity_type
            && self.entity_id == p.entity_id
            && self.index == p.index
            && self.shuffle_indices == p.shuffle_indices
            && self.tracks.iter().map(|t| &t.id).eq(p.track_ids.iter())
    }
}

fn player_request(id: &str, ts: u64, queue: Option<&Now>, playback: Playback) -> Value {
    let mut msg = request(id, ts);
    let version = version(id, ts);
    let status = playback.json(&version);
    if let Some(now) = queue {
        let player = &mut msg["update_player_state"]["player_state"];
        player["player_queue"] = player_queue(now, &version);
        player["status"] = status;
    } else {
        msg["update_playing_status"]["playing_status"] = status;
    }
    msg
}

fn player_queue(now: &Now, version: &Value) -> Value {
    let repeat = match now.repeat {
        Repeat::Off => "NONE",
        Repeat::One => "ONE",
        Repeat::All => "ALL",
    };
    let radio = now.entity_type == "RADIO";
    let mut list: Vec<Value> = now
        .tracks
        .iter()
        .map(|t| {
            let mut v = json!({
                "playable_id": t.id,
                "album_id_optional": t.album_id,
                "playable_type": "TRACK",
                "from": now.from,
                "title": t.title,
            });
            if radio {
                v["track_info"] = json!({ "track_source_key": 0 });
                if !t.batch_id.is_empty() {
                    v["track_info"]["batch_id_optional"] = json!(t.batch_id);
                }
            }
            v
        })
        .collect();
    let mut queue = json!({
        "current_playable_index": now.index,
        "entity_id": now.entity_id,
        "entity_type": now.entity_type,
        "options": { "repeat_mode": repeat },
        "entity_context": "BASED_ON_ENTITY_BY_DEFAULT",
        "version": version,
        "from_optional": now.from,
    });
    if let Some(indices) = &now.shuffle_indices {
        queue["shuffle_optional"] = json!({ "playable_indices": indices });
    }
    if radio && !now.session.is_empty() {
        // В основном списке остаются ручные добавления и первая обложка рекомендаций.
        let first = now.tracks.iter().rposition(|t| t.batch_id.is_empty())
            .map_or(now.index + 1, |i| (i + 1).max(now.index + 1));
        let next = list.split_off(first);
        if let Some(cover) = next.first() {
            list.push(cover.clone());
        }
        queue["adding_options_optional"] = json!({ "radio_options": { "session_id": now.session } });
        queue["queue"] = json!({
            "wave_queue": {
                "live_playable_index": now.index,
                "entity_options": {
                    "wave_entity_optional": { "session_id": now.session, "seeds": now.seeds },
                    "track_sources": [{ "key": 0, "wave_source": { "source_type": "ONLINE_BY_DEFAULT" } }],
                },
            },
        });
        queue["queue"]["wave_queue"]["recommended_playable_list"] = Value::Array(next);
    }
    queue["playable_list"] = Value::Array(list);
    queue
}

fn version(device_id: &str, ts: u64) -> Value {
    json!({ "device_id": device_id, "version": ts, "timestamp_ms": ts })
}

fn request(device_id: &str, ts: u64) -> Value {
    json!({
        "rid": format!("{device_id}-{ts}"),
        "player_action_timestamp_ms": ts,
        "activity_interception_type": "DO_NOT_INTERCEPT_BY_DEFAULT",
    })
}

fn transfer_request(device_id: &str, ts: u64, target_id: &str) -> Value {
    let mut msg = request(device_id, ts);
    msg["update_active_device"] = json!({ "device_id_optional": target_id });
    msg
}

fn check_error(state: &Value) -> Res<()> {
    match state.get("error").filter(|e| !e.is_null()) {
        Some(e) => Err(format!("ynison: {e}")),
        None => Ok(()),
    }
}

/// Соединение с Ynison и текущее состояние, которое сервер присылает первым.
fn connect(token: &str, device_id: &str, active: Option<f32>) -> Res<(Socket, Value)> {
    connect_with(token, device_id, active, false)
}

fn connect_with(token: &str, device_id: &str, active: Option<f32>, controller: bool) -> Res<(Socket, Value)> {
    let info = json!({ "app_name": APP, "type": DEVICE.1 }).to_string();
    let mut protocol = json!({ "Ynison-Device-Id": device_id, "Ynison-Device-Info": info });
    let mut redirect = open(REDIRECT, token, &protocol)?;
    let to = read_json(&mut redirect)?;
    let _ = redirect.close(None);
    let host = to.get("host").and_then(Value::as_str).ok_or("ynison: нет host")?;
    protocol["Ynison-Redirect-Ticket"] = to.get("redirect_ticket").cloned().unwrap_or_default();
    protocol["Ynison-Session-Id"] = to.get("session_id").cloned().unwrap_or_default();

    let mut ws = open(&format!("wss://{host}/ynison_state.YnisonStateService/PutYnisonState"), token, &protocol)?;
    send_json(&mut ws, hello_with(device_id, active, controller))?;
    let state = read_json(&mut ws)?;
    Ok((ws, state))
}

fn open(url: &str, token: &str, protocol: &Value) -> Res<Socket> {
    let header = |v: String| HeaderValue::from_str(&v).map_err(|e| format!("ynison: {e}"));
    let mut req = url.into_client_request().map_err(|e| format!("ynison: {e}"))?;
    let h = req.headers_mut();
    h.insert("Sec-WebSocket-Protocol", header(format!("Bearer, v2, {protocol}"))?);
    h.insert("Origin", HeaderValue::from_static("https://music.yandex.ru"));
    h.insert("Authorization", header(format!("OAuth {token}"))?);
    let uri = req.uri();
    let host = uri.host().ok_or("ynison: нет хоста")?;
    let addr = (host, uri.port_u16().unwrap_or(443))
        .to_socket_addrs()
        .map_err(|e| format!("ynison: {e}"))?
        .next()
        .ok_or("ynison: адрес не найден")?;
    let tcp = TcpStream::connect_timeout(&addr, TIMEOUT).map_err(|e| format!("ynison: {e}"))?;
    tcp.set_read_timeout(Some(TIMEOUT)).map_err(|e| format!("ynison: {e}"))?;
    tcp.set_write_timeout(Some(TIMEOUT)).map_err(|e| format!("ynison: {e}"))?;
    let (ws, _) = tungstenite::client_tls_with_config(req, tcp, None, None).map_err(|e| format!("ynison: {e}"))?;
    Ok(ws)
}

fn send_json(ws: &mut Socket, msg: Value) -> Res<()> {
    ws.send(Message::text(msg.to_string())).map_err(|e| e.to_string())
}

fn read_json(ws: &mut Socket) -> Res<Value> {
    loop {
        match ws.read().map_err(|e| format!("ynison: {e}"))? {
            Message::Text(t) => return serde_json::from_str(&t).map_err(|e| format!("ynison: {e}")),
            Message::Close(f) => return Err(format!("ynison закрыл соединение: {f:?}")),
            _ => {}
        }
    }
}

/// Первое сообщение: пустая очередь с нулевой версией, поэтому сервер оставляет свою.
#[cfg_attr(not(test), allow(dead_code))]
fn hello(device_id: &str, volume: Option<f32>) -> Value {
    hello_with(device_id, volume, false)
}

fn hello_with(device_id: &str, volume: Option<f32>, controller: bool) -> Value {
    let player = volume.is_some();
    let version = version(device_id, 0);
    json!({
        "update_full_state": {
            "player_state": {
                "player_queue": {
                    "current_playable_index": -1,
                    "entity_id": "",
                    "entity_type": "VARIOUS",
                    "playable_list": [],
                    "options": { "repeat_mode": "NONE" },
                    "entity_context": "BASED_ON_ENTITY_BY_DEFAULT",
                    "version": version,
                    "from_optional": "",
                },
                "status": {
                    "duration_ms": 0,
                    "paused": true,
                    "playback_speed": 1,
                    "progress_ms": 0,
                    "version": version,
                },
            },
            "device": {
                "capabilities": {
                    "can_be_player": player,
                    "can_be_remote_controller": controller,
                    "volume_granularity": if player { 100 } else { 0 },
                },
                "info": {
                    "device_id": device_id, "type": DEVICE.0, "title": "Яндекс Музыка RS",
                    "app_name": APP, "app_version": env!("CARGO_PKG_VERSION"),
                },
                "volume_info": { "volume": volume.unwrap_or_default().clamp(0.0, 1.0), "version": version },
                "is_shadow": !player,
            },
            "is_currently_active": false,
        },
        "rid": device_id,
        "player_action_timestamp_ms": 0,
        "activity_interception_type": "DO_NOT_INTERCEPT_BY_DEFAULT",
    })
}

fn num(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

/// У каждого трека должна быть ровно одна позиция в перемешанной очереди.
fn shuffle_order(queue: &Value, len: usize) -> Option<Vec<usize>> {
    let indices = queue.pointer("/shuffle_optional/playable_indices")?.as_array()?;
    if indices.len() != len {
        return None;
    }
    let mut seen = vec![false; len];
    let mut order = Vec::with_capacity(len);
    for n in indices {
        let i = usize::try_from(num(n)?).ok()?;
        if *seen.get(i)? {
            return None;
        }
        seen[i] = true;
        order.push(i);
    }
    Some(order)
}

fn device_kind_label(kind: &str) -> &'static str {
    match kind {
        "SMART_SPEAKER" => "Умная колонка",
        "ANDROID" => "Android",
        "IOS" => "iPhone / iPad",
        "WEB_DESKTOP" => "Компьютер",
        "WEB" => "Браузер",
        "TV" | "ANDROID_TV" | "APPLE_TV" | "WEB_TV" => "Телевизор",
        "ANDROID_WEAR" => "Часы",
        _ => "Устройство",
    }
}

fn parse_devices(state: &Value, my_id: &str) -> Vec<Device> {
    let active_id = state["active_device_id_optional"].as_str().unwrap_or_default();
    let Some(list) = state["devices"].as_array() else { return Vec::new() };
    let mut out = Vec::new();
    for d in list {
        if d["is_offline"].as_bool() == Some(true)
            || d["is_shadow"].as_bool() == Some(true)
            || d["capabilities"]["can_be_player"].as_bool() == Some(false)
        {
            continue;
        }
        let id = d["info"]["device_id"].as_str().unwrap_or_default();
        if id.is_empty() || id == my_id {
            continue;
        }
        let raw_kind = d["info"]["type"].as_str().unwrap_or_default();
        let kind_label = device_kind_label(raw_kind);
        let raw_title = d["info"]["title"].as_str().unwrap_or_default().trim();
        let app_name = d["info"]["app_name"].as_str().unwrap_or_default().trim();
        let title = if !raw_title.is_empty() {
            raw_title
        } else if !app_name.is_empty() {
            app_name
        } else {
            kind_label
        };
        let kind = if kind_label != title {
            kind_label
        } else if !app_name.is_empty() && app_name != title {
            app_name
        } else {
            "Яндекс Музыка"
        };
        out.push(Device {
            id: id.to_string(),
            title: title.to_string(),
            kind: kind.to_string(),
            active: !active_id.is_empty() && active_id == id,
        });
    }
    out
}

fn parse(state: &Value) -> Option<Playing> {
    let player = state.get("player_state")?;
    let queue = player.get("player_queue")?;
    let status = player.get("status")?;
    let str_at = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let entries = queue.get("playable_list")?.as_array()?;
    let selected = usize::try_from(num(queue.get("current_playable_index")?)?).ok()?;
    let is_track = |p: &Value| p.get("playable_type").and_then(Value::as_str) == Some("TRACK");
    if !is_track(entries.get(selected)?) { return None; }
    let index = entries[..selected].iter().filter(|p| is_track(p)).count();
    let track_ids: Vec<_> = entries.iter().filter(|p| is_track(p)).map(|p| str_at(p, "playable_id")).collect();
    let repeat = match queue.pointer("/options/repeat_mode").and_then(Value::as_str) {
        Some("ONE") => Repeat::One,
        Some("ALL") => Repeat::All,
        _ => Repeat::Off,
    };
    let shuffle_indices = if track_ids.len() == entries.len() { shuffle_order(queue, entries.len()) } else { None };
    Some(Playing {
        entity_type: str_at(queue, "entity_type"),
        entity_id: str_at(queue, "entity_id"),
        track_ids,
        index,
        paused: status["paused"].as_bool().unwrap_or(true),
        repeat,
        shuffle_indices,
        progress_ms: status.get("progress_ms").and_then(num).unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn shuffle_requires_a_permutation() {
        for order in [[0, 0], [1, 2], [0, -1]] {
            let q = serde_json::json!({"shuffle_optional": {"playable_indices": order}});
            assert_eq!(super::shuffle_order(&q, 2), None);
        }
        let q = serde_json::json!({"shuffle_optional": {"playable_indices": ["1", "0"]}});
        assert_eq!(super::shuffle_order(&q, 2), Some(vec![1, 0]));
        assert_eq!(super::shuffle_order(&q, 3), None);
    }

    #[test]
    fn mixed_queue_keeps_the_selected_track() {
        let mut state = serde_json::json!({"player_state": {"status": {}, "player_queue": {
            "playable_list": [
                {"playable_type": "OTHER", "playable_id": "x"},
                {"playable_type": "TRACK", "playable_id": "a"},
                {"playable_type": "TRACK", "playable_id": "b"}
            ]
        }}});
        for (index, expected) in [(1, Some("a")), (2, Some("b")), (0, None), (3, None), (-1, None)] {
            state["player_state"]["player_queue"]["current_playable_index"] = index.into();
            let playing = super::parse(&state);
            assert_eq!(playing.as_ref().and_then(super::Playing::track_id), expected);
        }
    }

    #[test]
    fn parse_devices_filters_and_marks_active() {
        let state = serde_json::json!({
            "active_device_id_optional": "spk",
            "devices": [
                {"info": {"device_id": "me", "type": "ANDROID", "title": "RS"}, "capabilities": {"can_be_player": true}},
                {"info": {"device_id": "spk", "type": "SMART_SPEAKER", "title": "Станция Мини"}, "capabilities": {"can_be_player": true}},
                {"info": {"device_id": "off", "type": "WEB_DESKTOP", "title": "ПК"}, "is_offline": true, "capabilities": {"can_be_player": true}},
                {"info": {"device_id": "shd", "type": "WEB", "title": "Тень"}, "is_shadow": true, "capabilities": {"can_be_player": true}},
                {"info": {"device_id": "ctl", "type": "WEB", "title": "Пульт"}, "capabilities": {"can_be_player": false}},
                {"info": {"device_id": "pc", "type": "WEB_DESKTOP", "app_name": "Chrome"}, "capabilities": {"can_be_player": true}}
            ]
        });
        let list = super::parse_devices(&state, "me");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0], super::Device { id: "spk".into(), title: "Станция Мини".into(), kind: "Умная колонка".into(), active: true });
        assert_eq!(list[1], super::Device { id: "pc".into(), title: "Chrome".into(), kind: "Компьютер".into(), active: false });
    }

    #[test]
    fn transfer_request_sets_active_device() {
        let msg = super::transfer_request("me-ctl", 42, "spk");
        assert_eq!(msg["update_active_device"]["device_id_optional"], "spk");
        assert_eq!(msg["player_action_timestamp_ms"], 42);
    }

    /// Живой запрос с токеном из config.json: `cargo test ynison -- --ignored --nocapture`.
    /// Записывает текущий трек на 30-й секунде и проверяет, что сервер это запомнил.
    #[test]
    #[ignore]
    fn live_round_trip() {
        let token = crate::config::Config::load().token.expect("нужен вход");
        let device = super::device_id();
        let p = super::playing(&token, &device).unwrap();
        println!("было: {} {} трек {:?} на {} мс", p.entity_type, p.entity_id, p.track_id(), p.progress_ms);
        let id = p.track_id().expect("ничего не играло").to_string();
        let now = super::Now {
            entity_type: if p.entity_type == "RADIO" { "RADIO" } else { "VARIOUS" },
            entity_id: p.entity_id.clone(),
            from: "desktop_win-radio-default".into(),
            tracks: vec![super::Playable { id: id.clone(), album_id: String::new(), title: String::new(), batch_id: String::new() }],
            index: 0,
            playback: super::Playback { progress_ms: 30_000, duration_ms: 180_000, paused: true },
            repeat: Default::default(),
            shuffle_indices: None,
            seeds: Vec::new(),
            session: String::new(),
        };
        let (mut socket, _) = super::connect(&token, &device, None).unwrap();
        let ts = super::session::now_ms();
        let update = super::player_request(&device, ts, Some(&now), now.playback);
        super::send_json(&mut socket, update).unwrap();
        assert!(super::read_json(&mut socket).unwrap().get("error").is_none());
        let _ = socket.close(None);
        let after = super::playing(&token, &device).unwrap();
        println!("стало: {} {} трек {:?} на {} мс", after.entity_type, after.entity_id, after.track_id(), after.progress_ms);
        assert_eq!(after.track_id(), Some(id.as_str()));
        assert_eq!(after.progress_ms, 30_000);
    }
}
