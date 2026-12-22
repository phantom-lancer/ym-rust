//! Модели данных и разбор JSON-ответов API Яндекс Музыки.

use serde_json::Value;
use std::num::NonZeroU64;
use std::sync::Arc;

use super::target;

pub const WAVE: &str = "user:onyourwave";

pub type Res<T> = Result<T, String>;

/// Ссылка на картинку Яндекса: `uri` содержит `%%` вместо размера.
pub fn pic(uri: &str, size: u32) -> String {
    let uri = uri.trim_start_matches("https://").trim_start_matches("http://");
    // get-music-misc отдаёт только эти размеры, на остальные — 404.
    let size = if uri.contains("/get-music-misc/") {
        [30, 40, 50, 75, 80, 100, 150, 160, 200, 300, 400, 460, 600, 700, 800, 1000]
            .into_iter()
            .find(|&s| s >= size)
            .unwrap_or(1000)
    } else if uri.contains("/get-yapic/") {
        // Аватары Яндекс ID оригинал берёт только 200x200.
        200
    } else if uri.contains("/get-music-feed-promotion/") {
        // У промо-картинок есть только 400x400 и 800x800 (`PromotionsCard`: size 400, srcset 2x).
        if size <= 400 { 400 } else { 800 }
    } else {
        [50, 100, 200, 300, 400, 600, 1000].into_iter().find(|&s| s >= size).unwrap_or(1000)
    };
    format!("https://{}", uri.replace("%%", &format!("{size}x{size}")))
}

