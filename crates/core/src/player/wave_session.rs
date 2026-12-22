//! Сессия «Моей волны», учёт прослушиваний (`/plays`), фидбек ротору и синхронизация Ynison.

use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::time::Instant;

use crate::api::{Api, Res, Track, WaveSession, WAVE};
use crate::config::log;

use super::queue::QueueState;
use super::{Job, ListKind, Repeat, Source};
use crate::api::ynison::{Now, Playable, Playback, Playing};

/// Сколько живёт сессия волны без прослушивания: оригинал начинает новую через 9 часов.
const WAVE_SESSION_TTL: u64 = 9 * 3600;

/// `from` «Моей волны» у оригинала, когда её запускают с главной.
const WAVE_FROM: &str = "desktop-wave_landing_screen-my_wave-radio-default";

struct WaveState {
    uid: String,
    session: String,
    /// Последний трек волны: с ним сессия клонируется после перезапуска.
    last: String,
    at: u64,
}

fn load_wave_state() -> Option<WaveState> {
    let text = std::fs::read_to_string(crate::config::dir().join("wave.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let str_at = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
    Some(WaveState {
        uid: str_at("uid"),
        session: str_at("session"),
        last: str_at("last"),
        at: v.get("at").and_then(|x| x.as_u64()).unwrap_or(0),
    })
}

/// Где звучит трек — для `/plays`, в тех же полях, что у оригинала.
#[derive(Clone)]
pub(super) struct PlayContext {
    pub from: String,
    pub context: &'static str,
    pub item: Option<String>,
    pub playlist: Option<String>,
    /// Сессия волны; пустая у списков.
    pub session: String,
}

/// Одно прослушивание трека: сколько его реально слушали, была ли пауза и перемотка.
pub(super) struct Listen {
    pub track: Track,
    pub ctx: PlayContext,
    pub play_id: String,
    pub add_time: String,
    pub start: String,
    pub played: f64,
    pub since: Option<Instant>,
    pub pause: bool,
    pub seek: bool,
    pub repeated: bool,
    /// Промежуточный `/plays` уже ушёл.
    pub reported: bool,
}

impl Listen {
    pub fn played(&self) -> f64 {
        self.played + self.since.map(|s| s.elapsed().as_secs_f64()).unwrap_or(0.0)
    }

    pub fn stop(&mut self) {
        if let Some(s) = self.since.take() {
            self.played += s.elapsed().as_secs_f64();
        }
    }

    pub fn go(&mut self) {
        self.since.get_or_insert_with(Instant::now);
    }
}

/// Случайные 128 бит без отдельной зависимости: sha256 от времени, счётчика и pid.
fn random_u128() -> u128 {
    use sha2::{Digest, Sha256};
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let h = Sha256::digest(format!("{t}:{n}:{}", std::process::id()));
    u128::from_le_bytes(h[..16].try_into().unwrap())
}

/// uuid v4, как `playId` у оригинала.
fn uuid4() -> String {
    let mut b = random_u128().to_be_bytes();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// После стольких секунд прослушивания оригинал шлёт промежуточный `/plays`.
const PARTIAL_AFTER: f64 = 30.1;

fn send_play(api: Api, uid: &str, bg: &Sender<Job>, play: serde_json::Value, sent: impl FnOnce() + Send + 'static) {
    let uid = uid.to_string();
    let _ = bg.send(Box::new(move || match api.plays(&uid, &play) {
        Ok(()) => sent(),
        Err(e) => log(format!("plays: {e}")),
    }));
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Что последним играло в любом клиенте, уже с треками из API.
pub(super) struct Resume {
    pub source: Source,
    pub tracks: Vec<Track>,
    pub index: usize,
    pub position: f32,
    pub repeat: Repeat,
    pub order: Option<Vec<usize>>,
}

pub(super) fn fetch_resume(api: &Api) -> Res<Option<Resume>> {
    let p = crate::api::ynison::playing(api.token(), &crate::api::ynison::device_id())?;
    resolve_playing(api, p)
}

pub(super) fn resolve_playing(api: &Api, p: Playing) -> Res<Option<Resume>> {
    let Some(current) = p.track_id() else { return Ok(None) };
    // Волна дальше подберёт треки сама, из её очереди нужен только текущий.
    let (ids, selected) = if p.entity_type == "RADIO" {
        (&p.track_ids[p.index..=p.index], 0)
    } else {
        (p.track_ids.as_slice(), p.index)
    };
    let by_id: HashMap<_, _> = api.tracks(ids)?.into_iter().map(|t| (t.id.clone(), t)).collect();
    let Some(track) = by_id.get(current) else { return Ok(None) };
    // API может пропустить недоступные треки. Считаем позиции до выбранного вхождения.
    let index = ids[..selected].iter().filter(|id| by_id.contains_key(*id)).count();
    let tracks: Vec<_> = ids.iter().filter_map(|id| by_id.get(id).cloned()).collect();
    let order = p.shuffle_indices.filter(|o| o.len() == tracks.len() && p.entity_type != "RADIO");
    let artist = |id: &str| track.artist_list.iter().find(|a| a.id == id).map(|a| a.name.clone()).unwrap_or_default();
    let album = |id: &str| if track.album_id.as_deref() == Some(id) { track.album_title.clone() } else { String::new() };
    let entity = p.entity_id;
    let source = match p.entity_type.as_str() {
        "RADIO" if entity == WAVE => Source::Wave,
        "RADIO" => {
            let (kind, id) = entity.split_once(':').unwrap_or((entity.as_str(), ""));
            let (header, title) = match kind {
                "artist" => ("Моя волна по исполнителю", artist(id)),
                "album" => ("Моя волна по альбому", album(id)),
                "track" if id == track.id => ("Моя волна по треку", track.title.clone()),
                "track" => ("Моя волна по треку", String::new()),
                "playlist" => ("Моя волна по плейлисту", String::new()),
                _ => ("Моя волна", String::new()),
            };
            let (header, title) = match title.is_empty().then(|| api.wave_title(&entity)).flatten() {
                Some((desc, name)) => (if desc.is_empty() { header.to_string() } else { desc }, name),
                None => (header.to_string(), title),
            };
            Source::Seed { station: entity.clone(), header, title }
        }
        "PLAYLIST" => Source::List { kind: ListKind::Playlist, title: String::new(), id: entity },
        "ALBUM" => Source::List { kind: ListKind::Album, title: album(&entity), id: entity },
        "ARTIST" => Source::List { kind: ListKind::Artist, title: artist(&entity), id: entity },
        _ => Source::List { kind: ListKind::Tracks, id: String::new(), title: String::new() },
    };
    Ok(Some(Resume { source, tracks, index, repeat: p.repeat, order, position: p.progress_ms as f32 / 1000.0 }))
}

#[derive(Default)]
pub(super) struct WaveTracker {
    pub seeds: Vec<String>,
    pub batch_id: String,
    /// Сессия ротора текущей волны; radioStarted уходит в неё, когда она появится.
    pub session: String,
    pub radio_started_pending: bool,
    /// Пропуски и дослушанные треки, которые уйдут со следующим запросом треков волны.
    pub deferred: Vec<serde_json::Value>,
    /// Станция, для которой уже проверена сохранённая сессия «Моей волны».
    pub played_station: String,
    /// Сессия «Моей волны» с прошлого запуска уже подхвачена (или не нашлась).
    pub wave_restored: bool,
    /// Сессия с прошлого запуска: первый пакет берётся её клоном.
    pub clone_pending: bool,
    /// Последний трек волны с прошлого запуска — queue для клона.
    pub restore_last: Option<String>,
    /// Настройки, с которыми начать следующую сессию «Моей волны».
    pub tune: Option<Vec<String>>,
    /// Текущее прослушивание для `/plays`.
    pub listen: Option<Listen>,
    pub fetching: bool,
    pub batch_gen: u64,
    pub retry_at: Option<Instant>,
}

/// Параметры отправки фидбека волне.
pub(super) struct Feedback<'a> {
    pub kind: &'static str,
    pub track: Option<&'a Track>,
    pub played: Option<f64>,
    pub defer: bool,
}

impl WaveTracker {
    pub fn rotor_from(source: &Source) -> String {
        match source {
            Source::Seed { station, .. } => format!("desktop-radio-{}-default", station.replace(':', "-")),
            _ => WAVE_FROM.to_string(),
        }
    }

    pub fn play_context(&self, source: &Source, uid: &str) -> PlayContext {
        let radio = |from: String, item: &str| PlayContext {
            from,
            context: "radio",
            item: Some(item.to_string()),
            playlist: None,
            session: self.session.clone(),
        };
        let list = |from: &str, context: &'static str, item: Option<String>, playlist: Option<String>| PlayContext {
            from: from.to_string(),
            context,
            item,
            playlist,
            session: String::new(),
        };
        match source {
            Source::Wave => radio(WAVE_FROM.to_string(), WAVE),
            Source::Seed { station, .. } => radio(Self::rotor_from(source), station),
            Source::List { kind, id, .. } => match kind {
                ListKind::Album => list("desktop-album-album-default", "album", Some(id.clone()), None),
                ListKind::Artist => list("desktop-artist-artist-default", "artist", Some(id.clone()), None),
                ListKind::Playlist => list("desktop-playlist-playlist-default", "playlist", Some(id.clone()), Some(id.clone())),
                ListKind::Likes => {
                    let likes = format!("{uid}:3");
                    list("desktop-playlist-playlist-default", "playlist", Some(likes.clone()), Some(likes))
                }
                ListKind::Tracks if id == "search" => list("desktop-search-search-default", "search", None, None),
                ListKind::Tracks => list("desktop-other-other-default", "other", None, None),
            },
        }
    }

    pub fn send_feedback(&mut self, source: &Source, api: Option<Api>, bg: &Sender<Job>, fb: Feedback<'_>) {
        let Some(station) = source.station().map(String::from) else { return };
        let Some(api) = api else { return };
        let (kind, played) = (fb.kind, fb.played);
        if self.session.is_empty() && kind == "radioStarted" {
            self.radio_started_pending = true;
            return;
        }
        // Фидбек идёт с пакетом самого трека: следующий пакет часто приходит, пока доигрывает прошлый.
        let batch = fb
            .track
            .map(|t| t.batch_id.clone())
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| self.batch_id.clone());
        let length = fb
            .track
            .filter(|t| kind == "trackFinished" && t.duration_ms > 0)
            .map(|t| t.duration_ms as f64 / 1000.0);
        let track = fb.track.map(|t| t.full_id());
        let session = self.session.clone();
        let from = Self::rotor_from(source);
        if session.is_empty() {
            let _ = bg.send(Box::new(move || {
                if let Err(e) = api.feedback(&station, kind, track.as_deref(), played, &batch, &from) {
                    log(format!("feedback {kind}: {e}"));
                }
            }));
            return;
        }
        let body = crate::api::session_event(kind, track.as_deref(), played, length, &batch, &from);
        if fb.defer && matches!(kind, "skip" | "dislike" | "trackFinished") {
            self.deferred.push(body);
            return;
        }
        let _ = bg.send(Box::new(move || {
            if let Err(e) = api.session_feedback(&session, &body) {
                log(format!("feedback {kind}: {e}"));
            }
        }));
    }

    pub fn flush_feedback(&mut self, api: Option<Api>, bg: &Sender<Job>) {
        if self.deferred.is_empty() {
            return;
        }
        let list = std::mem::take(&mut self.deferred);
        let (Some(api), false) = (api, self.session.is_empty()) else { return };
        let session = self.session.clone();
        let _ = bg.send(Box::new(move || {
            for body in list {
                if let Err(e) = api.session_feedback(&session, &body) {
                    log(format!("feedback: {e}"));
                }
            }
        }));
    }

    pub fn begin_listen(&mut self, source: &Source, uid: &str, track: &Track, active: bool, repeated: bool) {
        let ctx = self.play_context(source, uid);
        let radio = ctx.context == "radio";
        let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        self.listen = Some(Listen {
            track: track.clone(),
            ctx,
            play_id: uuid4(),
            add_time: format!("{:016}-{}", random_u128() % 10_000_000_000_000_000, ms.div_ceil(1000)),
            start: crate::api::iso_now(),
            played: 0.0,
            since: active.then(Instant::now),
            pause: false,
            // В волне оригинал всегда шлёт seek: при старте трека плеер ставит его на начало.
            seek: radio,
            repeated,
            reported: false,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn end_current(
        &mut self,
        source: &Source,
        api: Option<Api>,
        uid: &str,
        bg: &Sender<Job>,
        pos: f32,
        fb: Option<&'static str>,
        defer: bool,
        reason: &'static str,
        sent: impl FnOnce() + Send + 'static,
    ) {
        let Some(mut l) = self.listen.take() else { return };
        l.stop();
        let len = l.track.duration_ms as f64 / 1000.0;
        let near = |x: f64| if (len - x).abs() < 0.5 { len } else { round3(x) };
        let played = near(l.played());
        let end = if reason == "finish" { len } else { near(pos as f64) };
        if let Some(kind) = fb {
            let t = l.track.clone();
            self.send_feedback(source, api.clone(), bg, Feedback { kind, track: Some(&t), played: Some(played), defer });
        }
        let (Some(api), false) = (api, uid.is_empty()) else { return };
        send_play(api, uid, bg, self.play_body(&l, played, end, reason), sent);
    }

    /// Промежуточный отчёт после 30 секунд, как у оригинала: трек попадает в историю, пока ещё играет.
    pub fn report_partial(&mut self, api: Option<Api>, uid: &str, bg: &Sender<Job>, pos: f32, sent: impl FnOnce() + Send + 'static) {
        let Some(l) = self.listen.as_mut() else { return };
        if l.reported || l.played() < PARTIAL_AFTER {
            return;
        }
        l.reported = true;
        let (Some(api), false, Some(l)) = (api, uid.is_empty(), self.listen.as_ref()) else { return };
        send_play(api, uid, bg, self.play_body(l, round3(l.played()), round3(pos as f64), "in_progress"), sent);
    }

    fn play_body(&self, l: &Listen, played: f64, end: f64, reason: &str) -> serde_json::Value {
        let len = l.track.duration_ms as f64 / 1000.0;
        let t = &l.track;
        let mut play = serde_json::json!({
            "playId": l.play_id,
            "from": l.ctx.from,
            "totalPlayedSeconds": played,
            "endPositionSeconds": end,
            "trackLengthSeconds": len,
            "timestamp": crate::api::iso_now(),
            "context": l.ctx.context,
            "contextItem": l.ctx.item,
            "addTracksToPlayerTime": l.add_time,
            "fromCache": false,
            "isRestored": false,
            "audioAuto": "none",
            "audioOutputName": "Динамик",
            "audioOutputType": "Speaker",
            "trackId": t.id,
            "seek": l.seek,
            "pause": l.pause,
            "startTimestamp": l.start,
            "maxPlayerStage": "play",
            "isRepeated": l.repeated,
            "changeReason": reason,
            "isLivePlayableIndex": l.ctx.context == "radio",
        });
        if let Some(a) = &t.album_id {
            play["albumId"] = a.clone().into();
        }
        if let Some(p) = &l.ctx.playlist {
            play["playlistId"] = p.clone().into();
        }
        if l.ctx.context == "radio" {
            let batch = if t.batch_id.is_empty() { self.batch_id.clone() } else { t.batch_id.clone() };
            play["radioSessionId"] = l.ctx.session.clone().into();
            play["batchId"] = batch.into();
            play["isFromAutoflow"] = false.into();
            play["isFromPumpkin"] = false.into();
        }
        play
    }

    pub fn rotor_queue(history: &[Track], current: Option<&Track>) -> Vec<String> {
        let mut q: Vec<String> = history.last().filter(|t| !t.batch_id.is_empty()).map(|t| t.full_id()).into_iter().collect();
        if let Some(c) = current {
            q.push(c.full_id());
        }
        q
    }

    pub fn clear_queue(&mut self, api: Option<Api>, bg: &Sender<Job>) {
        self.flush_feedback(api, bg);
        self.fetching = false;
        self.batch_gen += 1;
        self.retry_at = None;
        self.batch_id.clear();
        self.seeds.clear();
        self.session.clear();
    }

    pub fn reset(&mut self, api: Option<Api>, bg: &Sender<Job>) {
        self.clear_queue(api, bg);
        self.listen = None;
        self.played_station.clear();
        self.wave_restored = false;
        self.clone_pending = false;
        self.restore_last = None;
    }

    /// «Моя волна» после перезапуска продолжается клонированием прошлой сессии.
    pub fn restore_wave(&mut self, uid: &str) {
        let first = !std::mem::replace(&mut self.wave_restored, true);
        let Some(w) = load_wave_state() else { return };
        if w.uid != uid {
            return;
        }
        let fresh = crate::config::now_secs().saturating_sub(w.at) < WAVE_SESSION_TTL;
        if first && fresh && self.session.is_empty() && !w.session.is_empty() {
            self.session = w.session;
            self.clone_pending = true;
            self.restore_last = Some(w.last).filter(|l| !l.is_empty());
        }
    }

    pub fn remember_wave(&self, source: &Source, uid: &str, t: &Track, bg: &Sender<Job>) {
        if source.station() == Some(self.played_station.as_str()) && !t.batch_id.is_empty() {
            self.save_wave_with(source, uid, Some(t.full_id()), bg);
        }
    }

    pub fn save_wave(&self, source: &Source, uid: &str, current: Option<&Track>, bg: &Sender<Job>) {
        let last = current.filter(|t| !t.batch_id.is_empty()).map(|t| t.full_id());
        self.save_wave_with(source, uid, last, bg);
    }

    fn save_wave_with(&self, source: &Source, uid: &str, last: Option<String>, bg: &Sender<Job>) {
        if self.played_station != WAVE || source.station() != Some(WAVE) || uid.is_empty() {
            return;
        }
        let w = serde_json::json!({
            "uid": uid,
            "session": self.session,
            "last": last.unwrap_or_default(),
            "at": crate::config::now_secs(),
        });
        let _ = bg.send(Box::new(move || {
            let path = crate::config::dir().join("wave.json");
            if let Err(e) = std::fs::write(&path, w.to_string()) {
                log(format!("wave.json: {e}"));
            }
        }));
    }

    pub fn ynison_now(&self, q: &QueueState, uid: &str, playback: Playback) -> Option<Now> {
        let current = q.current.as_ref()?;
        let (entity_type, entity_id) = match &q.source {
            Source::Wave => ("RADIO", WAVE.to_string()),
            Source::Seed { station, .. } => ("RADIO", station.clone()),
            Source::List { kind: ListKind::Playlist, id, .. } => ("PLAYLIST", id.clone()),
            Source::List { kind: ListKind::Likes, .. } => ("PLAYLIST", format!("{uid}:3")),
            Source::List { kind: ListKind::Album, id, .. } => ("ALBUM", id.clone()),
            Source::List { kind: ListKind::Artist, id, .. } => ("ARTIST", id.clone()),
            Source::List { kind: ListKind::Tracks, .. } => ("VARIOUS", String::new()),
        };
        let played = if q.list.is_some() { q.list_history.min(q.history.len()) } else { 0 };
        let mut rows: Vec<_> = q.history[q.history.len() - played..].iter()
            .chain(std::iter::once(current)).chain(&q.queue).enumerate().collect();
        // playable_list — исходный порядок, playable_indices — порядок прослушивания.
        // Используем номер строки, потому что один трек может встречаться несколько раз.
        let shuffle_indices = (q.list.is_some() && q.shuffle).then(|| {
            rows.sort_by_key(|(_, t)| t.queue_index);
            let mut indices = vec![0; rows.len()];
            for (slot, (i, _)) in rows.iter().enumerate() {
                indices[*i] = slot;
            }
            indices
        });
        let tracks = rows.into_iter().map(|(_, t)| Playable {
            id: t.id.clone(),
            album_id: t.album_id.clone().unwrap_or_default(),
            title: t.title.clone(),
            batch_id: t.batch_id.clone(),
        }).collect();
        let index = shuffle_indices.as_ref().map_or(played, |order| order[played]);
        let seeds = if q.is_wave() && self.seeds.is_empty() {
            entity_id.split(',').filter(|s| !s.is_empty()).map(String::from).collect()
        } else {
            self.seeds.clone()
        };
        Some(Now {
            entity_type,
            entity_id,
            from: self.play_context(&q.source, uid).from,
            tracks,
            index,
            playback,
            repeat: q.repeat,
            shuffle_indices,
            seeds,
            session: if q.is_wave() { self.session.clone() } else { String::new() },
        })
    }

    pub fn next_batch_request(
        &mut self,
        station: &str,
        uid: &str,
        replace: bool,
        history: &[Track],
        current: Option<&Track>,
    ) -> (WaveSession, Vec<String>, Vec<serde_json::Value>) {
        if self.played_station != station {
            self.played_station = station.to_string();
            if station == WAVE {
                self.restore_wave(uid);
            }
        }
        let (session, queue) = if let Some(settings) = self.tune.take() {
            (WaveSession::Tuned(settings), Vec::new())
        } else if self.session.is_empty() {
            (WaveSession::New, if replace { Vec::new() } else { Self::rotor_queue(history, current) })
        } else if self.clone_pending {
            (WaveSession::Clone(self.session.clone()), self.restore_last.clone().into_iter().collect())
        } else {
            (WaveSession::Next(self.session.clone()), Self::rotor_queue(history, current))
        };
        let feedbacks = std::mem::take(&mut self.deferred);
        (session, queue, feedbacks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_play_goes_once_after_30_seconds() {
        let track = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "Track", "durationMs": 120000})).unwrap();
        let source = Source::List { kind: ListKind::Tracks, id: "search".into(), title: String::new() };
        let (bg, jobs) = std::sync::mpsc::channel::<Job>();
        let mut w = WaveTracker::default();
        w.begin_listen(&source, "1", &track, false, false);
        let report = |w: &mut WaveTracker| {
            w.report_partial(Some(Api::new("")), "1", &bg, 31.0, || {});
            jobs.try_iter().count()
        };
        let early = report(&mut w);
        w.listen.as_mut().unwrap().played = 31.0;
        let first = report(&mut w);
        let again = report(&mut w);
        assert_eq!((early, first, again), (0, 1, 0));
    }
}
