//! Last.fm: скробблинг, now playing и офлайн-очередь в отдельном фоновом потоке.
//! Поток раз в секунду сверяет состояние плеера и обращается к сети только при смене
//! трека, достижении порога прослушивания или отправке накопленной очереди.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use yamusic_core::config::{log, now_secs, Config};
use yamusic_core::lastfm::{self, Client, Queue, Scrobble};
use yamusic_core::player::{Player, Status};

const QUEUE_FILE: &str = "lastfm_queue.json";
/// Первая пауза перед повтором отправки после сетевой ошибки.
const RETRY_MIN: Duration = Duration::from_secs(15);
/// Максимальная пауза между попытками, пока Last.fm недоступен.
const RETRY_MAX: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
pub struct LastFmCfg {
    pub enabled: bool,
    pub api_key: String,
    pub api_secret: String,
    pub session_key: String,
    pub username: String,
}

impl LastFmCfg {
    pub fn from_config(cfg: &Config) -> Self {
        let (api_key, api_secret) = lastfm::credentials(&cfg.lastfm_api_key, cfg.lastfm_secret.as_deref().unwrap_or(""));
        Self {
            enabled: cfg.lastfm_enabled,
            api_key,
            api_secret,
            session_key: cfg.lastfm_session.clone().unwrap_or_default(),
            username: cfg.lastfm_username.clone(),
        }
    }

    fn active(&self) -> bool {
        self.enabled && !self.session_key.is_empty() && !self.api_key.is_empty() && !self.api_secret.is_empty()
    }
}

struct Pending {
    generation: u64,
    track_id: String,
    scrobble: Scrobble,
    /// Сколько секунд трек должен играть до скроббла.
    threshold: f32,
    now_playing_sent: bool,
    scrobbled: bool,
}

pub struct LastFm {
    cfg: Mutex<LastFmCfg>,
    status: Mutex<String>,
    pending: AtomicUsize,
    flush_now: AtomicBool,
    player: Player,
}

impl LastFm {
    pub fn spawn(player: Player, cfg: LastFmCfg) -> Arc<LastFm> {
        let lastfm = Arc::new(LastFm {
            cfg: Mutex::new(cfg),
            status: Mutex::new(String::new()),
            pending: AtomicUsize::new(0),
            flush_now: AtomicBool::new(false),
            player,
        });
        let worker = lastfm.clone();
        thread::Builder::new().name("lastfm".into()).spawn(move || worker.run()).expect("lastfm thread");
        lastfm
    }

