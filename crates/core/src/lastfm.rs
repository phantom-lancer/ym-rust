//! Last.fm: подпись запросов, отправка now playing и скробблов, веб-авторизация
//! и персистентная очередь на случай, когда сервис недоступен.

use crate::api::Track;
use crate::config::{log, write_private};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const API_URL: &str = "https://ws.audioscrobbler.com/2.0/";
pub const AUTH_URL: &str = "https://www.last.fm/api/auth/";
/// Ключи приложения, общие для всех сборок. Пользователь может указать свои.
pub const DEFAULT_API_KEY: &str = "703ed501ce5ecc7290cfca22ceda30cd";
pub const DEFAULT_API_SECRET: &str = "78ba2c9bea4d0be783393acf1a1a75e0";
/// Last.fm не принимает треки короче 30 секунд.
pub const MIN_DURATION_MS: u64 = 30_000;
/// Дольше четырёх минут скроббл не ждём.
pub const MAX_WAIT_SECS: f32 = 240.0;
/// Сколько скробблов уходит одним запросом `track.scrobble`.
pub const MAX_BATCH: usize = 50;
/// Предел офлайн-очереди: при переполнении отбрасываются самые старые записи.
pub const MAX_QUEUED: usize = 1000;

/// Ключи приложения: свои, если заданы оба, иначе встроенные.
pub fn credentials(api_key: &str, api_secret: &str) -> (String, String) {
    let (key, secret) = (api_key.trim(), api_secret.trim());
    if !key.is_empty() && !secret.is_empty() {
        (key.to_string(), secret.to_string())
    } else {
        (DEFAULT_API_KEY.to_string(), DEFAULT_API_SECRET.to_string())
    }
}

/// Страница, на которой пользователь разрешает доступ приложению.
pub fn auth_url(api_key: &str, token: &str) -> String {
    let mut url = reqwest::Url::parse(AUTH_URL).expect("lastfm auth url");
    url.query_pairs_mut().append_pair("api_key", api_key).append_pair("token", token);
    url.into()
}

/// Подпись запроса: MD5 от отсортированных по имени пар `имя+значение` и секрета.
pub fn sign(params: &BTreeMap<String, String>, secret: &str) -> String {
    let mut data = String::new();
    for (key, value) in params {
        if value.is_empty() {
            continue;
        }
        data.push_str(key);
        data.push_str(value);
    }
    data.push_str(secret);
    let digest = Md5::digest(data.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Ошибка, которую вернул сам Last.fm (`{"error": код, "message": "…"}`).
    Api { code: i32, message: String },
    Network(String),
    Protocol(String),
    NoSession,
}

impl Error {
    /// Повторять запрос позже бессмысленно: сессия или ключ отклонены навсегда.
    pub fn permanent(&self) -> bool {
        matches!(self, Error::Api { code, .. } if matches!(*code, 4 | 9 | 10 | 13 | 26))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api { code, message } if message.is_empty() => write!(f, "Last.fm: ошибка {code}"),
            Error::Api { code, message } => write!(f, "Last.fm: ошибка {code}: {message}"),
            Error::Network(e) => write!(f, "нет связи с Last.fm: {e}"),
            Error::Protocol(e) => write!(f, "неожиданный ответ Last.fm: {e}"),
            Error::NoSession => write!(f, "нет сессии Last.fm"),
        }
    }
}

impl std::error::Error for Error {}

/// Клиент Last.fm, привязанный к ключам и (для скробблинга) к сессии пользователя.
pub struct Client {
    api_key: String,
    api_secret: String,
    session_key: String,
    http: reqwest::blocking::Client,
}

