//! Ротор («Моя волна»), настройки волны, колесо вайбов и фидбек прослушиваний.

use reqwest::Method;
use serde_json::{json, Value};

use super::client::{iso_now, lang, now, short, Api};
use super::types::{
    hex_color, parse_batch, pic, radio_list, s, str_of, Batch, RadioStation, Res, WaveSession, WaveSettingGroup, WaveSettingOption, WheelItem, WAVE,
};

/// «Меньше ИИ»: оригинал шлёт его заголовком в запросах сессий ротора.
pub static LESS_AI: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// «Треки 18+»: выключено — новая сессия волны просит без них (`allowExplicit`).
pub static ALLOW_EXPLICIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn allow_explicit() -> bool {
    ALLOW_EXPLICIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Сид «Под занятие»: `activity:…`.
pub fn is_activity(seed: &str) -> bool {
    seed.starts_with("activity:")
}

/// Волну можно закрепить и лайкнуть (`isLikeEnabled` оригинала): не «Моя волна», не «Перемешать» и не плейлист.
pub fn station_likable(station: &str) -> bool {
    station != WAVE && station != "diversity:reshuffle" && !station.starts_with("playlist:")
}

/// Волной можно поделиться (`isShareEnabled`): ещё и тип станции не `multivibe` и не `user`.
pub fn station_sharable(station: &str) -> bool {
    station_likable(station) && !matches!(station.split(':').next(), Some("multivibe" | "user"))
}

/// Ключ волны в Коллекции: сиды без повторов, по порядку, через запятую.
pub fn wave_key(seeds: &[String]) -> String {
    let mut seeds: Vec<&str> = seeds.iter().map(String::as_str).collect();
    seeds.sort_unstable();
    seeds.dedup();
    seeds.join(",")
}

/// Ответ `collection/sync` → ключи волн из `likedWaves`.
fn parse_liked_waves(v: &Value) -> Option<std::collections::HashSet<String>> {
    let liked = v.pointer("/values/likedWaves/values/liked")?.as_array()?;
    Some(
        liked
            .iter()
            .filter_map(|w| w.get("seeds")?.as_array())
            .map(|seeds| wave_key(&seeds.iter().filter_map(|s| s.as_str().map(String::from)).collect::<Vec<_>>()))
            .collect(),
    )
}

/// Фидбек сессии ротора: radioStarted / trackStarted / trackFinished / skip.
pub fn session_event(
    kind: &str,
    track: Option<&str>,
    played: Option<f64>,
    length: Option<f64>,
    batch_id: &str,
    from: &str,
) -> Value {
    let mut event = json!({ "type": kind, "timestamp": iso_now() });
    if kind == "radioStarted" {
        event["from"] = json!(from);
    }
    if let Some(t) = track {
        event["trackId"] = json!(t);
    }
    if let Some(p) = played {
        event["totalPlayedSeconds"] = json!(p);
    }
    if let Some(l) = length {
        event["trackLengthSeconds"] = json!(l);
    }
    let mut body = json!({ "event": event, "from": from });
    if !batch_id.is_empty() && kind != "radioStarted" {
        body["batchId"] = json!(batch_id);
    }
    body
}

impl Api {
    fn session_req(&self, path: &str, body: &Value) -> Res<Value> {
        let mut rb = self.desktop_req(Method::POST, path).json(body);
        if LESS_AI.load(std::sync::atomic::Ordering::Relaxed) {
            rb = rb.header("X-Yandex-Music-AI-Content-Rate", "reduced");
        }
        self.send_raw(rb)
    }

    /// Треки волны через сессию ротора.
    pub fn wave_session(&self, station: &str, session: WaveSession, queue: &[String], feedbacks: &[Value]) -> Res<Batch> {
        match &session {
            WaveSession::Next(id) => {
                let mut body = json!({ "queue": queue });
                if !feedbacks.is_empty() {
                    body["feedbacks"] = json!(feedbacks);
                }
                match self.session_req(&format!("/rotor/session/{id}/tracks"), &body) {
                    Ok(v) => return parse_batch(&v, id.to_string()),
                    Err(e) => crate::config::log(format!("сессия {id}: {e}, начинаем новую")),
                }
            }
            WaveSession::Clone(id) => {
                let mut body = json!({
                    "queue": queue,
                    "includeTracksInResponse": true,
                    "includeWaveModel": true,
                    "interactive": false,
                });
                if !allow_explicit() {
                    body["allowExplicit"] = json!(false);
                }
                match self.session_req(&format!("/rotor/session/{id}/clone"), &body) {
                    Ok(v) => {
                        let id = str_of(&v, "radioSessionId");
                        return parse_batch(&v, id);
                    }
                    Err(e) => crate::config::log(format!("сессия {id}: {e}, начинаем новую")),
                }
            }
            WaveSession::New | WaveSession::Tuned(_) => {}
        }
        // У «Моей волны на двоих» два сида, они приходят через запятую.
        let mut seeds: Vec<String> = station.split(',').map(String::from).collect();
        if station == WAVE {
            match session {
                WaveSession::Tuned(settings) => seeds.extend(settings.into_iter().filter(|s| !s.is_empty())),
                _ => seeds.extend(self.wave_settings()),
            }
        }
        let mut body = json!({
            "seeds": seeds,
            "includeTracksInResponse": true,
            "includeWaveModel": true,
            "interactive": true,
        });
        if !allow_explicit() {
            body["allowExplicit"] = json!(false);
        }
        let v = self.session_req("/rotor/session/new", &body)?;
        let id = str_of(&v, "radioSessionId");
        Ok(Batch { seeds, ..parse_batch(&v, id)? })
    }

    /// История прослушиваний: оригинал шлёт её при каждой смене трека.
    pub fn plays(&self, uid: &str, play: &Value) -> Res<()> {
        let now = iso_now();
        let rb = self
            .desktop_req(Method::POST, "/plays")
            .header("X-Yandex-Music-Multi-Auth-User-Id", uid)
            .query(&[("clientNow", now.as_str())])
            .json(&json!({ "plays": [play] }));
        let (status, text) = self.send_text(rb)?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {status}: {}", short(&text)))
        }
    }

    /// Место в выпуске подкаста или книги (`streams/progress/sync`), как у оригинала.
    pub fn progress_sync(&self, track_id: &str, position_sec: u64, length_sec: u64) -> Res<()> {
        let now = iso_now();
        let stream = json!({
            "trackId": track_id,
            "positionSec": position_sec,
            "trackLengthSec": length_sec,
            "finished": position_sec >= length_sec,
            "timestamp": now,
        });
        let rb = self
            .desktop_req(Method::POST, "/streams/progress/sync")
            .json(&json!({ "lastSyncTimestamp": now, "trackStreams": [stream] }));
        let (status, text) = self.send_text(rb)?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {status}: {}", short(&text)))
        }
    }

    /// Настройки «Моей волны» (`setting…`), выбранные в любом клиенте.
    pub fn wave_settings(&self) -> Vec<String> {
        let v = match self.get("/rotor/wave/last", &[]) {
            Ok(v) => v,
            Err(e) => {
                crate::config::log(format!("rotor/wave/last: {e}"));
                return Vec::new();
            }
        };
        let seeds: Vec<&str> = v
            .get("seeds")
            .and_then(|s| s.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        let (settings, rest): (Vec<&str>, Vec<&str>) = seeds.into_iter().partition(|s| s.starts_with("setting"));
        if rest == [WAVE] {
            settings.into_iter().map(String::from).collect()
        } else {
            Vec::new()
        }
    }

    /// Подпись и название последней волны аккаунта, если это волна по `station`.
    pub fn wave_title(&self, station: &str) -> Option<(String, String)> {
        let v = match self.get("/rotor/wave/last", &[]) {
            Ok(v) => v,
            Err(e) => {
                crate::config::log(format!("rotor/wave/last: {e}"));
                return None;
            }
        };
        let name = str_of(&v, "name");
        (v.pointer("/seeds/0").and_then(|s| s.as_str()) == Some(station) && !name.is_empty())
            .then(|| (str_of(&v, "description"), name))
    }

    /// Станции, которые «Радио» предлагает пользователю.
    pub fn radio_dashboard(&self) -> Res<Vec<RadioStation>> {
        let v = self.get("/rotor/stations/dashboard", &[("language", lang().as_str())])?;
        Ok(v.get("stations").map(radio_list).unwrap_or_default())
    }

    /// Все станции радио: жанры с поджанрами, занятия, настроения, эпохи.
    pub fn radio_stations(&self) -> Res<Vec<RadioStation>> {
        self.get("/rotor/stations/list", &[("language", lang().as_str())]).map(|v| radio_list(&v))
    }

    /// Доступные группы настроек «Моей волны» с сервера.
    pub fn wave_setting_groups(&self) -> Res<Vec<WaveSettingGroup>> {
        let v = self.get("/rotor/wave/settings", &[])?;
        let all = v.get("settingRestrictions").ok_or("нет settingRestrictions")?;
        let activities: Vec<WaveSettingOption> = v
            .get("blocks")
            .and_then(|b| b.as_array())
            .into_iter()
            .flatten()
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("contexts"))
            .filter_map(|b| b.get("items")?.as_array())
            .flatten()
            .filter_map(|it| {
                Some(WaveSettingOption {
                    name: str_of(it, "name"),
                    seed: format!("{}:{}", it.pointer("/id/type")?.as_str()?, it.pointer("/id/tag")?.as_str()?),
                    image: it.get("fullImageUrl").and_then(|u| u.as_str()).map(|u| pic(u, 48)),
                    any: false,
                })
            })
            .collect();
        let activity = (!activities.is_empty()).then(|| WaveSettingGroup { name: "Под занятие".into(), options: activities });
        let groups = activity
            .into_iter()
            .chain(["diversity", "moodEnergy", "language"].iter().filter_map(|key| all.get(*key)).map(|g| WaveSettingGroup {
                name: str_of(g, "name"),
                options: g
                    .get("possibleValues")
                    .and_then(|a| a.as_array())
                    .map(|a| {
                        a.iter()
                            .map(|o| WaveSettingOption {
                                name: str_of(o, "name"),
                                seed: str_of(o, "serializedSeed"),
                                image: o.get("imageUrl").and_then(|u| u.as_str()).map(String::from),
                                any: o.get("unspecified").and_then(|u| u.as_bool()).unwrap_or(false),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            }))
            .collect();
        Ok(groups)
    }

    /// Отправить фидбек сессии (тело из [`session_event`]).
    pub fn session_feedback(&self, session: &str, body: &Value) -> Res<()> {
        self.session_req(&format!("/rotor/session/{session}/feedback/"), body).map(|_| ())
    }

    /// Фидбек станции: radioStarted / trackStarted / trackFinished / skip.
    pub fn feedback(&self, station: &str, kind: &str, track: Option<&str>, played: Option<f64>, batch_id: &str, from: &str) -> Res<()> {
        let mut body = json!({ "type": kind, "timestamp": now().as_secs_f64() });
        if kind == "radioStarted" {
            body["from"] = json!(from);
        }
        if let Some(t) = track {
            body["trackId"] = json!(t);
        }
        if let Some(p) = played {
            body["totalPlayedSeconds"] = json!(p);
        }
        let mut rb = self.req(Method::POST, &format!("/rotor/station/{station}/feedback")).json(&body);
        if !batch_id.is_empty() {
            rb = rb.query(&[("batch-id", batch_id)]);
        }
        self.send(rb).map(|_| ())
    }

    /// Колесо вайбов для играющей волны; пустые `seeds` — без контекста.
    pub fn wheel(&self, seeds: &[String]) -> Res<Vec<WheelItem>> {
        let body = if seeds.is_empty() { json!({}) } else { json!({ "context": { "type": "WAVE", "data": { "seeds": seeds } } }) };
        let (status, text) = self.send_text(self.desktop_req(Method::POST, "/wheel/new").json(&body))?;
        if !status.is_success() {
            return Err(format!("HTTP {status}: {}", short(&text)));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let v = v.get("result").cloned().unwrap_or(v);
        Ok(v.get("items")
            .and_then(|i| i.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|it| {
                        let d = it.get("data")?;
                        Some(WheelItem {
                            name: d.pointer("/wave/name")?.as_str()?.to_string(),
                            description: str_of(it, "description"),
                            cover: d.pointer("/agent/cover/uri").and_then(|u| u.as_str()).map(String::from),
                            round: d.pointer("/agent/entity/type").and_then(|t| t.as_str()) == Some("artist"),
                            control_accent: it.get("style").and_then(Value::as_str) == Some("CONTROL_ACCENT"),
                            color: hex_color(d.pointer("/agent/cover/color")),
                            seeds: d
                                .pointer("/wave/seeds")
                                .and_then(|s| s.as_array())
                                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                                .unwrap_or_default(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Волны в Коллекции (ключи — `wave_key`): `collection/sync` только с `likedWaves`.
    pub fn liked_waves(&self) -> Res<std::collections::HashSet<String>> {
        let v = self.post_raw("/collection/sync", &json!({ "likedWaves": { "allValuesRequired": true } }))?;
        parse_liked_waves(&v).ok_or_else(|| "в ответе нет likedWaves".into())
    }

    /// «Нравится» у волны: `collection/v1/waves/like` или `unlike`.
    pub fn like_wave(&self, seeds: &[String], like: bool) -> Res<()> {
        let path = if like { "/collection/v1/waves/like" } else { "/collection/v1/waves/unlike" };
        let key = wave_key(seeds);
        let seeds: Vec<&str> = key.split(',').collect();
        self.post_raw(path, &json!({ "waves": [{ "seeds": seeds }] })).map(|_| ())
    }

    /// «Поделиться» волной: ссылка `/myvibe/<shareId>` на сайте Музыки.
    pub fn share_wave(&self, seeds: &[String]) -> Res<String> {
        let v = self.send_raw(self.desktop_req(Method::PUT, "/wave/v1/shares").json(&json!({ "seeds": seeds })))?;
        let id = s(v.get("shareId")).ok_or("в ответе нет shareId")?;
        Ok(format!("https://music.yandex.ru/myvibe/{id}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn station_menu_follows_like_and_share_rules_of_original() {
        for station in ["genre:rock", "artist:1", "track:2", "activity:road-trip", "mood:calm"] {
            assert!(station_likable(station), "{station}");
            assert!(station_sharable(station), "{station}");
        }
        for station in [WAVE, "diversity:reshuffle", "playlist:10_3"] {
            assert!(!station_likable(station), "{station}");
            assert!(!station_sharable(station), "{station}");
        }
        assert!(station_likable("multivibe:abc") && !station_sharable("multivibe:abc"));
        assert!(station_likable("user:other") && !station_sharable("user:other"));
    }

    #[test]
    fn liked_waves_are_keyed_by_sorted_unique_seeds() {
        let v = json!({ "values": { "likedWaves": { "info": { "revision": 7 }, "values": { "liked": [
            { "seeds": ["genre:rock"], "timestamp": "2026-11-01T00:00:00Z" },
            { "seeds": ["mood:calm", "activity:road-trip", "mood:calm"], "timestamp": "2026-11-02T00:00:00Z" },
            { "timestamp": "2026-11-03T00:00:00Z" }
        ] } } } });
        let keys = parse_liked_waves(&v).unwrap();
        assert_eq!(keys.len(), 2);
        assert!(keys.contains("genre:rock"));
        assert!(keys.contains("activity:road-trip,mood:calm"));
        assert_eq!(wave_key(&["mood:calm".into(), "activity:road-trip".into()]), "activity:road-trip,mood:calm");
        assert!(parse_liked_waves(&json!({ "values": {} })).is_none());
    }
}
