//! HTTP-клиент API Яндекс Музыки: заголовки, подписи запросов, потоки скачивания.

use base64::Engine as _;
use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::Method;
use serde_json::Value;
use sha2::Sha256;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::types::{s, str_of, Account, Res};

/// Адрес API Музыки.
pub const API_BASE: &str = "https://api.music.yandex.net";

/// OAuth-приложение Яндекс Музыки для Android: вход по коду устройства на ya.ru/device.
pub const OAUTH_CLIENT_ID: &str = "23cabbbdc6cd418abb4b39c32c41195d";
pub const OAUTH_CLIENT_SECRET: &str = "53bc75238f0c4d08a118e51fe9203300";
pub const OAUTH_BASE: &str = "https://oauth.yandex.ru";

/// Соль ссылки на mp3 из download-info.
pub const MP3_SALT: &str = "XGRlBW9FXlekgbPrRHuSiA";
/// Ключ подписи запросов get-file-info и текстов песен.
pub const SIGN_KEY: &str = "p93jhgh689SBReK6ghtw62";

/// Заголовок клиента для старых методов (стрим, лайки, очередь).
pub const ANDROID_CLIENT: &str = "YandexMusicAndroid/24023621";
/// Версия десктопного клиента, если официальное приложение не установлено.
const DESKTOP_VERSION_FALLBACK: &str = "5.126.1";

/// Ошибка `download_to`, когда загрузку остановили.
pub const STOPPED: &str = "остановлено";
const STREAM_TIMEOUT: Duration = Duration::from_secs(30);

/// Качество звука из настроек: 0 превосходное, 1 оптимальное, 2 экономичное.
pub static QUALITY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Включён классический интерфейс: «Моя музыка» грузится целиком, у исполнителя десять популярных треков.
pub static CLASSIC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static LANG: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());

/// Язык ответов сервера (названия блоков, описания).
pub fn set_lang(l: &str) {
    *LANG.write().unwrap() = l.to_string();
}

pub(super) fn lang() -> String {
    let l = LANG.read().unwrap();
    if l.is_empty() { "ru".into() } else { l.clone() }
}

/// Заголовок десктопного клиента для лендингов и блоков.
pub fn desktop_client() -> &'static str {
    static CLIENT: OnceLock<String> = OnceLock::new();
    CLIENT.get_or_init(|| {
        let version = crate::data::assets::Asar::open()
            .and_then(|mut a| a.read("package.json"))
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v.get("version")?.as_str().map(String::from))
            .filter(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
            .unwrap_or_else(|| DESKTOP_VERSION_FALLBACK.to_string());
        format!("YandexMusicDesktopAppWindows/{version}")
    })
}

/// Версия Android-клиента 2026.11.2: под неё сервер отдаёт нынешние страницы.
#[cfg(target_os = "android")]
pub const ANDROID_APP_CLIENT: &str = "YandexMusicAndroid/24026572";

#[cfg(target_os = "android")]
pub fn mobile_device_header() -> &'static str {
    static HEADER: OnceLock<String> = OnceLock::new();
    HEADER.get_or_init(|| device_header().replace("os=win32; os_version=", "os=Android; os_version=15"))
}

/// Заголовок `X-Yandex-Music-Device` в формате десктопного клиента.
pub fn device_header() -> &'static str {
    static HEADER: OnceLock<String> = OnceLock::new();
    HEADER.get_or_init(|| {
        let id = super::auth::device_id();
        let uuid = format!("{}-{}-{}-{}-{}", &id[..8], &id[8..12], &id[12..16], &id[16..20], &id[20..32]);
        let device: String = Sha256::digest(id.as_bytes()).iter().map(|x| format!("{x:02x}")).collect();
        format!("manufacturer=; model=; uuid={uuid}; os=win32; os_version=; device_id={device}; clid=0")
    })
}