impl Client {
    pub fn new(api_key: impl Into<String>, api_secret: impl Into<String>, session_key: impl Into<String>) -> Self {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(8))
            .connect_timeout(Duration::from_secs(5))
            .user_agent(concat!("yamusic-rs/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("lastfm http client");
        Self { api_key: api_key.into(), api_secret: api_secret.into(), session_key: session_key.into(), http }
    }

    fn require_session(&self) -> Result<(), Error> {
        if self.session_key.is_empty() {
            Err(Error::NoSession)
        } else {
            Ok(())
        }
    }

    fn call(&self, method: &str, extra: Vec<(String, String)>) -> Result<serde_json::Value, Error> {
        let mut signed = BTreeMap::new();
        signed.insert("method".to_string(), method.to_string());
        signed.insert("api_key".to_string(), self.api_key.clone());
        for (key, value) in extra {
            if !value.is_empty() {
                signed.insert(key, value);
            }
        }
        let sig = sign(&signed, &self.api_secret);
        let mut form: Vec<(String, String)> = signed.into_iter().collect();
        form.push(("api_sig".to_string(), sig));
        form.push(("format".to_string(), "json".to_string()));

        let response = self
            .http
            .post(API_URL)
            .form(&form)
            .send()
            .map_err(|e| Error::Network(crate::config::chain(&e)))?;
        let status = response.status();
        let mut body = Vec::new();
        response
            .take(1 << 20)
            .read_to_end(&mut body)
            .map_err(|e| Error::Network(crate::config::chain(&e)))?;
        let payload: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|_| Error::Protocol(format!("HTTP {status}, не JSON")))?;
        if let Some(err) = payload.get("error") {
            let code = err.as_i64().or_else(|| err.as_str().and_then(|s| s.parse().ok())).unwrap_or(0) as i32;
            let message = payload.get("message").and_then(|m| m.as_str()).unwrap_or_default().to_string();
            return Err(Error::Api { code, message });
        }
        Ok(payload)
    }

    /// Сообщить, что только начал играть трек.
    pub fn now_playing(&self, artist: &str, title: &str, album: &str, duration_secs: u32) -> Result<(), Error> {
        self.require_session()?;
        self.call(
            "track.updateNowPlaying",
            vec![
                ("artist".to_string(), artist.to_string()),
                ("track".to_string(), title.to_string()),
                ("album".to_string(), album.to_string()),
                ("duration".to_string(), duration_secs.to_string()),
                ("sk".to_string(), self.session_key.clone()),
            ],
        )
        .map(|_| ())
    }

    /// Отправить один скроббл.
    pub fn scrobble(&self, item: &Scrobble) -> Result<(), Error> {
        self.scrobble_batch(std::slice::from_ref(item))
    }

    /// Отправить несколько скробблов одним запросом (Last.fm принимает до 50).
    pub fn scrobble_batch(&self, items: &[Scrobble]) -> Result<(), Error> {
        self.require_session()?;
        if items.is_empty() {
            return Ok(());
        }
        let mut extra = Vec::with_capacity(items.len() * 5 + 1);
        for (i, item) in items.iter().enumerate() {
            extra.push((format!("artist[{i}]"), item.artist.clone()));
            extra.push((format!("track[{i}]"), item.title.clone()));
            extra.push((format!("timestamp[{i}]"), item.timestamp.to_string()));
            if !item.album.is_empty() {
                extra.push((format!("album[{i}]"), item.album.clone()));
            }
            if item.duration > 0 {
                extra.push((format!("duration[{i}]"), item.duration.to_string()));
            }
        }
        extra.push(("sk".to_string(), self.session_key.clone()));
        self.call("track.scrobble", extra).map(|_| ())
    }

    /// Начать веб-авторизацию: получить токен для ссылки [`auth_url`].
    pub fn get_token(&self) -> Result<String, Error> {
        let payload = self.call("auth.getToken", Vec::new())?;
        let token = payload.get("token").and_then(|t| t.as_str()).unwrap_or_default();
        if token.is_empty() {
            return Err(Error::Protocol("пустой токен".into()));
        }
        Ok(token.to_string())
    }

    /// Завершить веб-авторизацию: ключ сессии и имя пользователя.
    pub fn get_session(&self, token: &str) -> Result<(String, String), Error> {
        let payload = self.call("auth.getSession", vec![("token".to_string(), token.to_string())])?;
        let session = payload.get("session").ok_or_else(|| Error::Protocol("пустая сессия".into()))?;
        let key = session.get("key").and_then(|k| k.as_str()).unwrap_or_default();
        if key.is_empty() {
            return Err(Error::Protocol("пустой ключ сессии".into()));
        }
        let name = session.get("name").and_then(|n| n.as_str()).unwrap_or_default().to_string();
        Ok((key.to_string(), name))
    }
}