/// Промо-картинка целиком, без обрезки до квадрата, как в мобильном клиенте.
pub fn pic_wide(uri: &str) -> String {
    if uri.contains("/get-music-feed-promotion/") {
        // `mWxH` вписывает картинку в рамку, а не обрезает: 1146×765 → 1000×668.
        format!("https://{}", uri.trim_start_matches("https://").replace("%%", "m1000x1000"))
    } else {
        pic(uri, 1000)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Named {
    pub id: String,
    pub name: String,
    pub cover: Option<String>,
    /// Фото без фона: его ставят над названием трека в «Моей волне».
    pub cutout: Option<String>,
    /// «Сборник» вместо исполнителя.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub various: bool,
    /// Составной исполнитель («A & B») по частям: меню трека открывает их по отдельности.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub decomposed: Vec<Named>,
}

#[derive(Clone, Debug)]
pub(super) struct PlaylistSlot {
    pub(super) revision: u64,
    pub(super) index: usize,
    pub(super) album: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Track {
    /// Позиция в исходном списке плеера до перемешивания. У добавленных вручную — `usize::MAX`.
    pub(crate) queue_index: usize,
    /// Ревизия и серверная позиция строки, выбранной пользователем.
    pub(super) playlist_slot: Option<Box<PlaylistSlot>>,
    pub id: String,
    pub album_id: Option<String>,
    pub title: String,
    /// «Hardtekk», «Remix» — официальное приложение пишет её серым после названия.
    pub version: String,
    pub artists: String,
    pub artist_list: Vec<Named>,
    pub duration_ms: u64,
    pub cover: Option<String>,
    /// Фото без фона, выпущенное к самому релизу (`cutoutCover` трека); есть не у всех.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub cutout: Option<String>,
    pub explicit: bool,
    pub lyrics: bool,
    /// Популярный трек альбома (`bests`): у оригинала молния в строке.
    pub best: bool,
    pub color: Option<[u8; 3]>,
    /// Для тегов скачанного файла: альбом, год, номер трека.
    pub album_title: String,
    pub year: Option<u32>,
    pub position: Option<u32>,
    /// Пакет волны, из которого пришёл трек: с ним уходит фидбек по этому треку.
    pub batch_id: String,
    /// Оттенок и энергия трека: по ним «Моя волна» на телефоне красит фон.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub mood: Option<Mood>,
    /// `type` трека: music, podcast-episode, audiobook, fairy-tale… Пусто — music.
    pub kind: String,
    /// Первый трек тома в альбоме из нескольких томов: номер диска для заголовка «Диск N».
    pub disk: Option<u32>,
    /// День выхода выпуска (`pubDate`) по местному времени.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub pub_date: Option<chrono::NaiveDate>,
    /// Выпуск подкаста или глава книги (`rememberPosition`): место прослушивания хранит сервер.
    pub remember_position: bool,
    /// Где остановились в прошлый раз (`streamProgress.endPositionSec`), в секундах.
    pub stream_progress: Option<f32>,
}

/// `trackParameters` из ответа API.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub struct Mood {
    pub hue: f32,
    pub energy: f32,
}

impl Track {
    /// Проверить трек фильтром списка; `query` уже в нижнем регистре.
    pub fn matches(&self, query: &str) -> bool {
        query.is_empty() || self.title.to_lowercase().contains(query) || self.artists.to_lowercase().contains(query)
    }

    /// Тот же трек, но не привязанный к строке показанного плейлиста.
    pub fn detached(mut self) -> Self {
        self.playlist_slot = None;
        self
    }

    /// Выпуск подкаста (`isTrackPodcast` оригинала).
    pub fn is_episode(&self) -> bool {
        self.kind == "podcast-episode"
    }

    /// Глава аудиокниги. Сказку (`fairy-tale`) оригинал считает обычным треком: «О треке».
    pub fn is_chapter(&self) -> bool {
        self.kind == "audiobook"
    }

    /// Выпуск подкаста, глава книги или сказка (`isNonMusic` оригинала).
    pub fn is_nonmusic(&self) -> bool {
        matches!(self.kind.as_str(), "podcast-episode" | "audiobook" | "fairy-tale")
    }

    /// "trackId:albumId" — такой формат ждут лайки и фидбек волны.
    pub fn full_id(&self) -> String {
        match &self.album_id {
            Some(a) => format!("{}:{}", self.id, a),
            None => self.id.clone(),
        }
    }

    pub fn cover_url(&self, size: u32) -> Option<String> {
        self.cover.as_deref().map(|c| pic(c, size))
    }

    /// Фото над названием в «Моей волне»: сначала фото релиза, иначе фото главного исполнителя.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn cutout_url(&self) -> Option<String> {
        let main = self.artist_list.first()?;
        let uri = self.cutout.as_deref().or(main.cutout.as_deref())?;
        Some(format!("https://{}", uri.trim_start_matches("https://").replace("%%", "orig")))
    }
}

#[derive(Clone, Debug)]
pub struct Artist {
    pub id: String,
    pub name: String,
    pub cover: Option<String>,
    pub color: Option<[u8; 3]>,
    pub tracks: u64,
    /// Жанры как в ответе: `rusrap`; названия даёт [`super::catalog::genre_names`].
    pub genres: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Album {
    pub id: String,
    pub title: String,
    pub artists: String,
    pub year: Option<u32>,
    pub kind: String,
    pub cover: Option<String>,
    pub likes: u64,
    pub label: String,
    pub label_id: Option<NonZeroU64>,
    pub artist_cover: Option<String>,
    pub artist_list: Vec<Named>,
    /// Вкладка «О подкасте» / «О книге»; у музыки `None`.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub about: Option<Box<AlbumAbout>>,
}

/// Что показывает вкладка «О …» подкаста, книги и сказки (`NonMusicContent` оригинала).
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub struct AlbumAbout {
    /// `description` текстом: в ответе бывают сущности и `<br>`.
    pub description: String,
    /// `contentWarning: explicit` — «Возрастное ограничение: 18+».
    pub explicit: bool,
    /// `durationSec` (у книг) — «Продолжительность».
    pub duration_sec: u64,
    /// Все `labels`: id (у кого есть — ссылка на страницу лейбла) и название.
    pub labels: Vec<(Option<NonZeroU64>, String)>,
}

#[derive(Clone, Debug, Default)]
pub struct Playlist {
    pub uid: String,
    pub kind: String,
    pub title: String,
    pub owner: String,
    pub covers: Vec<String>,
    pub description: String,
    /// "2026-10-11T09:24:09+00:00"
    pub modified: String,
    pub color: Option<[u8; 3]>,
    pub likes: u64,
    /// Логин владельца — им адресуется плейлист в коде для вставки.
    pub login: String,
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub track_count: u64,
    /// Собран Яндексом для пользователя («Премьера», «Мой 2026»): у владельца служебное имя.
    pub generated: bool,
    pub private: bool,
}

impl Playlist {
    pub fn seed(&self) -> String {
        format!("playlist:{}_{}", self.uid, self.kind)
    }
}

#[derive(Clone, Debug)]
pub struct TopArtist {
    pub artist: Artist,
    pub seconds: u64,
    pub position: u32,
    /// same, up, down, new
    pub progress: String,
}

/// Блоки страницы «Коллекция» — те же источники, что у официального приложения.
#[derive(Clone, Debug, Default)]
pub struct Collection {
    pub likes_count: u64,
    pub likes_cover: Option<String>,
    pub likes_preview: Vec<Track>,
    pub top_artists: Arc<[TopArtist]>,
    pub playlist_tabs: Arc<[(String, Vec<Playlist>)]>,
    pub album_tabs: Arc<[(String, Vec<Album>)]>,
    /// «Тайник»: забытые лайки, пустой сервер отдаёт как 204.
    pub stash: Option<Arc<super::landing::LBlock>>,
    pub vibe_rooms: Arc<[VibeRoom]>,
}

/// Комната «Моей волны на двоих».
#[derive(Clone, Debug, PartialEq)]
pub struct VibeRoom {
    pub id: String,
    pub name: String,
    /// Аватары участников по порядку `members`: первый у оригинала справа сверху.
    pub avatars: Vec<Option<String>>,
    pub seeds: Vec<String>,
}

impl VibeRoom {
    /// Станция ротора: сиды комнаты через запятую.
    pub fn station(&self) -> String {
        self.seeds.join(",")
    }
}

/// Комната из `wave/rooms`; без сидов волны (приглашение не принято) — None.
pub fn parse_vibe_room(v: &Value) -> Option<VibeRoom> {
    let seeds: Vec<String> = v.pointer("/wave/seeds")?.as_array()?.iter().filter_map(|x| x.as_str().map(String::from)).collect();
    if seeds.is_empty() {
        return None;
    }
    let members = v.get("members").and_then(|m| m.as_array()).into_iter().flatten();
    Some(VibeRoom {
        id: str_of(v, "id"),
        name: s(v.pointer("/wave/name")).unwrap_or_else(|| str_of(v, "name")),
        avatars: members.map(|m| s(m.pointer("/cover/uri"))).collect(),
        seeds,
    })
}

/// Вайб на колесе «Моей волны».
#[derive(Clone, Debug)]
pub struct WheelItem {
    pub name: String,
    pub description: String,
    pub cover: Option<String>,
    pub round: bool,
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub control_accent: bool,
    pub seeds: Vec<String>,
    /// Цвет обложки: по его оттенку телефонный клиент красит подложку карточки.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub color: Option<[u8; 3]>,
}

impl WheelItem {
    /// Станция ротора для карточки; None — обычная «Моя волна».
    pub fn station(&self) -> Option<String> {
        let seed = self.seeds.first().filter(|s| s.as_str() != WAVE)?;
        Some(match seed.split_once(':') {
            Some(("artist-tracks", id)) => target::artist(id),
            _ => seed.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pin {
    pub title: String,
    pub subtitle: String,
    pub cover: Option<String>,
    pub round: bool,
    /// album:ID, playlist:UID:KIND, artist:ID, station:STATION
    pub target: String,
}

#[derive(Clone, Debug, Default)]
pub struct Search {
    pub tracks: Vec<Track>,
    pub artists: Vec<Artist>,
    pub albums: Vec<Album>,
    pub playlists: Vec<Playlist>,
    pub podcasts: Vec<Album>,
    pub podcast_episodes: Vec<Track>,
}

/// Строка синхронного текста: с какой секунды и до какой (до метки следующей строки).
#[derive(Clone, Debug, PartialEq)]
pub struct SyncLine {
    pub from: f32,
    pub to: Option<f32>,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct Lyrics {
    /// Пустой текст — проигрыш: строка есть, но не видна.
    pub synced: Vec<SyncLine>,
    /// Правообладатель текста («Источник: …»).
    pub source: String,
    pub text: Vec<String>,
    pub writers: String,
}

/// Что окно «О треке» берёт из `full-info`: описание и альбом (подкаст, книга).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackInfo {
    pub short_description: String,
    pub album_id: Option<String>,
    pub album_title: String,
}

/// Откуда брать следующий пакет волны.
pub enum WaveSession {
    New,
    /// Новая «Моя волна» с этими настройками (seeds `setting…`).
    Tuned(Vec<String>),
    Next(String),
    Clone(String),
}

/// Группа настроек «Моей волны»: «По характеру», «Под настроение» или «По языку».
#[derive(Clone, Debug)]
pub struct WaveSettingGroup {
    pub name: String,
    pub options: Vec<WaveSettingOption>,
}

#[derive(Clone, Debug)]
pub struct WaveSettingOption {
    pub name: String,
    pub seed: String,
    pub image: Option<String>,
    /// «Любое»: настройка не задана.
    pub any: bool,
}

pub struct Batch {
    pub tracks: Vec<Track>,
    pub liked: Vec<String>,
    pub batch_id: String,
    /// Сессия ротора, в которой получены треки (пусто — старый API станций).
    pub session: String,
    /// Параметры новой сессии волны. В следующих пакетах не повторяются.
    pub seeds: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Account {
    pub uid: String,
    pub login: String,
    pub has_plus: bool,
}

/// Карточка из блока лендинга: альбом, плейлист, исполнитель, подборка.
#[derive(Clone, Debug, Default)]
pub struct Card {
    pub title: String,
    pub subtitle: String,
    pub year: String,
    pub likes: Option<u64>,
    pub covers: Vec<String>,
    pub round: bool,
    pub explicit: bool,
    /// album:ID, playlist:UID:KIND, artist:ID, tag:ID
    pub target: String,
    /// Тип альбома (`podcast`, `audiobook`, …), у остальных карточек пусто.
    pub kind: String,
    /// Подписи классического интерфейса, когда они другие.
    pub lines: [String; 2],
}

/// Станция радио: `id` — «тип:тег», `parent` — жанр, чей это поджанр.
#[derive(Clone, Debug)]
pub struct RadioStation {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub color: Option<[u8; 3]>,
    pub parent: Option<String>,
}

impl RadioStation {
    pub fn kind(&self) -> &str {
        self.id.split_once(':').map_or("", |(kind, _)| kind)
    }
}

/// Строка чарта: трек, место и движение.
#[derive(Clone, Debug)]
pub struct ChartTrack {
    pub track: Track,
    pub position: u32,
    /// same, up, down, new
    pub progress: String,
}

/// Элемент истории поиска: трек или карточка сущности.
#[derive(Clone, Debug)]
pub enum SearchHistoryEntry {
    Track(Track),
    Card(Card),
}

impl SearchHistoryEntry {
    pub fn track(&self) -> Option<&Track> {
        match self {
            Self::Track(t) => Some(t),
            Self::Card(_) => None,
        }
    }

    pub fn to_card(&self) -> Card {
        match self {
            Self::Track(t) => track_card(t),
            Self::Card(c) => c.clone(),
        }
    }
}

/// Страница поиска до ввода запроса — блоки скелета `Search`.
#[derive(Clone, Debug, Default)]
pub struct SearchLanding {
    pub suggestions: Vec<String>,
    pub mixes: Vec<Card>,
    pub missed: Vec<Card>,
    pub new_playlists: Vec<Card>,
    pub chart: Vec<ChartTrack>,
    pub history: Vec<SearchHistoryEntry>,
}

/// Страница исполнителя — блоки скелета `artist_web`.
#[derive(Clone, Debug, Default)]
pub struct ArtistFull {
    pub id: String,
    pub name: String,
    pub cover: Option<String>,
    pub color: Option<[u8; 3]>,
    pub listeners: Option<u64>,
    pub popular: Vec<Track>,
    pub familiar_tracks: u64,
    pub familiar_albums: u64,
    pub studio: Vec<Card>,
    pub albums: Vec<Card>,
    pub playlists: Vec<Card>,
    pub compilations: Vec<Card>,
    pub similar: Vec<Card>,
    pub release: Option<Card>,
}

/// Участники записи (`tracks/{id}/credits`): пары «роль — имя» в порядке ответа.
pub fn parse_credits(v: &Value) -> Vec<(String, String)> {
    v.get("credits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let title = c.get("title")?.as_str()?.trim();
            let value = c.get("value")?.as_str()?.trim();
            (!title.is_empty() && !value.is_empty()).then(|| (title.to_string(), value.to_string()))
        })
        .collect()
}

/// Текст из HTML описания выпуска: теги убираются, `<br>` и абзацы — переводы строк.
pub fn plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find('>') else {
            out.push_str(&rest[i..]);
            rest = "";
            break;
        };
        let tag = rest[i + 1..i + j].trim_start_matches('/').to_ascii_lowercase();
        let name = tag.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        if matches!(name, "br" | "p" | "div" | "li") && !out.ends_with('\n') && !out.is_empty() {
            out.push('\n');
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    let out = out
        .replace("&nbsp;", "\u{a0}")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&laquo;", "«")
        .replace("&raquo;", "»")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    out.lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim().to_string()
}

pub(super) fn s(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(super) fn str_of(v: &Value, key: &str) -> String {
    s(v.get(key)).unwrap_or_default()
}

pub(super) fn hex_color(v: Option<&Value>) -> Option<[u8; 3]> {
    let h = v?.as_str()?.trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(h, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

fn artists_of(v: &Value) -> Vec<Named> {
    v.get("artists").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(named).collect()).unwrap_or_default()
}

fn named(x: &Value) -> Option<Named> {
    // `decomposed` приходит парами «разделитель, исполнитель»: берётся исполнитель после строки.
    let decomposed = x.get("decomposed").and_then(|d| d.as_array()).map(|d| {
        d.windows(2).filter(|w| w[0].is_string()).filter_map(|w| named(&w[1])).collect()
    });
    Some(Named {
        id: s(x.get("id")).unwrap_or_default(),
        name: x.get("name")?.as_str()?.to_string(),
        cover: x.pointer("/cover/uri").and_then(|u| u.as_str()).map(String::from),
        cutout: x.pointer("/cutoutCover/uri").and_then(|u| u.as_str()).map(String::from),
        various: x.get("various").and_then(|v| v.as_bool()).unwrap_or(false),
        decomposed: decomposed.unwrap_or_default(),
    })
}

fn join_names(a: &[Named]) -> String {
    a.iter().map(|n| n.name.as_str()).collect::<Vec<_>>().join(", ")
}

pub(super) fn playlist_entry_track(item: &Value, mut track: Track, revision: Option<u64>, index: usize) -> Track {
    track.playlist_slot = revision.map(|revision| Box::new(PlaylistSlot { revision, index, album: s(item.get("albumId")) }));
    track
}

pub(super) fn playlist_remove_index(list: &Value, track: &Track) -> Res<usize> {
    let items = list.get("tracks").and_then(Value::as_array).ok_or("нет списка треков")?;
    let Some(slot) = track.playlist_slot.as_ref() else {
        // Трек открыт не из этого плейлиста: убираем первое его вхождение.
        return items
            .iter()
            .position(|item| s(item.get("id")).or_else(|| s(item.pointer("/track/id"))).as_ref() == Some(&track.id))
            .ok_or_else(|| "трека нет в плейлисте".into());
    };
    if list.get("revision").and_then(Value::as_u64) != Some(slot.revision) {
        return Err("Плейлист изменился. Выберите трек ещё раз после обновления".into());
    }
    let item = items.get(slot.index).ok_or("трек уже отсутствует в плейлисте")?;
    let id = s(item.get("id")).or_else(|| s(item.pointer("/track/id")));
    if id.as_ref() != Some(&track.id) || s(item.get("albumId")) != slot.album {
        return Err("Запись плейлиста изменилась. Обновите список".into());
    }
    Ok(slot.index)
}

pub fn parse_track(v: &Value) -> Option<Track> {
    if v.get("available").and_then(|x| x.as_bool()) == Some(false) {
        return None;
    }
    let id = s(v.get("id"))?;
    let title = v.get("title")?.as_str()?.to_string();
    let version = str_of(v, "version");
    let artist_list = artists_of(v);
    let album = v.get("albums").and_then(|a| a.as_array()).and_then(|a| a.first());
    let li = v.get("lyricsInfo");
    let flag = |k: &str| li.and_then(|l| l.get(k)).and_then(|x| x.as_bool()).unwrap_or(false);
    Some(Track {
        queue_index: usize::MAX,
        playlist_slot: None,
        id,
        album_id: album.and_then(|a| s(a.get("id"))),
        title,
        version,
        artists: join_names(&artist_list),
        artist_list,
        duration_ms: v.get("durationMs").and_then(|d| d.as_u64()).unwrap_or(0),
        cover: v.get("coverUri").and_then(|c| c.as_str()).map(String::from),
        cutout: v.pointer("/cutoutCover/uri").and_then(|c| c.as_str()).map(String::from),
        explicit: v.get("contentWarning").and_then(|c| c.as_str()) == Some("explicit")
            || v.get("explicit").and_then(|c| c.as_bool()).unwrap_or(false),
        lyrics: flag("hasAvailableSyncLyrics") || flag("hasAvailableTextLyrics"),
        best: album
            .and_then(|a| a.get("bests"))
            .and_then(Value::as_array)
            .is_some_and(|b| b.iter().any(|x| s(Some(x)) == s(v.get("id")))),
        color: hex_color(v.pointer("/derivedColors/average")),
        album_title: album.map(|a| str_of(a, "title")).unwrap_or_default(),
        year: album.and_then(|a| a.get("year")).and_then(|y| y.as_u64()).map(|y| y as u32),
        position: album.and_then(|a| a.pointer("/trackPosition/index")).and_then(|y| y.as_u64()).map(|y| y as u32),
        batch_id: String::new(),
        mood: mood_of(v),
        kind: str_of(v, "type"),
        disk: None,
        pub_date: v.get("pubDate").and_then(Value::as_str).and_then(local_day),
        remember_position: v.get("rememberPosition").and_then(Value::as_bool).unwrap_or(false),
        stream_progress: v.pointer("/streamProgress/endPositionSec").and_then(Value::as_f64).map(|s| s as f32),
    })
}

/// День по местному времени из даты ISO 8601 с поясом; без времени — как есть.
fn local_day(iso: &str) -> Option<chrono::NaiveDate> {
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(t) => Some(t.with_timezone(&chrono::Local).date_naive()),
        Err(_) => chrono::NaiveDate::parse_from_str(iso.get(..10)?, "%Y-%m-%d").ok(),
    }
}

/// Треки всех томов альбома одним списком с заголовками дисков при нескольких томах.
pub(super) fn album_tracks(v: &Value) -> Vec<Track> {
    let vols: Vec<&Vec<Value>> =
        v.get("volumes").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_array).collect();
    let bests: Vec<String> =
        v.get("bests").and_then(Value::as_array).into_iter().flatten().filter_map(|x| s(Some(x))).collect();
    let mut tracks: Vec<Track> = Vec::new();
    for (k, vol) in vols.iter().enumerate() {
        let start = tracks.len();
        tracks.extend(vol.iter().filter_map(parse_track).map(|mut t| {
            t.best |= bests.contains(&t.id);
            t
        }));
        if vols.len() > 1 {
            if let Some(first) = tracks.get_mut(start) {
                let number = vol.first().and_then(|t| t.pointer("/albums/0/trackPosition/volume")).and_then(Value::as_u64);
                first.disk = Some(number.map_or(k as u32 + 1, |n| n as u32));
            }
        }
    }
    tracks
}

fn mood_of(v: &Value) -> Option<Mood> {
    let p = v.get("trackParameters")?;
    let f = |k: &str| p.get(k).and_then(|x| x.as_f64()).map(|x| x as f32);
    Some(Mood { hue: f("hue")?, energy: f("energy").unwrap_or(0.5) })
}

pub(crate) fn parse_artist(v: &Value) -> Option<Artist> {
    Some(Artist {
        id: s(v.get("id"))?,
        name: v.get("name")?.as_str()?.to_string(),
        cover: v
            .pointer("/cover/uri")
            .or_else(|| v.get("ogImage"))
            .and_then(|u| u.as_str())
            .map(String::from),
        color: hex_color(v.pointer("/derivedColors/average")),
        tracks: v.pointer("/counts/tracks").and_then(|n| n.as_u64()).unwrap_or(0),
        genres: v.get("genres").and_then(Value::as_array).into_iter().flatten().filter_map(|g| g.as_str().map(String::from)).collect(),
    })
}

pub(super) fn radio_list(v: &Value) -> Vec<RadioStation> {
    let id = |v: &Value| Some(format!("{}:{}", v.get("type")?.as_str()?, v.get("tag")?.as_str()?));
    let station = |it: &Value| {
        let st = it.get("station")?;
        Some(RadioStation {
            id: id(st.get("id")?)?,
            name: str_of(st, "name"),
            icon: st.pointer("/icon/imageUrl").and_then(|u| u.as_str()).map(String::from),
            color: hex_color(st.pointer("/icon/backgroundColor")),
            parent: st.get("parentId").and_then(id),
        })
    };
    v.as_array().into_iter().flatten().filter_map(station).collect()
}

pub(super) fn parse_album(v: &Value) -> Option<Album> {
    let artist_list = artists_of(v);
    Some(Album {
        id: s(v.get("id"))?,
        title: v.get("title")?.as_str()?.to_string(),
        artists: join_names(&artist_list),
        artist_list,
        year: v
            .get("year")
            .and_then(|y| y.as_u64())
            .and_then(|y| u32::try_from(y).ok())
            .or_else(|| v.get("releaseDate").and_then(|d| d.as_str()).and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())),
        kind: s(v.get("type")).or_else(|| s(v.get("albumType"))).unwrap_or_default(),
        cover: v
            .get("coverUri")
            .or_else(|| v.pointer("/cover/uri"))
            .and_then(|c| c.as_str())
            .map(String::from),
        likes: v.get("likesCount").and_then(|c| c.as_u64()).unwrap_or(0),
        label: v.pointer("/labels/0/name").and_then(|l| l.as_str()).unwrap_or("").to_string(),
        label_id: v.pointer("/labels/0/id").and_then(label_id),
        artist_cover: v.pointer("/artists/0/cover/uri").and_then(|u| u.as_str()).map(String::from),
        about: matches!(str_of(v, "type").as_str(), "podcast" | "audiobook" | "fairy-tale").then(|| {
            Box::new(AlbumAbout {
                description: plain_text(&str_of(v, "description")),
                explicit: str_of(v, "contentWarning") == "explicit",
                duration_sec: v.get("durationSec").and_then(Value::as_u64).unwrap_or(0),
                labels: v
                    .get("labels")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|l| match l.as_str() {
                        Some(name) => Some((None, name.to_string())),
                        None => Some((l.get("id").and_then(label_id), l.get("name")?.as_str()?.to_string())),
                    })
                    .collect(),
            })
        }),
    })
}

fn label_id(id: &Value) -> Option<NonZeroU64> {
    match id.as_str() {
        Some(id) => id.parse().ok(),
        None => id.as_u64().and_then(NonZeroU64::new),
    }
}

pub(super) fn parse_playlist(v: &Value) -> Option<Playlist> {
    let cover = v.get("cover");
    let mut covers: Vec<String> = Vec::new();
    if let Some(c) = cover {
        if let Some(u) = c.get("uri").and_then(|u| u.as_str()) {
            covers.push(u.to_string());
        } else if let Some(items) = c.get("itemsUri").and_then(|i| i.as_array()) {
            covers.extend(items.iter().filter_map(|i| i.as_str()).take(4).map(String::from));
        }
    }
    if covers.is_empty() {
        if let Some(og) = v.get("ogImage").and_then(|o| o.as_str()) {
            covers.push(og.to_string());
        }
    }
    let owner = v.get("owner");
    Some(Playlist {
        uid: s(v.get("uid")).or_else(|| s(owner?.get("uid")))?,
        kind: s(v.get("kind"))?,
        title: str_of(v, "title"),
        owner: owner
            .map(|o| str_of(o, "name"))
            .filter(|n| !n.is_empty())
            .or_else(|| owner.map(|o| str_of(o, "login")))
            .unwrap_or_default(),
        covers,
        description: str_of(v, "description"),
        modified: str_of(v, "modified"),
        color: hex_color(v.pointer("/derivedColors/average")),
        likes: v.get("likesCount").and_then(|c| c.as_u64()).unwrap_or(0),
        login: owner.map(|o| str_of(o, "login")).unwrap_or_default(),
        track_count: v.get("trackCount").and_then(|c| c.as_u64()).unwrap_or(0),
        generated: v.get("generatedPlaylistType").is_some_and(|t| !t.is_null())
            || owner.is_some_and(|o| str_of(o, "login").starts_with("yamusic-")),
        private: v.get("visibility").and_then(|x| x.as_str()) == Some("private"),
    })
}

pub(super) fn parse_batch(v: &Value, session: String) -> Res<Batch> {
    let batch_id = str_of(v, "batchId");
    let mut tracks = Vec::new();
    let mut liked = Vec::new();
    for it in v.get("sequence").and_then(|s| s.as_array()).into_iter().flatten() {
        if let Some(mut t) = it.get("track").and_then(parse_track) {
            t.batch_id = batch_id.clone();
            if it.get("liked").and_then(|x| x.as_bool()) == Some(true) {
                liked.push(t.id.clone());
            }
            tracks.push(t);
        }
    }
    if tracks.is_empty() {
        return Err("волна вернула пустой список".into());
    }
    Ok(Batch { tracks, liked, batch_id, session, seeds: Vec::new() })
}

/// Карточка альбома в сетке: под названием исполнители и «2026 · Сингл».
pub fn album_card(a: &Album) -> Card {
    let year = a.year.map(|y| y.to_string()).unwrap_or_default();
    let kind = album_kind_word(&a.kind);
    Card {
        title: a.title.clone(),
        subtitle: a.artists.clone(),
        year: match (year.is_empty(), kind) {
            (_, "Альбом") => year,
            (true, k) => k.to_string(),
            (false, k) => format!("{year} · {k}"),
        },
        likes: None,
        covers: a.cover.iter().cloned().collect(),
        round: false,
        explicit: false,
        target: target::album(&a.id),
        kind: a.kind.clone(),
        lines: Default::default(),
    }
}

fn track_count(n: u64) -> String {
    if n > 0 { crate::fmt::tracks_word(n) } else { String::new() }
}

pub fn playlist_card(p: &Playlist) -> Card {
    Card {
        title: p.title.clone(),
        subtitle: String::new(),
        year: String::new(),
        likes: None,
        covers: p.covers.clone(),
        round: false,
        explicit: false,
        target: target::playlist(&p.uid, &p.kind),
        kind: String::new(),
        lines: [p.description.clone(), track_count(p.track_count)],
    }
}

pub fn artist_card(a: &Artist) -> Card {
    Card {
        title: a.name.clone(),
        subtitle: String::new(),
        year: String::new(),
        likes: None,
        covers: a.cover.iter().cloned().collect(),
        round: true,
        explicit: false,
        target: target::artist(&a.id),
        kind: String::new(),
        lines: [track_count(a.tracks), super::catalog::genre_names(&a.genres)],
    }
}

/// Блок «Новый релиз» исполнителя: `{ release: { album, artists, releaseDate } }`.
pub(super) fn release_card(v: &Value) -> Option<Card> {
    let rel = v.get("release")?;
    let al = merged(rel, "album")?;
    let a = parse_album(&al)?;
    let meta: Vec<String> = [crate::fmt::release_date(&str_of(rel, "releaseDate")), album_kind_word(&a.kind).to_string()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
    Some(Card {
        title: a.title.clone(),
        subtitle: a.artists.clone(),
        year: meta.join(" · "),
        likes: None,
        covers: a.cover.iter().cloned().collect(),
        round: false,
        explicit: false,
        target: target::album(&a.id),
        kind: a.kind.clone(),
        lines: Default::default(),
    })
}

pub fn album_kind_word(kind: &str) -> &'static str {
    match kind {
        "single" => "Сингл",
        "compilation" => "Сборник",
        "podcast" => "Подкаст",
        "audiobook" => "Аудиокнига",
        _ => "Альбом",
    }
}

pub(super) fn parse_pin(v: &Value) -> Option<Pin> {
    let d = v.get("data")?;
    let cover = |p: &str| d.pointer(p).and_then(|u| u.as_str()).map(String::from);
    Some(match v.get("type")?.as_str()? {
        "album_item" => Pin {
            title: str_of(d, "title"),
            subtitle: album_kind_word(&str_of(d, "albumType")).into(),
            cover: cover("/cover/uri"),
            round: false,
            target: target::album(s(d.get("id"))?),
        },
        "playlist_item" => Pin {
            title: str_of(d, "title"),
            subtitle: "Плейлист".into(),
            cover: cover("/cover/uri"),
            round: false,
            target: target::playlist(s(d.get("uid"))?, s(d.get("kind"))?),
        },
        "artist_item" => Pin {
            title: str_of(d, "name"),
            subtitle: "Артист".into(),
            cover: cover("/cover/uri"),
            round: true,
            target: target::artist(s(d.get("id"))?),
        },
        "wave_item" => Pin {
            title: str_of(d, "title"),
            subtitle: str_of(d, "header"),
            cover: cover("/agent/cover/uri").or_else(|| cover("/backgroundImageUrl")),
            round: true,
            target: format!("station:{}", str_of(d, "stationId")),
        },
        other => {
            crate::config::log(format!("закреп неизвестного типа {other}"));
            return None;
        }
    })
}

/// В блоках лендинга исполнители и дата релиза лежат рядом с сущностью, а не внутри неё.
pub(super) fn merged(data: &Value, key: &str) -> Option<Value> {
    let mut v = data.get(key)?.clone();
    if let Some(obj) = v.as_object_mut() {
        for k in ["artists", "releaseDate", "likesCount", "trackCount"] {
            if !obj.contains_key(k) {
                if let Some(x) = data.get(k) {
                    obj.insert(k.to_string(), x.clone());
                }
            }
        }
    }
    Some(v)
}

fn track_card(t: &Track) -> Card {
    Card {
        title: t.title.clone(),
        subtitle: t.artists.clone(),
        year: String::new(),
        likes: None,
        covers: t.cover.iter().cloned().collect(),
        round: false,
        explicit: t.explicit,
        target: match &t.album_id {
            Some(a) => format!("track:{}:{a}", t.id),
            None => format!("track:{}", t.id),
        },
        kind: String::new(),
        lines: Default::default(),
    }
}

pub fn parse_card(it: &Value) -> Option<Card> {
    let d = it.get("data")?;
    let explicit = |v: &Value| v.get("contentWarning").and_then(|c| c.as_str()) == Some("explicit");
    Some(match it.get("type")?.as_str()? {
        "album_item" | "non_music_album_item" => {
            let v = merged(d, "album")?;
            let a = parse_album(&v)?;
            Card {
                title: a.title.clone(),
                subtitle: a.artists.clone(),
                year: a.year.map(|y| y.to_string()).unwrap_or_default(),
                likes: None,
                covers: a.cover.iter().cloned().collect(),
                round: false,
                explicit: explicit(&v),
                target: target::album(&a.id),
                kind: a.kind.clone(),
                lines: Default::default(),
            }
        }
        "liked_playlist_item" | "playlist_item" => {
            let v = merged(d, "playlist")?;
            let p = parse_playlist(&v)?;
            Card {
                title: p.title.clone(),
                subtitle: String::new(),
                year: String::new(),
                likes: d.get("likesCount").and_then(|x| x.as_u64()),
                covers: p.covers.clone(),
                round: false,
                explicit: false,
                target: target::playlist(&p.uid, &p.kind),
                kind: String::new(),
                lines: Default::default(),
            }
        }
        "artist_item" => {
            let a = parse_artist(d.get("artist")?)?;
            Card {
                title: a.name.clone(),
                subtitle: String::new(),
                year: String::new(),
                likes: None,
                covers: a.cover.iter().cloned().collect(),
                round: true,
                explicit: false,
                target: target::artist(&a.id),
                kind: String::new(),
                lines: Default::default(),
            }
        }
        "track_item" => track_card(&parse_track(d.get("track")?)?),
        "mix_card_item" => Card {
            title: str_of(d, "title"),
            subtitle: String::new(),
            year: String::new(),
            likes: None,
            covers: d
                .get("covers")
                .and_then(|c| c.as_array())
                .map(|a| a.iter().filter_map(|c| c.get("uri")?.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            round: false,
            explicit: false,
            target: d.pointer("/action/weblink").and_then(|w| w.as_str()).map(super::landing::web_target).unwrap_or_default(),
            kind: String::new(),
            lines: Default::default(),
        },
        _ => return None,
    })
}

pub(super) fn cards(v: &Value) -> Vec<Card> {
    v.get("items").and_then(|i| i.as_array()).map(|a| a.iter().filter_map(parse_card).collect()).unwrap_or_default()
}

pub(super) fn search_history(v: &Value) -> Vec<SearchHistoryEntry> {
    v.get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|it| {
            if it.get("type").and_then(Value::as_str) == Some("track_item") {
                let track = merged(it.get("data")?, "track")?;
                parse_track(&track).map(SearchHistoryEntry::Track)
            } else {
                parse_card(it).map(SearchHistoryEntry::Card)
            }
        })
        .collect()
}

pub(super) fn tabs<T>(v: &Value, key: &str, f: fn(&Value) -> Option<T>) -> Vec<(String, Vec<T>)> {
    v.get("tabs")
        .and_then(|t| t.as_array())
        .map(|tabs| {
            tabs.iter()
                .map(|t| {
                    let items = t
                        .get("items")
                        .and_then(|i| i.as_array())
                        .map(|a| a.iter().filter_map(|i| f(&merged(i.get("data")?, key)?)).collect())
                        .unwrap_or_default();
                    (str_of(t, "title"), items)
                })
                .filter(|(_, items): &(String, Vec<T>)| !items.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_top_artist(v: &Value) -> Option<TopArtist> {
    Some(TopArtist {
        artist: parse_artist(v.get("artist")?)?,
        seconds: v.get("listenTimeSeconds").and_then(|x| x.as_u64()).unwrap_or(0),
        position: v.pointer("/top/position").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        progress: v.pointer("/top/progress").and_then(|x| x.as_str()).unwrap_or("same").to_string(),
    })
}

pub(super) fn results<T>(v: &Value, key: &str, f: fn(&Value) -> Option<T>) -> Vec<T> {
    v.pointer(&format!("/{key}/results"))
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(f).collect())
        .unwrap_or_default()
}

/// LRC как у оригинала: берётся первая метка строки, конец строки — метка следующей.
pub(super) fn parse_lrc(text: &str) -> Vec<SyncLine> {
    fn stamp(line: &str) -> Option<(f32, &str)> {
        let rest = line.trim_start().strip_prefix('[')?;
        let end = rest.find(']')?;
        let (m, sec) = rest[..end].split_once(':')?;
        let m: f32 = if m.is_empty() { 0.0 } else { m.parse().ok()? };
        let sec: f32 = if sec.is_empty() { 0.0 } else { sec.parse().ok()? };
        Some((m * 60.0 + sec, &rest[end + 1..]))
    }
    let tagged: Vec<(f32, &str)> = text.lines().filter_map(stamp).collect();
    let mut out = Vec::new();
    for (i, (from, rest)) in tagged.iter().enumerate() {
        if rest.is_empty() {
            continue;
        }
        out.push(SyncLine { from: *from, to: tagged.get(i + 1).map(|n| n.0), text: rest.trim().to_string() });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn removal_uses_unfiltered_server_order() {
        let track = parse_track(&json!({"id": 7, "title": "A"})).unwrap();
        let list = json!({"revision":12,"tracks":[{"id":1,"available":false},{"id":7,"albumId":3},{"id":7,"albumId":3}]});
        let selected = playlist_entry_track(&list["tracks"][2], track.clone(), Some(12), 2);
        assert_eq!(playlist_remove_index(&list, &selected), Ok(2));
        let mut changed = list.clone();
        changed["revision"] = json!(13);
        assert!(playlist_remove_index(&changed, &selected).is_err());
        assert_eq!(playlist_remove_index(&list, &track), Ok(1));
    }

    #[test]
    fn album_label_link_requires_a_numeric_id() {
        let mut data = json!({
            "id": 1, "title": "Album", "labels": [{"id": 12, "name": "Label"}]
        });
        for (id, expected) in [
            (json!(12), Some(12)),
            (json!("12"), Some(12)),
            (Value::Null, None),
            (json!(0), None),
            (json!("12/other"), None),
        ] {
            data["labels"][0]["id"] = id;
            let album = parse_album(&data).unwrap();
            assert_eq!(album.label, "Label");
            assert_eq!(album.label_id.map(NonZeroU64::get), expected);
        }
    }

    #[test]
    fn lrc() {
        let l = parse_lrc("[00:04.64] Uh, check\n[00:05.99] \n[01:15.26] Are you listening?\n[01:20.00]");
        assert_eq!(l.len(), 3);
        assert!((l[2].from - 75.26).abs() < 0.01);
        assert_eq!(l[2].to, Some(80.0));
        assert_eq!(l[0].to, Some(5.99));
        assert_eq!(l[1].text, "");
    }

    #[test]
    fn decomposed_artist() {
        let t = parse_track(&json!({"id": 1, "title": "A", "artists": [
            {"id": 3, "name": "A & B", "decomposed": [{"id": 9, "name": "без разделителя"}, " & ", {"id": 4, "name": "B"}, ", "]},
            {"id": 5, "name": "C"}
        ]}))
        .unwrap();
        assert_eq!(t.artists, "A & B, C");
        let parts: Vec<&str> = t.artist_list[0].decomposed.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(parts, ["B"]);
        assert!(t.artist_list[1].decomposed.is_empty());
    }

    #[test]
    fn pic_size() {
        assert_eq!(pic("avatars.yandex.net/a/%%", 200), "https://avatars.yandex.net/a/200x200");
        let promo = "avatars.yandex.net/get-music-feed-promotion/1/a-landing.image/%%";
        assert_eq!(pic(promo, 356), "https://avatars.yandex.net/get-music-feed-promotion/1/a-landing.image/400x400");
        assert_eq!(pic(promo, 445), "https://avatars.yandex.net/get-music-feed-promotion/1/a-landing.image/800x800");
        assert_eq!(pic_wide(promo), "https://avatars.yandex.net/get-music-feed-promotion/1/a-landing.image/m1000x1000");
    }

    #[test]
    fn credits_and_html() {
        let v = json!({"credits": [
            {"title": "Исполнитель", "value": "почтисчастье"},
            {"title": "Автор музыки", "value": ""},
            {"title": "Лейбл", "value": "Свет и Тени"}]});
        assert_eq!(
            parse_credits(&v),
            vec![("Исполнитель".to_string(), "почтисчастье".to_string()), ("Лейбл".to_string(), "Свет и Тени".to_string())]
        );
        assert!(parse_credits(&json!({})).is_empty());
        assert_eq!(
            plain_text("<p>Гость &laquo;А&raquo;</p><p>Ведущие: <b>Б</b> &amp; В<br/>Слушайте</p>"),
            "Гость «А»\nВедущие: Б & В\nСлушайте"
        );
        assert_eq!(plain_text("просто текст"), "просто текст");
    }

    #[test]
    fn album_disks() {
        let disks = |v: Value| album_tracks(&v).iter().map(|t| t.disk).collect::<Vec<_>>();
        let t = |id: u32, vol: u32| json!({"id": id, "title": "t", "albums": [{"id": 1, "trackPosition": {"volume": vol, "index": 1}}]});
        // Один том — без заголовков.
        assert_eq!(disks(json!({"volumes": [[t(1, 1), t(2, 1)]]})), vec![None, None]);
        assert_eq!(disks(json!({"volumes": [[t(1, 1), t(2, 1)], [t(3, 2)], [t(4, 3), t(5, 3)]]})), vec![Some(1), None, Some(2), Some(3), None]);
        // Сезоны подкаста идут с последнего: номер берётся из `trackPosition.volume`.
        assert_eq!(disks(json!({"volumes": [[t(1, 3)], [t(2, 2), t(3, 2)], [t(4, 1)]]})), vec![Some(3), Some(2), None, Some(1)]);
        // Без `trackPosition` — номер тома по порядку; пустой том заголовка не получает.
        let bare = |id: u32| json!({"id": id, "title": "t"});
        assert_eq!(disks(json!({"volumes": [[bare(1)], [], [bare(2)]]})), vec![Some(1), Some(3)]);
    }

    #[test]
    fn track_kind() {
        let t = |kind: &str| parse_track(&json!({"id": 1, "title": "A", "type": kind})).unwrap();
        assert!(t("podcast-episode").is_episode());
        assert!(t("audiobook").is_chapter() && !t("audiobook").is_episode());
        // Сказка у оригинала — «О треке», не «О главе».
        assert!(!t("fairy-tale").is_chapter() && !t("fairy-tale").is_episode());
        assert!(!t("music").is_episode() && !t("music").is_chapter());
        let plain = parse_track(&json!({"id": 1, "title": "A"})).unwrap();
        assert!(!plain.is_episode() && !plain.is_chapter());
        assert!(t("podcast-episode").is_nonmusic() && t("fairy-tale").is_nonmusic() && !plain.is_nonmusic());
        let ep = parse_track(&json!({"id": 1, "title": "A", "rememberPosition": true, "streamProgress": {"endPositionSec": 754, "everFinished": false}}))
            .unwrap();
        assert_eq!((ep.remember_position, ep.stream_progress, plain.remember_position, plain.stream_progress), (true, Some(754.0), false, None));
    }

    #[test]
    fn podcast_about_and_dates() {
        let a = parse_album(&json!({"id": 1, "title": "P", "type": "podcast", "description": "Раз&laquo;два&raquo;<br>три",
            "contentWarning": "explicit", "labels": [{"id": 7, "name": "L"}, "Без id"]}))
        .unwrap();
        let about = a.about.unwrap();
        assert_eq!(about.description, "Раз«два»\nтри");
        assert!(about.explicit);
        assert_eq!(about.labels, vec![(NonZeroU64::new(7), "L".to_string()), (None, "Без id".to_string())]);
        assert!(parse_album(&json!({"id": 1, "title": "A", "type": "album"})).unwrap().about.is_none());
        let day = |d: &str| parse_track(&json!({"id": 1, "title": "A", "pubDate": d})).unwrap().pub_date;
        assert_eq!(day("2026-11-24"), chrono::NaiveDate::from_ymd_opt(2026, 11, 24));
        // С поясом — день по местному времени, как `new Date(pubDate)` у оригинала.
        let local = chrono::DateTime::parse_from_rfc3339("2026-11-24T12:00:00+00:00").unwrap().with_timezone(&chrono::Local).date_naive();
        assert_eq!(day("2026-11-24T12:00:00+00:00"), Some(local));
        assert_eq!(day("вчера"), None);
    }

    #[test]
    fn cutout_like_vibe_page() {
        let artist = json!({"id": 2, "name": "B", "cutoutCover": {"uri": "avatars.yandex.net/artist/%%"}});
        // Сначала фото релиза, иначе фото главного исполнителя; размер orig.
        let release = parse_track(&json!({"id": 1, "title": "A", "artists": [artist], "cutoutCover": {"uri": "avatars.yandex.net/release/%%"}})).unwrap();
        assert_eq!(release.cutout_url().as_deref(), Some("https://avatars.yandex.net/release/orig"));
        let own = parse_track(&json!({"id": 1, "title": "A", "artists": [artist]})).unwrap();
        assert_eq!(own.cutout_url().as_deref(), Some("https://avatars.yandex.net/artist/orig"));
        // Без главного исполнителя фото нет.
        let none = parse_track(&json!({"id": 1, "title": "A", "cutoutCover": {"uri": "avatars.yandex.net/release/%%"}})).unwrap();
        assert_eq!(none.cutout_url(), None);
    }

    #[test]
    fn vibe_room_plays_both_seeds() {
        let draft = json!({"id": "r1", "members": [{"cover": {"uri": "a/%%"}}], "status": "DRAFT"});
        assert_eq!(parse_vibe_room(&draft), None);
        let room = parse_vibe_room(&json!({
            "id": "r2",
            "members": [{"cover": {"uri": "a/%%"}}, {"name": "B"}],
            "wave": {"name": "A x B", "seeds": ["multivibe:x", "multivibe:y"]},
        }))
        .unwrap();
        assert_eq!(room.name, "A x B");
        assert_eq!(room.avatars, vec![Some("a/%%".to_string()), None]);
        assert_eq!(room.station(), "multivibe:x,multivibe:y");
    }

    #[test]
    fn parse_playlist_reads_visibility() {
        let priv_pl = parse_playlist(&json!({"uid": 10, "kind": 3, "title": "Мне нравится", "visibility": "private"})).unwrap();
        assert!(priv_pl.private);
        let pub_pl = parse_playlist(&json!({"uid": 10, "kind": 5, "title": "Рок", "visibility": "public"})).unwrap();
        assert!(!pub_pl.private);
        let def_pl = parse_playlist(&json!({"uid": 10, "kind": 6, "title": "По умолчанию"})).unwrap();
        assert!(!def_pl.private);
    }

    #[test]
    fn search_history_keeps_tracks_and_entities() {
        let v = json!({
            "items": [
                {"type": "track_item", "data": {"track": {"id": 42, "title": "Pray For Me", "version": "Remix", "durationMs": 211000, "contentWarning": "explicit", "artists": [{"id": 7, "name": "The Weeknd"}], "albums": [{"id": 9}]}}},
                {"type": "artist_item", "data": {"artist": {"id": 7, "name": "The Weeknd"}}},
                {"type": "non_music_album_item", "data": {"album": {"id": 15, "title": "Подкаст", "type": "podcast"}}}
            ]
        });
        let items = search_history(&v);
        assert_eq!(items.len(), 3);
        let t = items[0].track().expect("track");
        assert_eq!((t.id.as_str(), t.version.as_str(), t.duration_ms, t.explicit), ("42", "Remix", 211000, true));
        assert_eq!(items[0].to_card().target, "track:42:9");
        assert_eq!(items[1].to_card().target, "artist:7");
        assert!(items[1].to_card().round);
        assert_eq!(items[2].to_card().target, "album:15");
        assert_eq!(items[2].to_card().kind, "podcast");
    }
}