/// Токен уходит только по https и только на хосты Яндекса.
pub fn token_allowed(url: &reqwest::Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    let Some(host) = url.host_str() else { return false };
    ["yandex.net", "yandex.ru"].iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// Адрес, безопасный для открытия в системном браузере (только https с хостом без логина).
pub fn browser_url(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url.trim()).ok()?;
    let ok = u.scheme() == "https" && u.host_str().is_some_and(|h| !h.is_empty()) && u.username().is_empty() && u.password().is_none();
    ok.then(|| u.to_string())
}

pub(super) fn now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

/// Время для фидбека сессий — ISO 8601 в UTC, как `new Date().toISOString()`.
pub fn iso_now() -> String {
    let d = now();
    let secs = d.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Дата из числа дней с 1970-01-01 (алгоритм civil_from_days).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        d.subsec_millis()
    )
}

pub(super) fn sign(msg: &str) -> Res<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(SIGN_KEY.as_bytes()).map_err(|e| e.to_string())?;
    mac.update(msg.as_bytes());
    Ok(base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes()))
}

pub(super) fn short(s: &str) -> String {
    s.chars().take(200).collect()
}

fn xml_tag<'a>(xml: &'a str, name: &str) -> Res<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = xml.find(&open).ok_or(format!("нет <{name}> в download-info"))? + open.len();
    let end = xml[start..].find(&close).ok_or(format!("нет </{name}>"))? + start;
    Ok(&xml[start..end])
}

/// Прямая ссылка `get-mp3` из XML download-info.
fn direct_mp3(xml: &str) -> Res<String> {
    let host = xml_tag(xml, "host")?;
    let path = xml_tag(xml, "path")?;
    let ts = xml_tag(xml, "ts")?;
    let sg = xml_tag(xml, "s")?;
    let digest = Md5::digest(format!("{MP3_SALT}{}{sg}", path.get(1..).unwrap_or("")).as_bytes());
    let hash: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("https://{host}/get-mp3/{hash}/{ts}{path}"))
}

/// Какой вариант download-info уже играет: докачка ищет его, а не выбирает качество заново.
#[derive(PartialEq, Eq)]
struct VariantKey {
    codec: String,
    bitrate: u64,
    preview: bool,
}

fn variant_key(x: &Value) -> VariantKey {
    VariantKey {
        codec: x.get("codec").and_then(|c| c.as_str()).unwrap_or("mp3").to_string(),
        bitrate: x.get("bitrateInKbps").and_then(|b| b.as_u64()).unwrap_or(0),
        preview: x.get("preview").and_then(|p| p.as_bool()).unwrap_or(false),
    }
}

fn find_variant<'a>(arr: &'a [Value], key: &VariantKey) -> Option<&'a Value> {
    arr.iter().find(|x| variant_key(x) == *key)
}

/// Вариант под текущее качество: 0 — максимальный mp3, 1 — mp3 до 192, 2 — минимальный mp3.
fn pick_variant(arr: &[Value], quality: u8) -> Option<&Value> {
    let rank = |x: &&Value| {
        (
            !x.get("preview").and_then(|p| p.as_bool()).unwrap_or(false),
            x.get("bitrateInKbps").and_then(|b| b.as_u64()).unwrap_or(0),
        )
    };
    let mp3 = || arr.iter().filter(|x| x.get("codec").and_then(|c| c.as_str()) == Some("mp3"));
    let full = |x: &&Value| !x.get("preview").and_then(|p| p.as_bool()).unwrap_or(false);
    let bitrate = |x: &&Value| x.get("bitrateInKbps").and_then(|b| b.as_u64()).unwrap_or(0);
    match quality {
        2 => mp3().filter(full).min_by_key(bitrate),
        1 => mp3().filter(full).filter(|x| bitrate(x) <= 192).max_by_key(bitrate),
        _ => None,
    }
    .or_else(|| mp3().max_by_key(rank))
    .or_else(|| arr.iter().max_by_key(rank))
}

/// Прямая ссылка на аудио и его формат («MP3 320»).
pub struct StreamUrl {
    pub url: String,
    pub format: String,
    again: Again,
}

impl StreamUrl {
    pub(crate) fn expects_flac(&self) -> bool {
        let codec = match &self.again {
            Again::Variant(key) => &key.codec,
            Again::File { codec, .. } => codec,
        };
        codec.eq_ignore_ascii_case("flac") || codec.eq_ignore_ascii_case("flac-mp4")
    }
}