/// Один скроббл, который ждёт отправки в Last.fm.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scrobble {
    pub artist: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub album: String,
    pub timestamp: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub duration: u32,
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

impl Scrobble {
    /// Скроббл трека, если Last.fm его примет: только музыка длиннее 30 секунд.
    pub fn from_track(track: &Track, timestamp: i64) -> Option<Self> {
        if track.is_nonmusic() || track.duration_ms < MIN_DURATION_MS {
            return None;
        }
        let title = track.title.trim();
        let mut artist = track.artists.trim().to_string();
        if artist.is_empty() {
            artist = track
                .artist_list
                .iter()
                .map(|a| a.name.trim())
                .filter(|n| !n.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
        }
        if title.is_empty() || artist.is_empty() {
            return None;
        }
        Some(Self {
            artist,
            title: title.to_string(),
            album: track.album_title.trim().to_string(),
            timestamp,
            duration: (track.duration_ms / 1000) as u32,
        })
    }
}

/// Через сколько секунд прослушивания трек засчитывается:
/// половина длительности, но не больше четырёх минут.
pub fn wait_secs(duration_ms: u64) -> Option<f32> {
    (duration_ms >= MIN_DURATION_MS).then_some((duration_ms as f32 / 2000.0).min(MAX_WAIT_SECS))
}

#[derive(Debug, Default)]
pub struct FlushReport {
    pub sent: usize,
    pub dropped: usize,
    /// Временная ошибка, на которой остановилась отправка: очередь ждёт следующей попытки.
    pub stopped: Option<Error>,
    /// Постоянная ошибка, из-за которой сервис не примет эти записи.
    pub rejected: Option<Error>,
}

/// Персистентная очередь скробблов: переживает перезапуск и отправляется по порядку.
pub struct Queue {
    path: Option<PathBuf>,
    items: VecDeque<Scrobble>,
}

impl Queue {
    /// Прочитать очередь из файла. Отсутствующий или испорченный файл — пустая очередь.
    pub fn load(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        let mut items = VecDeque::new();
        if let Ok(data) = std::fs::read(&path) {
            if let Ok(list) = serde_json::from_slice::<Vec<Scrobble>>(&data) {
                items.extend(list);
            }
        }
        while items.len() > MAX_QUEUED {
            items.pop_front();
        }
        Self { path: Some(path), items }
    }