    /// Применить новые настройки (вход, выход, включение, свои ключи).
    pub fn set_cfg(&self, cfg: LastFmCfg) {
        *self.cfg.lock().unwrap() = cfg;
        self.flush_now.store(true, Ordering::Relaxed);
    }

    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }

    /// Сколько скробблов ждёт отправки.
    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::Relaxed)
    }

    /// Попробовать отправить очередь прямо сейчас, не дожидаясь паузы.
    pub fn request_flush(&self) {
        self.flush_now.store(true, Ordering::Relaxed);
    }

    fn set_status(&self, text: impl Into<String>) {
        let text = text.into();
        let mut current = self.status.lock().unwrap();
        if *current != text {
            *current = text;
        }
    }

    fn run(&self) {
        let mut queue = Queue::load(yamusic_core::config::dir().join(QUEUE_FILE));
        self.pending.store(queue.len(), Ordering::Relaxed);
        let mut pending: Option<Pending> = None;
        let mut client: Option<(String, String, String, Client)> = None;
        let mut next_flush = Instant::now();
        let mut retry = RETRY_MIN;
        let mut offline = false;
        let mut rejected = false;

        loop {
            thread::sleep(Duration::from_secs(1));
            let cfg = self.cfg.lock().unwrap().clone();
            if !cfg.active() {
                pending = None;
                client = None;
                offline = false;
                rejected = false;
                retry = RETRY_MIN;
                next_flush = Instant::now();
                self.pending.store(queue.len(), Ordering::Relaxed);
                let status = if cfg.session_key.is_empty() {
                    "Войти"
                } else if !cfg.enabled {
                    "Выключено"
                } else {
                    "Нет ключей Last.fm"
                };
                self.set_status(status);
                continue;
            }

            let same_client = client.as_ref().is_some_and(|(key, secret, session, _)| {
                key == &cfg.api_key && secret == &cfg.api_secret && session == &cfg.session_key
            });
            if !same_client {
                client = Some((
                    cfg.api_key.clone(),
                    cfg.api_secret.clone(),
                    cfg.session_key.clone(),
                    Client::new(&cfg.api_key, &cfg.api_secret, &cfg.session_key),
                ));
                pending = None;
                offline = false;
                rejected = false;
                retry = RETRY_MIN;
                next_flush = Instant::now();
            }
            let Some((_, _, _, client)) = client.as_ref() else { continue };

            if self.flush_now.swap(false, Ordering::Relaxed) {
                next_flush = Instant::now();
            }
            if !queue.is_empty() && Instant::now() >= next_flush {
                let report = queue.flush(|batch| client.scrobble_batch(batch));
                self.pending.store(queue.len(), Ordering::Relaxed);
                if report.sent > 0 {
                    log(format!("lastfm: отправлено из очереди: {}", report.sent));
                    offline = false;
                    rejected = false;
                    retry = RETRY_MIN;
                }
                if let Some(e) = &report.rejected {
                    log(format!("lastfm: {e}"));
                    rejected = true;
                    offline = false;
                }
                if let Some(e) = &report.stopped {
                    log(format!("lastfm: очередь ждёт связи: {e}"));
                    offline = true;
                    next_flush = Instant::now() + retry;
                    retry = (retry * 2).min(RETRY_MAX);
                } else {
                    next_flush = Instant::now();
                }
            }

            let state = self.player.state();
            if state.status == Status::Ready {
                if let Some(track) = &state.track {
                    let changed = pending
                        .as_ref()
                        .is_none_or(|p| p.generation != state.track_generation || p.track_id != track.id);
                    if changed {
                        pending = None;
                        let timestamp = (now_secs() as i64 - state.position.max(0.0).round() as i64).max(0);
                        if let (Some(scrobble), Some(threshold)) =
                            (Scrobble::from_track(track, timestamp), lastfm::wait_secs(track.duration_ms))
                        {
                            pending = Some(Pending {
                                generation: state.track_generation,
                                track_id: track.id.clone(),
                                scrobble,
                                threshold,
                                now_playing_sent: false,
                                scrobbled: false,
                            });
                        }
                    }

                    if let Some(p) = pending.as_mut() {
                        if !p.now_playing_sent && state.playing {
                            p.now_playing_sent = true;
                            match client.now_playing(
                                &p.scrobble.artist,
                                &p.scrobble.title,
                                &p.scrobble.album,
                                p.scrobble.duration,
                            ) {
                                Ok(()) => {
                                    offline = false;
                                    rejected = false;
                                    retry = RETRY_MIN;
                                    next_flush = Instant::now();
                                }
                                Err(e) => {
                                    log(format!("lastfm now playing: {e}"));
                                    if e.permanent() {
                                        rejected = true;
                                        offline = false;
                                    } else {
                                        offline = true;
                                        next_flush = Instant::now() + retry;
                                        retry = (retry * 2).min(RETRY_MAX);
                                    }
                                }
                            }
                        }

                        if !p.scrobbled && state.playing && state.position >= p.threshold {
                            p.scrobbled = true;
                            match client.scrobble(&p.scrobble) {
                                Ok(()) => {
                                    offline = false;
                                    rejected = false;
                                    retry = RETRY_MIN;
                                    next_flush = Instant::now();
                                }
                                Err(e) if e.permanent() => {
                                    log(format!("lastfm scrobble: {e}"));
                                    rejected = true;
                                    offline = false;
                                }
                                Err(e) => {
                                    log(format!("lastfm scrobble: {e}; скроббл в очередь"));
                                    offline = true;
                                    queue.add(p.scrobble.clone());
                                    self.pending.store(queue.len(), Ordering::Relaxed);
                                    next_flush = Instant::now() + retry;
                                    retry = (retry * 2).min(RETRY_MAX);
                                }
                            }
                        }
                    }
                } else {
                    pending = None;
                }
            } else {
                pending = None;
            }

            let status = if rejected {
                "Сессия Last.fm отклонена — отключите и войдите заново".to_string()
            } else if offline {
                if queue.is_empty() {
                    "Нет связи с Last.fm".to_string()
                } else {
                    format!("Нет связи с Last.fm · {} в очереди", queue.len())
                }
            } else if !queue.is_empty() {
                format!("В очереди: {}", queue.len())
            } else if cfg.username.is_empty() {
                "Подключено".to_string()
            } else {
                format!("Подключено: {}", cfg.username)
            };
            self.set_status(status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_uses_builtin_keys_by_default() {
        let cfg = LastFmCfg::from_config(&Config::default());
        assert!(!cfg.active());
        assert_eq!(cfg.api_key, lastfm::DEFAULT_API_KEY);
        assert_eq!(cfg.api_secret, lastfm::DEFAULT_API_SECRET);
    }

    #[test]
    fn config_prefers_own_keys() {
        let mut c = Config::default();
        c.lastfm_api_key = "own-key".into();
        c.lastfm_secret = Some("own-secret".into());
        c.lastfm_session = Some("session".into());
        c.lastfm_enabled = true;
        let cfg = LastFmCfg::from_config(&c);
        assert!(cfg.active());
        assert_eq!(cfg.api_key, "own-key");
        assert_eq!(cfg.api_secret, "own-secret");
    }
}