enum Again {
    /// Тот же вариант download-info.
    Variant(VariantKey),
    /// get-file-info с тем же качеством и одним кодеком.
    File { quality: &'static str, codec: String },
}

/// Ответ `account/experiments/details` → имена экспериментов с группой `on`.
fn experiments_on(v: &Value) -> std::collections::HashSet<String> {
    v.as_object()
        .map(|m| m.iter().filter(|(_, e)| e.get("group").and_then(|g| g.as_str()) == Some("on")).map(|(k, _)| k.clone()).collect())
        .unwrap_or_default()
}

#[derive(Clone)]
pub struct Api {
    #[cfg(test)]
    test_base: Option<String>,
    pub(super) http: Client,
    stream_http: Client,
    token: String,
}

impl Api {
    pub fn new(token: &str) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(10))
            .user_agent("Yandex-Music-API")
            .gzip(true)
            .build()
            .expect("http client");
        let stream_http = Client::builder()
            .timeout(STREAM_TIMEOUT)
            .connect_timeout(Duration::from_secs(10))
            .user_agent("Yandex-Music-API")
            .build()
            .expect("stream http client");
        Api {
            http,
            stream_http,
            token: token.trim().to_string(),
            #[cfg(test)]
            test_base: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn local_server(base: String) -> Self {
        Self::local_server_with_stream_timeout(base, Duration::from_secs(5))
    }

    #[cfg(test)]
    fn local_server_with_stream_timeout(base: String, timeout: Duration) -> Self {
        Self {
            test_base: Some(base),
            http: Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap(),
            stream_http: Client::builder().no_proxy().timeout(timeout).build().unwrap(),
            token: String::new(),
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Запрос к API или по адресу из ответа сервера.
    pub(super) fn req(&self, method: Method, path_or_url: &str) -> RequestBuilder {
        self.req_as(method, path_or_url, ANDROID_CLIENT)
    }

    /// Запрос от имени десктопного клиента, с теми же заголовками, что у оригинала.
    pub(super) fn desktop_req(&self, method: Method, path: &str) -> RequestBuilder {
        self.req_as(method, path, desktop_client())
            .header("X-Yandex-Music-Device", device_header())
            .header("X-Yandex-Music-Without-Invocation-Info", "1")
    }

    fn req_as(&self, method: Method, path_or_url: &str, client: &str) -> RequestBuilder {
        let url = if path_or_url.starts_with("https://") || path_or_url.starts_with("http://") {
            path_or_url.to_string()
        } else {
            let base = API_BASE;
            #[cfg(test)]
            let base = self.test_base.as_deref().unwrap_or(base);
            format!("{base}{path_or_url}")
        };
        let trusted = reqwest::Url::parse(&url).is_ok_and(|u| token_allowed(&u));
        let mut rb = self
            .http
            .request(method, url)
            .header("X-Yandex-Music-Client", client)
            .header("Accept-Language", lang());
        if trusted && !self.token.is_empty() {
            rb = rb.header("Authorization", format!("OAuth {}", self.token));
        }
        rb
    }

    pub(super) fn send_text(&self, rb: RequestBuilder) -> Res<(reqwest::StatusCode, String)> {
        let resp = rb.send().map_err(|e| format!("сеть: {}", crate::config::chain(&e)))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| format!("сеть: {}", crate::config::chain(&e)))?;
        Ok((status, text))
    }

    /// Запрос к API, возвращает поле `result`.
    pub(super) fn send(&self, rb: RequestBuilder) -> Res<Value> {
        let (status, text) = self.send_text(rb)?;
        let v: Value = serde_json::from_str(&text).map_err(|_| format!("HTTP {status}: {}", short(&text)))?;
        if !status.is_success() {
            let msg = v
                .pointer("/error/message")
                .or_else(|| v.pointer("/error/name"))
                .and_then(|m| m.as_str())
                .unwrap_or("");
            if status.as_u16() == 401 || status.as_u16() == 403 {
                return Err(format!("нет доступа (HTTP {status}) — токен не подошёл или истёк. {msg}"));
            }
            return Err(format!("HTTP {status}: {msg}"));
        }
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    }

    pub(super) fn get(&self, path: &str, query: &[(&str, &str)]) -> Res<Value> {
        self.send(self.req(Method::GET, path).query(query))
    }

    /// Блоки лендингов отвечают так же, как официальному приложению для Windows.
    #[cfg(not(target_os = "android"))]
    pub fn get_raw(&self, path: &str) -> Res<Value> {
        self.send_raw(self.desktop_req(Method::GET, path))
    }

    /// На телефоне блоки как у мобильного клиента: сервер собирает страницы по его версии.
    #[cfg(target_os = "android")]
    pub fn get_raw(&self, path: &str) -> Res<Value> {
        let rb = self
            .req_as(Method::GET, path, ANDROID_APP_CLIENT)
            .header("X-Yandex-Music-Device", mobile_device_header());
        self.send_raw(rb)
    }

    pub fn post_raw(&self, path: &str, body: &Value) -> Res<Value> {
        self.send_raw(self.desktop_req(Method::POST, path).json(body))
    }

    pub(super) fn send_raw(&self, rb: RequestBuilder) -> Res<Value> {
        let (status, text) = self.send_text(rb)?;
        if !status.is_success() {
            return Err(format!("HTTP {status}: {}", short(&text)));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        Ok(v.get("result").cloned().unwrap_or(v))
    }

    /// Настройки аккаунта: `aiContentReductionEnabled` и прочее.
    pub fn account_settings(&self) -> Res<Value> {
        self.get("/account/settings", &[])
    }

    pub fn set_account_setting(&self, key: &str, value: &str) -> Res<()> {
        self.send(self.req(Method::POST, "/account/settings").form(&[(key, value)])).map(|_| ())
    }

    pub fn account(&self) -> Res<Account> {
        let v = self.get("/account/status", &[])?;
        let acc = v.get("account").ok_or("в ответе нет account")?;
        let uid = s(acc.get("uid")).ok_or("Яндекс не узнал токен — нужно войти заново")?;
        Ok(Account {
            uid,
            login: str_of(acc, "login"),
            has_plus: v.pointer("/plus/hasPlus").and_then(|x| x.as_bool()).unwrap_or(false),
        })
    }

    /// Имя для показа и ссылка на аватар 200×200.
    pub fn about(&self) -> Res<(String, Option<String>)> {
        let v = self.get("/account/about", &[])?;
        let name = s(v.get("publicName")).filter(|n| !n.is_empty()).unwrap_or_else(|| str_of(&v, "login"));
        let avatar = s(v.get("avatarId")).map(|id| format!("https://avatars.yandex.net/get-yapic/{id}/islands-200"));
        Ok((name, avatar))
    }

    /// Включённые серверные эксперименты оригинала (`account/experiments/details`).
    pub fn experiments_on(&self) -> Res<std::collections::HashSet<String>> {
        let v = self.get_raw("/account/experiments/details")?;
        Ok(experiments_on(&v))
    }

    // ---------- аудио ----------

    /// Что играть и его формат («FLAC», «MP3 320»). При «Превосходном» качестве — lossless.
    pub(crate) fn stream_url(&self, track_id: &str, quality: u8) -> Res<StreamUrl> {
        if quality == 0 {
            match self.file_info(track_id, "lossless", "flac-mp4,flac") {
                Ok((codec, url)) if codec.starts_with("flac") => {
                    return Ok(StreamUrl { url, format: "FLAC".into(), again: Again::File { quality: "lossless", codec } });
                }
                Ok(_) => {}
                Err(e) => crate::config::log(format!("flac {track_id}: {e}")),
            }
        }
        self.mp3_url(track_id, quality)
    }

    /// Прямая ссылка на mp3 и его формат («MP3 320»): сначала download-info, потом get-file-info.
    pub(crate) fn mp3_url(&self, track_id: &str, quality: u8) -> Res<StreamUrl> {
        match self.stream_url_legacy(track_id, quality) {
            Ok(u) => Ok(u),
            Err(e1) => self
                .file_info(track_id, "nq", "mp3,aac,he-aac")
                .map(|(codec, url)| StreamUrl {
                    format: codec.replace("he-", "HE-").to_uppercase(),
                    url,
                    again: Again::File { quality: "nq", codec },
                })
                .map_err(|e2| format!("download-info: {e1}; get-file-info: {e2}")),
        }
    }

    /// Новая подпись того же файла, что у `link`.
    pub fn stream_again(&self, track_id: &str, link: &StreamUrl) -> Res<String> {
        match &link.again {
            Again::Variant(key) => {
                let v = self.get(&format!("/tracks/{track_id}/download-info"), &[])?;
                let arr = v.as_array().ok_or("пустой download-info")?;
                let pick = find_variant(arr, key).ok_or("вариант файла больше не отдаётся")?;
                let info_url = pick.get("downloadInfoUrl").and_then(|u| u.as_str()).ok_or("нет downloadInfoUrl")?;
                self.mp3_from_info(info_url)
            }
            Again::File { quality, codec } => {
                let codecs = if codec.is_empty() { "mp3,aac,he-aac" } else { codec.as_str() };
                let (got, url) = self.file_info(track_id, quality, codecs)?;
                if !codec.is_empty() && !got.eq_ignore_ascii_case(codec) {
                    return Err(format!("докачка получила кодек {got}"));
                }
                Ok(url)
            }
        }
    }

    /// Lossless без шифрования есть только как FLAC в MP4. None — у трека нет FLAC.
    pub fn flac_url(&self, track_id: &str) -> Res<Option<String>> {
        let (codec, url) = self.file_info(track_id, "lossless", "flac-mp4,flac")?;
        Ok(codec.starts_with("flac").then_some(url))
    }

    fn stream_url_legacy(&self, track_id: &str, quality: u8) -> Res<StreamUrl> {
        let v = self.get(&format!("/tracks/{track_id}/download-info"), &[])?;
        let arr = v.as_array().ok_or("пустой download-info")?;
        let pick = pick_variant(arr, quality).ok_or("нет вариантов загрузки")?;
        let key = variant_key(pick);
        let codec = key.codec.to_uppercase();
        let format = match key.bitrate {
            0 => codec,
            kbps => format!("{codec} {kbps}"),
        };
        let info_url = pick.get("downloadInfoUrl").and_then(|u| u.as_str()).ok_or("нет downloadInfoUrl")?;
        Ok(StreamUrl { url: self.mp3_from_info(info_url)?, format, again: Again::Variant(key) })
    }

    /// XML одного варианта download-info → прямая ссылка.
    fn mp3_from_info(&self, info_url: &str) -> Res<String> {
        if !reqwest::Url::parse(info_url).is_ok_and(|u| token_allowed(&u)) {
            return Err("download-info: адрес не на сервере Яндекса".into());
        }
        let (status, xml) = self.send_text(self.req(Method::GET, info_url))?;
        if !status.is_success() {
            return Err(format!("download-info HTTP {status}"));
        }
        direct_mp3(&xml)
    }

    /// Кодек и ссылка из get-file-info.
    fn file_info(&self, track_id: &str, quality: &str, codecs: &str) -> Res<(String, String)> {
        let ts = now().as_secs().to_string();
        let transports = "raw";
        let mut sg = sign(&format!("{ts}{track_id}{quality}{codecs}{transports}").replace(',', ""))?;
        sg.pop();
        let v = self.get(
            "/get-file-info",
            &[
                ("ts", ts.as_str()),
                ("trackId", track_id),
                ("quality", quality),
                ("codecs", codecs),
                ("transports", transports),
                ("sign", sg.as_str()),
            ],
        )?;
        let di = v.get("downloadInfo").ok_or("нет downloadInfo")?;
        let url = di
            .get("url")
            .and_then(|u| u.as_str())
            .or_else(|| di.get("urls")?.get(0)?.as_str())
            .ok_or("нет url в downloadInfo")?;
        Ok((str_of(di, "codec"), url.to_string()))
    }

    /// Скачать файл потоком на диск; поднятый `stop` прерывает загрузку на следующем куске.
    pub fn download_to(&self, url: &str, path: &std::path::Path, stop: &std::sync::atomic::AtomicBool) -> Res<u64> {
        use std::io::{Read as _, Write as _};
        let mut resp = self.http.get(url).send().map_err(|e| format!("сеть: {}", crate::config::chain(&e)))?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        let expected = resp.content_length();
        let mut f = std::fs::File::create(path).map_err(|e| format!("файл: {e}"))?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut n = 0u64;
        loop {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(STOPPED.into());
            }
            let k = resp.read(&mut buf).map_err(|e| format!("загрузка прервалась: {e}"))?;
            if k == 0 {
                break;
            }
            f.write_all(&buf[..k]).map_err(|e| format!("файл: {e}"))?;
            n += k as u64;
        }
        f.sync_all().map_err(|e| format!("файл: {e}"))?;
        if expected.is_some_and(|e| e != n) {
            return Err(format!("загрузка оборвалась: {n} из {} байт", expected.unwrap_or(0)));
        }
        Ok(n)
    }

    /// Открыть аудио с байта `from` с таймаутом простоя чтения `STREAM_TIMEOUT`.
    pub fn open_from(&self, url: &str, from: u64) -> Res<reqwest::blocking::Response> {
        let mut req = self.stream_http.get(url).header(reqwest::header::ACCEPT_ENCODING, "identity");
        if from > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={from}-"));
        }
        let resp = req.send().map_err(|e| format!("сеть: {}", crate::config::chain(&e)))?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        if from > 0 && resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err("сервер не отдаёт файл с середины".into());
        }
        Ok(resp)
    }