    /// Очередь в памяти (для тестов).
    pub fn in_memory() -> Self {
        Self { path: None, items: VecDeque::new() }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Добавить скроббл и сразу сохранить очередь: при выходе процесс не ждёт фоновых потоков.
    pub fn add(&mut self, item: Scrobble) {
        self.items.push_back(item);
        while self.items.len() > MAX_QUEUED {
            self.items.pop_front();
        }
        self.save();
    }

    /// Отправить очередь по порядку. Постоянные ошибки отбрасываются, временная
    /// останавливает отправку: этот скроббл и все следующие ждут связи.
    pub fn flush<F>(&mut self, mut send: F) -> FlushReport
    where
        F: FnMut(&[Scrobble]) -> Result<(), Error>,
    {
        let mut report = FlushReport::default();
        while !self.items.is_empty() {
            let n = self.items.len().min(MAX_BATCH);
            let batch: Vec<Scrobble> = self.items.iter().take(n).cloned().collect();
            match send(&batch) {
                Ok(()) => {
                    for _ in 0..n {
                        self.items.pop_front();
                    }
                    self.save();
                    report.sent += n;
                }
                Err(e) if e.permanent() => {
                    for _ in 0..n {
                        self.items.pop_front();
                    }
                    self.save();
                    report.dropped += n;
                    if report.rejected.is_none() {
                        report.rejected = Some(e);
                    }
                }
                Err(e) => {
                    report.stopped = Some(e);
                    break;
                }
            }
        }
        report
    }

    /// Атомарная запись через временный файл: при сбое остаётся старая очередь или новая.
    fn save(&self) {
        let Some(path) = &self.path else { return };
        if self.items.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        let Ok(data) = serde_json::to_vec(&self.items) else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        if write_private(&tmp, &data).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        } else {
            log(format!("lastfm: не удалось сохранить очередь в {}", path.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_path(name: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("yamusic-rs-test-{}-{n}-{name}", std::process::id()))
    }

    fn item(title: &str) -> Scrobble {
        Scrobble { artist: "Artist".into(), title: title.into(), album: String::new(), timestamp: 100, duration: 200 }
    }

    #[test]
    fn sign_matches_reference() {
        let params = BTreeMap::from([
            ("api_key".to_string(), "key".to_string()),
            ("artist".to_string(), "A".to_string()),
            ("method".to_string(), "test.method".to_string()),
            ("track".to_string(), "T".to_string()),
        ]);
        assert_eq!(sign(&params, "sec"), "67c24a690bcf34d1504e6b9b7f491ba2");
    }

    #[test]
    fn auth_url_escapes_values() {
        assert_eq!(auth_url("my key", "tok en"), "https://www.last.fm/api/auth/?api_key=my+key&token=tok+en");
    }

    #[test]
    fn credentials_use_defaults_unless_both_set() {
        assert_eq!(credentials("", ""), (DEFAULT_API_KEY.to_string(), DEFAULT_API_SECRET.to_string()));
        assert_eq!(credentials(" k ", ""), (DEFAULT_API_KEY.to_string(), DEFAULT_API_SECRET.to_string()));
        assert_eq!(credentials("k", " s "), ("k".to_string(), "s".to_string()));
    }

    #[test]
    fn permanent_codes() {
        for code in [4, 9, 10, 13, 26] {
            assert!(Error::Api { code, message: String::new() }.permanent());
        }
        assert!(!Error::Api { code: 6, message: String::new() }.permanent());
        assert!(!Error::Network("offline".into()).permanent());
        assert!(!Error::NoSession.permanent());
    }

    #[test]
    fn wait_and_track_rules() {
        assert_eq!(wait_secs(29_999), None);
        assert_eq!(wait_secs(30_000), Some(15.0));
        assert_eq!(wait_secs(180_000), Some(90.0));
        assert_eq!(wait_secs(600_000), Some(MAX_WAIT_SECS));
    }

    #[test]
    fn queue_survives_restart() {
        let path = temp_path("queue.json");
        let mut q = Queue::load(&path);
        q.add(item("One"));
        q.add(item("Two"));
        let reloaded = Queue::load(&path);
        assert_eq!(reloaded.len(), 2);
        assert_eq!(reloaded.items[0].title, "One");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn flush_stops_on_temporary_error() {
        let path = temp_path("flush.json");
        let mut q = Queue::load(&path);
        q.add(item("One"));
        q.add(item("Two"));
        let report = q.flush(|_| Err(Error::Network("offline".into())));
        assert_eq!((report.sent, report.dropped, report.stopped.is_some()), (0, 0, true));
        assert_eq!(q.len(), 2);

        let mut seen = Vec::new();
        let report = q.flush(|batch| {
            seen.extend(batch.iter().map(|s| s.title.clone()));
            Ok(())
        });
        assert_eq!(report.sent, 2);
        assert_eq!(seen, ["One", "Two"]);
        assert!(q.is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn flush_drops_permanent_errors() {
        let mut q = Queue::in_memory();
        q.add(item("One"));
        let report = q.flush(|_| Err(Error::Api { code: 9, message: "Invalid session key".into() }));
        assert_eq!((report.sent, report.dropped, report.rejected.is_some()), (0, 1, true));
        assert!(q.is_empty());
    }

    #[test]
    fn queue_is_capped_and_batched() {
        let mut q = Queue::in_memory();
        for i in 0..1005 {
            q.add(item(&i.to_string()));
        }
        assert_eq!(q.len(), MAX_QUEUED);
        assert_eq!(q.items.front().unwrap().title, "5");

        let mut batches = Vec::new();
        let report = q.flush(|batch| {
            batches.push(batch.len());
            Ok(())
        });
        assert_eq!(report.sent, 1000);
        assert_eq!(batches.iter().sum::<usize>(), 1000);
        assert!(batches.iter().all(|&n| n <= MAX_BATCH));
        assert_eq!(batches.len(), 20);
    }

    #[test]
    fn client_refuses_without_session() {
        let c = Client::new("key", "secret", "");
        assert_eq!(c.now_playing("a", "t", "", 100), Err(Error::NoSession));
        assert_eq!(c.scrobble(&item("t")), Err(Error::NoSession));
    }
}