    pub fn fetch_bytes(&self, url: &str) -> Res<Vec<u8>> {
        let resp = self.http.get(url).send().map_err(|e| format!("сеть: {}", crate::config::chain(&e)))?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.bytes().map(|b| b.to_vec()).map_err(|e| format!("сеть: {}", crate::config::chain(&e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn browser_urls() {
        assert_eq!(browser_url("https://music.yandex.ru/promo").as_deref(), Some("https://music.yandex.ru/promo"));
        assert!(browser_url(" https://github.com/a/b/releases/tag/v1.2.0 ").is_some());
        assert!(browser_url("http://music.yandex.ru/").is_none());
        assert!(browser_url("file:///C:/Windows/System32/calc.exe").is_none());
        assert!(browser_url(r"\\evil.com\share\x.exe").is_none());
        assert!(browser_url("ms-msdt:/id PCWDiagnostic").is_none());
        assert!(browser_url("search-ms:query=x").is_none());
        assert!(browser_url("javascript:alert(1)").is_none());
        assert!(browser_url("httpx://music.yandex.ru/").is_none());
        assert!(browser_url("https://music.yandex.ru@evil.com/").is_none());
        assert!(browser_url("").is_none());
    }

    #[test]
    fn hosts() {
        let ok = |s: &str| token_allowed(&reqwest::Url::parse(s).unwrap());
        assert!(ok("https://api.music.yandex.net/account/status"));
        assert!(ok("https://storage.mds.yandex.net/download-info/1"));
        assert!(!ok("http://api.music.yandex.net/"));
        assert!(!ok("https://evil.com/yandex.net"));
        assert!(!ok("https://yandex.net.evil.com/"));
        assert!(!ok("https://notyandex.ru/"));
    }

    #[test]
    fn experiments_on_are_those_in_group_on() {
        let v = json!({
            "WebNextWaveLikesAndShares": { "group": "on", "value": { "title": "on" } },
            "WebNextVibeDescription": { "group": "default", "value": { "title": "default" } },
            "WebNextOther": { "value": { "title": "on" } }
        });
        let on = experiments_on(&v);
        assert!(on.contains("WebNextWaveLikesAndShares"));
        assert_eq!(on.len(), 1);
        assert!(experiments_on(&json!([])).is_empty());
    }

    fn variants() -> Vec<Value> {
        vec![
            json!({"codec": "mp3", "bitrateInKbps": 320, "preview": true, "downloadInfoUrl": "https://storage.mds.yandex.net/preview"}),
            json!({"codec": "mp3", "bitrateInKbps": 64, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/low"}),
            json!({"codec": "mp3", "bitrateInKbps": 192, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/mid"}),
            json!({"codec": "mp3", "bitrateInKbps": 320, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/high"}),
        ]
    }

    #[test]
    fn quality_picks_bitrate_and_resume_keeps_that_variant() {
        let arr = variants();
        assert_eq!(pick_variant(&arr, 0).unwrap()["downloadInfoUrl"], "https://storage.mds.yandex.net/high");
        assert_eq!(pick_variant(&arr, 1).unwrap()["downloadInfoUrl"], "https://storage.mds.yandex.net/mid");
        assert_eq!(pick_variant(&arr, 2).unwrap()["downloadInfoUrl"], "https://storage.mds.yandex.net/low");
        let key = variant_key(pick_variant(&arr, 0).unwrap());
        let later = [
            json!({"codec": "mp3", "bitrateInKbps": 64, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/low-2"}),
            json!({"codec": "mp3", "bitrateInKbps": 320, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/high-2"}),
            json!({"codec": "aac", "bitrateInKbps": 320, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/aac"}),
        ];
        let again = find_variant(&later, &key).unwrap();
        assert_eq!(again["bitrateInKbps"], 320);
        assert_eq!(again["codec"], "mp3");
        assert_eq!(pick_variant(&later, 2).unwrap()["downloadInfoUrl"], "https://storage.mds.yandex.net/low-2");
        assert!(find_variant(&later[..1], &key).is_none());
    }

    #[test]
    fn direct_mp3_keeps_host_path_and_ts() {
        let xml = "<download-info><host>storage.mds.yandex.net</host><path>/x/y</path><ts>1700000000</ts><s>abc</s></download-info>";
        let url = direct_mp3(xml).unwrap();
        assert!(url.starts_with("https://storage.mds.yandex.net/get-mp3/"), "{url}");
        assert!(url.ends_with("/1700000000/x/y"), "{url}");
        assert_eq!(url, direct_mp3(xml).unwrap());
    }

    #[test]
    fn open_from_keeps_streaming_past_timeout() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = server.local_addr().unwrap();
        let h = std::thread::spawn(move || {
            let (mut sock, _) = server.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 256];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).unwrap();
                if n == 0 { break; }
                request.extend_from_slice(&buf[..n]);
            }
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n").unwrap();
            for b in b"abcdef" {
                std::thread::sleep(Duration::from_millis(80));
                sock.write_all(&[*b]).unwrap();
                sock.flush().unwrap();
            }
        });
        let api = Api::local_server_with_stream_timeout(format!("http://{addr}"), Duration::from_millis(150));
        let mut resp = api.open_from(&format!("http://{addr}/track.flac"), 0).unwrap();
        let mut body = Vec::new();
        resp.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"abcdef");
        h.join().unwrap();
    }

    #[test]
    fn open_from_times_out_when_stream_stalls() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = server.local_addr().unwrap();
        let h = std::thread::spawn(move || {
            let (mut sock, _) = server.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 256];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).unwrap();
                if n == 0 { break; }
                request.extend_from_slice(&buf[..n]);
            }
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n").unwrap();
            sock.write_all(b"a").unwrap();
            sock.flush().unwrap();
            std::thread::sleep(Duration::from_millis(500));
            let _ = sock.write_all(b"bcdef");
        });
        let api = Api::local_server_with_stream_timeout(format!("http://{addr}"), Duration::from_millis(150));
        let mut resp = api.open_from(&format!("http://{addr}/track.flac"), 0).unwrap();
        let mut first = [0u8; 1];
        resp.read_exact(&mut first).unwrap();
        assert_eq!(&first, b"a");
        let mut rest = [0u8; 5];
        let started = std::time::Instant::now();
        assert!(resp.read(&mut rest).is_err());
        assert!(started.elapsed() < Duration::from_millis(450));
        h.join().unwrap();
    }
}
