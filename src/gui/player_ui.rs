//! Синхронизация плеера с интерфейсом: нижняя панель, очередь, эквалайзер, тосты и трейлеры.

use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{Color, ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use yamusic_core::api::{target, Api, SearchHistoryEntry, Track};
use yamusic_core::config::log;
use yamusic_core::data::net_store::{Data, Net};
use yamusic_core::fmt::mmss;
use yamusic_core::player::{After, Cmd, ListKind, Player, Repeat, Source, Status};
use yamusic_core::player::trailer::{Tick, Trailer};

use super::{with_ctx, App, CTX, Ctx, Icons, Page};
use super::shell::notifier;

thread_local! {
    static VOLUME_SAVE: Timer = Timer::default();
}

pub(super) fn rgb(c: [u8; 3]) -> Color {
    Color::from_rgb_u8(c[0], c[1], c[2])
}

pub(super) fn hsl(c: [u8; 3]) -> (f32, f32, f32) {
    let (r, g, b) = (c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if max == min {
        return (0.0, 0.0, l * 100.0);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } * 60.0;
    (h.round(), (s * 100.0).round(), (l * 100.0).round())
}

pub(super) fn from_hsl(h: f32, s: f32, l: f32) -> Color {
    let (s, l) = (s / 100.0, l / 100.0);
    let k = |n: f32| (n + h / 30.0) % 12.0;
    let a = s * l.min(1.0 - l);
    let f = |n: f32| l - a * (-1.0f32).max((k(n) - 3.0).min(9.0 - k(n)).min(1.0));
    Color::from_rgb_u8((f(0.0) * 255.0).round() as u8, (f(8.0) * 255.0).round() as u8, (f(4.0) * 255.0).round() as u8)
}


/// Фон плеера оригинала: тот же оттенок и насыщенность, светлота 20%.
pub(super) fn player_tint(c: [u8; 3]) -> Color {
    let (h, s, _) = hsl(c);
    from_hsl(h, s, 20.0)
}

impl Ctx {
    pub(super) fn toast(self: &Rc<Self>, msg: impl Into<String>) {
        let ui = self.ui();
        ui.global::<App>().set_toast_has_cover(false);
        ui.global::<App>().set_toast_icon(Image::default());
        ui.global::<App>().set_toast(crate::i18n::tr(&msg.into()).into());
        ui.global::<App>().set_toast_link(SharedString::new());
        ui.global::<App>().set_toast_path(SharedString::new());
        let t = Timer::default();
        let weak = self.ui.clone();
        t.start(TimerMode::SingleShot, Duration::from_secs(4), move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<App>().set_toast(SharedString::new());
            }
        });
        self.st.borrow_mut().toast_timer = Some(t);
    }

    /// «Сохранено: путь»: клик по тосту показывает файл в папке.
    pub(super) fn toast_saved(self: &Rc<Self>, path: &Path) {
        self.toast(format!("Сохранено: {}", path.display()));
        self.ui().global::<App>().set_toast_path(path.to_string_lossy().as_ref().into());
    }

    /// Тост со значком на месте обложки: `unset` приглушает значок (выключенный режим).
    pub(super) fn toast_icon(self: &Rc<Self>, msg: &str, icon: Image, unset: bool) {
        self.toast(msg);
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_toast_icon(icon);
        app.set_toast_icon_unset(unset);
        app.set_toast_has_cover(true);
    }

    pub(super) fn sync_player(self: &Rc<Self>) {
        let s = self.player.state();
        let ui = self.ui();
        let app = ui.global::<App>();

        if let Status::Failed(e) = &s.status {
            // Токен отозван или истёк — обратно на экран входа.
            if self.st.borrow().net.is_none() && e.contains("токен") && !app.get_logged_out() {
                self.st.borrow_mut().cfg.forget_token();
                self.st.borrow().cfg.save();
                self.login_start();
            } else if app.get_toast().is_empty() && !app.get_logged_out() {
                self.toast(e.clone());
            }
        }
        if app.get_page() == Page::Settings {
            app.set_discord_status(self.platform.discord_status().into());
            app.set_lastfm_pending(self.platform.lastfm_pending() as i32);
            if !app.get_lastfm_busy() {
                app.set_lastfm_status(self.platform.lastfm_status().into());
            }
        }
        if s.status == Status::Ready && self.st.borrow().net.is_none() {
            self.on_ready(&s.uid);
        }

        if s.resumed && !self.st.borrow().started {
            self.st.borrow_mut().started = true;
        }
        let started = self.st.borrow().started;
        app.set_has_track(started && s.track.is_some());
        app.set_playing(s.playing);
        app.set_user_paused(s.paused);
        self.platform.update_taskbar(ui.window(), started && s.track.is_some(), s.playing);
        self.update_source(&s.source);
        app.set_likes_revision(s.likes_revision);
        app.set_loading(s.loading);
        app.set_position(s.position);
        app.set_track_format(s.format.as_str().into());
        app.set_duration(s.duration);
        app.set_volume(s.volume);
        app.set_shuffle(s.shuffle);
        app.set_repeat(match s.repeat {
            Repeat::Off => 0,
            Repeat::All => 1,
            Repeat::One => 2,
        });
        app.set_is_wave(s.source.station().is_some());
        app.set_nonmusic(s.track.as_ref().is_some_and(Track::is_nonmusic));
        // Обычная «Моя волна» подписана просто; всё остальное — «челка» со сбросом.
        let (source_title, context) = match &s.source {
            Source::Wave => ("Моя волна".to_string(), false),
            Source::Seed { header, title, .. } if title.is_empty() => (header.clone(), true),
            Source::Seed { header, title, .. } if header == "Моя волна" => (title.clone(), true),
            Source::Seed { header, title, .. } => (format!("{header} «{title}»"), true),
            Source::List { title, .. } => (title.clone(), true),
        };
        app.set_source_title(source_title.into());
        app.set_wave_context(context);
        self.sync_wave_menu(&s.source);
        self.sync_wheel(&s.source);
        self.sync_radio(&s.source);

        app.set_can_prev(s.track.is_some());
        let playing_now = started && s.playing;
        self.sync_vibe(playing_now, s.track.as_ref().and_then(|t| t.color));
        self.sync_vibe_anim(playing_now, s.track.as_ref().and_then(|t| t.color));

        self.sync_trailer(&s);
        self.sync_queue(&s);
        let plays_sent = std::mem::replace(&mut self.st.borrow_mut().playback.plays_sent, s.plays_sent) != s.plays_sent;
        if plays_sent && app.get_page() == Page::History {
            if let Some(net) = self.st.borrow().net.clone() {
                net.refresh("history");
            }
        }
        let tid = s.track.as_ref().map(|t| t.id.clone());
        if self.st.borrow().lyrics.track != tid {
            self.st.borrow_mut().lyrics.track = tid;
            self.reset_lyrics();
        }
        self.update_lyric_current(s.position);
        if app.get_fullscreen() && app.get_fs_mode() == 2 {
            self.sync_lyrics();
        }
        let Some(t) = s.track.filter(|_| started) else {
            app.set_title(SharedString::new());
            app.set_artists(SharedString::new());
            return;
        };
        let liked = self.player.is_liked(&t.id);
        app.set_liked(liked);
        self.vibe_like(&t.id, liked);
        app.set_disliked(s.disliked);
        let changed = self.st.borrow().track_id.as_deref() != Some(t.id.as_str());
        if changed {
            self.st.borrow_mut().track_id = Some(t.id.clone());
            app.set_title(t.title.clone().into());
            app.set_artists(t.artists.clone().into());
            let names: Vec<SharedString> = if t.artist_list.iter().all(|a| a.id.is_empty()) {
                Vec::new()
            } else {
                t.artist_list.iter().map(|a| SharedString::from(a.name.as_str())).collect()
            };
            app.set_artist_list(ModelRc::from(Rc::new(VecModel::from(names))));
            let longest = t.artists.split_whitespace().max_by_key(|w| w.chars().count()).unwrap_or("");
            app.set_artists_longest(longest.into());
            app.set_track_version(t.version.clone().into());
            app.set_track_album(t.album_title.clone().into());
            app.set_track_explicit(t.explicit);
            app.set_has_lyrics(t.lyrics);
            if let Some(c) = t.color {
                app.set_tint(player_tint(c));
                app.set_accent(rgb(c));
            }
            if app.get_classic() {
                app.set_cover_big(Image::default());
            }
            if app.get_fullscreen() || (app.get_mini() && app.get_classic()) {
                self.load_cover_big();
            }
            self.update_artist_current();
            self.update_likes_current();
            app.set_cover(Image::default());
            if let Some(url) = t.cover_url(self.size_for(96.0)) {
                let weak = self.ui.clone();
                let id = t.id.clone();
                self.images.get(&url, self.size_for(96.0), move |img| {
                    with_ctx(|c| {
                        if c.st.borrow().track_id.as_deref() == Some(id.as_str()) {
                            if let Some(ui) = weak.upgrade() {
                                ui.global::<App>().set_cover(img.clone());
                            }
                        }
                    })
                });
            }
            // Фото исполнителя над названием в «Моей волне». Место под него раскладка держит
            // сразу (`textContainer_withCover` оригинала), а картинка появляется, когда придёт.
            app.set_cutout(Image::default());
            {
                let mut st = self.st.borrow_mut();
                st.wave.cutout_raw = None;
                st.wave.cutout_gen += 1;
            }
            let cutout = t.cutout_url();
            app.set_has_cutout(cutout.is_some());
            if let Some(url) = cutout {
                let id = t.id.clone();
                self.images.get(&url, 1000, move |img| {
                    with_ctx(|c| {
                        if c.st.borrow().track_id.as_deref() == Some(id.as_str()) {
                            c.st.borrow_mut().wave.cutout_raw = img.to_rgba8();
                            c.fade_cutout_soon();
                        }
                    })
                });
            }
            self.update_list_current();
        }
    }

    pub(super) fn on_ready(self: &Rc<Self>, uid: &str) {
        let token = self.st.borrow().cfg.token.clone().unwrap_or_default();
        let notify = notifier();
        let net = Net::new(Api::new(&token), uid.to_string(), notify);
        self.st.borrow_mut().net = Some(net.clone());
        self.st.borrow_mut().uid = uid.to_string();
        net.get("collection");
        let ui = self.ui();
        let app = ui.global::<App>();
        if app.get_classic() && app.get_page() == Page::Wave && self.st.borrow().nav.history.is_empty() {
            self.navigate(Page::Trends, None, false);
        }

        let weak = self.ui.clone();
        let api = net.api.clone();
        let uid = uid.to_string();
        std::thread::spawn(move || {
            let about = api.about();
            let pins = api.pins();
            let liked_albums = api.liked_album_ids(&uid);
            let liked_playlists = api.liked_playlist_keys(&uid);
            let liked_waves = api.liked_waves();
            let experiments = api.experiments_on();
            let settings = api.account_settings().ok();
            let less_ai = settings.as_ref().and_then(|v| v.get("aiContentReductionEnabled").and_then(|b| b.as_bool()));
            let likes_private = settings.as_ref().and_then(|v| v.get("userMusicVisibility").and_then(|s| s.as_str())).map(|s| s == "private");
            let _ = slint::invoke_from_event_loop(move || {
                with_ctx(|c| {
                    let Some(ui) = weak.upgrade() else { return };
                    let app = ui.global::<App>();
                    match about {
                        Ok((name, avatar)) => {
                            app.set_login(name.into());
                            if let Some(url) = avatar {
                                let w = weak.clone();
                                c.images.get(&url, 200, move |img| {
                                    if let Some(ui) = w.upgrade() {
                                        ui.global::<App>().set_avatar(img.clone());
                                    }
                                });
                            }
                        }
                        Err(e) => log(format!("профиль: {e}")),
                    }
                    match pins {
                        Ok(p) => c.set_pins(p),
                        Err(e) => log(format!("pins: {e}")),
                    }
                    match liked_albums {
                        Ok(ids) => c.st.borrow_mut().collection.liked_albums = ids.into_iter().collect(),
                        Err(e) => log(format!("понравившиеся альбомы: {e}")),
                    }
                    match liked_playlists {
                        Ok(keys) => c.st.borrow_mut().collection.liked_playlists = keys.into_iter().collect(),
                        Err(e) => log(format!("понравившиеся плейлисты: {e}")),
                    }
                    match liked_waves {
                        Ok(keys) => c.st.borrow_mut().wave.liked = keys,
                        Err(e) => log(format!("волны в Коллекции: {e}")),
                    }
                    match experiments {
                        Ok(on) => c.st.borrow_mut().experiments = on,
                        Err(e) => log(format!("эксперименты: {e}")),
                    }
                    c.update_playlist_cards();
                    if let Some(on) = less_ai {
                        yamusic_core::api::LESS_AI.store(on, std::sync::atomic::Ordering::Relaxed);
                        app.set_less_ai(on);
                    }
                    if let Some(private) = likes_private {
                        c.st.borrow_mut().likes_private = private;
                    }
                })
            });
        });
        let s = self.player.state();
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_plus(s.has_plus);
        if app.get_login().is_empty() {
            app.set_login(s.login.into());
        }
    }

    /// Открытый список или исполнитель сейчас в плеере: «Слушать» в шапке ставит на паузу.
    pub(super) fn update_source(&self, source: &Source) {
        let playing = |expected: ListKind, id: &str| {
            matches!(source, Source::List { kind, id: current, .. } if *kind == expected && current == id)
        };
        let list = self.list().is_some_and(|data| match &*data {
            Data::List(l) => playing(l.kind, &self.shown_list_id(l)),
            _ => false,
        });
        let artist = self.current_artist().is_some_and(|(id, _)| playing(ListKind::Artist, &id));
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_list_source(list);
        app.set_ar_source(artist);
        self.update_chart_current();
    }

    /// Предупредить один раз за сессию, если нет подписки Яндекс Плюс.
    pub(super) fn warn_no_plus(self: &Rc<Self>) {
        let s = self.player.state();
        if s.status == Status::Ready && !s.has_plus && !self.st.borrow().plus_warned {
            self.st.borrow_mut().plus_warned = true;
            self.toast("Нет активной подписки Яндекс Плюс — сервер отдаёт рекламу вместо треков");
        }
    }

    /// Пользователь что-то включил: показать плеер и снять с паузы.
    pub(super) fn start(self: &Rc<Self>) {
        self.st.borrow_mut().started = true;
        self.player.send(Cmd::Resume);
        self.st.borrow_mut().track_id = None;
        self.sync_player();
        self.warn_no_plus();
    }

    pub(super) fn play_tracks(self: &Rc<Self>, tracks: Vec<Track>, start: usize, kind: ListKind, id: &str, title: &str) {
        if tracks.is_empty() {
            return;
        }
        let playing = self.player.state();
        let same_playlist = matches!(&playing.source, Source::List { kind: ListKind::Playlist, id: current, .. } if current == id);
        if playing.track.as_ref().map(|t| t.id.as_str()) == tracks.get(start).map(|t| t.id.as_str())
            && (kind != ListKind::Playlist || same_playlist) {
            self.player.send(Cmd::PlayPause);
            if playing.paused {
                self.warn_no_plus();
            }
            return;
        }
        self.player.send(Cmd::PlayList {
            source: Source::List { kind, id: id.to_string(), title: title.to_string() },
            tracks,
            start,
            after: After::Wave(Source::Wave),
        });
        self.start();
    }

    pub(super) fn sync_queue(self: &Rc<Self>, s: &yamusic_core::player::Shared) {
        let ids: Vec<String> = s.upcoming.iter().map(|t| t.id.clone()).collect();
        if self.st.borrow().playback.queue_ids == ids {
            return;
        }
        self.st.borrow_mut().playback.queue_ids = ids;
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_queue(self.track_model(&s.upcoming));
        let (header, title) = match &s.source {
            Source::Wave => (String::new(), "Моя волна".to_string()),
            Source::Seed { header, title, .. } => (header.clone(), title.clone()),
            Source::List { kind, title, .. } => (
                match kind {
                    ListKind::Album => "альбом",
                    ListKind::Artist => "исполнитель",
                    _ => "плейлист",
                }
                .to_string(),
                title.clone(),
            ),
        };
        app.set_queue_header(header.into());
        app.set_queue_title(title.into());
    }


    // ---------- настройки звука ----------

    pub(super) fn apply_eq(&self) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let st = self.st.borrow();
        let c = &st.cfg;
        self.player.eq.set(c.eq_on, c.eq_preamp, &c.eq_gains);
        app.set_eq_on(c.eq_on);
        app.set_eq_preamp(c.eq_preamp);
        app.set_eq_preset(c.eq_preset.min(yamusic_core::audio::eq::PRESETS.len() - 1) as i32);
        let gains = app.get_eq_gains();
        if gains.row_count() == c.eq_gains.len() {
            // Замена модели пересоздаёт ползунки и прерывает захват указателя.
            for (i, &gain) in c.eq_gains.iter().enumerate() {
                if gains.row_data(i) != Some(gain) {
                    gains.set_row_data(i, gain);
                }
            }
        } else {
            app.set_eq_gains(ModelRc::from(Rc::new(VecModel::from(c.eq_gains.to_vec()))));
        }
        app.set_quality(c.quality as i32);
        yamusic_core::api::QUALITY.store(c.quality, std::sync::atomic::Ordering::Relaxed);
        c.save();
    }


    pub(super) fn like(self: &Rc<Self>, t: Track) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        self.player.send(Cmd::LikeTrack(t, Some(Box::new(move |track, liked, result| {
            if let Err(e) = result {
                net.say(format!("Лайк не сохранился: {e}"));
                return;
            }
            net.like_saved(track, liked);
            let (track, uid) = (track.clone(), net.uid.clone());
            let _ = slint::invoke_from_event_loop(move || with_ctx(|c| {
                if c.st.borrow().uid == uid { c.like_toast(&track, liked); }
            }));
        }))));
    }

    pub(super) fn dislike(self: &Rc<Self>) {
        let net = self.st.borrow().net.clone();
        self.player.send(Cmd::Dislike(Some(Box::new(move |track, added, result| {
            let Some(net) = net.filter(|_| result.is_ok()) else { return };
            if added { net.dislike_saved(track) } else { net.forget("dislikes") }
        }))));
    }

    pub(super) fn like_toast(self: &Rc<Self>, t: &Track, liked: bool) {
        let msg = if liked {
            format!("Трек «{}» добавлен в плейлист «Мне нравится»", t.title)
        } else {
            format!("Трек «{}» удален из плейлиста «Мне нравится»", t.title)
        };
        self.toast_with_cover(msg, t.cover.as_deref());
    }

    /// Тост с обложкой 40 слева, как BaseNotification с `cover`.
    pub(super) fn toast_with_cover(self: &Rc<Self>, msg: impl Into<String>, cover: Option<&str>) {
        self.toast(msg);
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_toast_cover(Image::default());
        app.set_toast_has_cover(true);
        let size = self.size_for(40.0);
        if let Some(url) = cover.map(|c| yamusic_core::api::pic(c, size)) {
            let w = self.ui.clone();
            self.images.get(&url, size, move |img| {
                if let Some(ui) = w.upgrade() {
                    ui.global::<App>().set_toast_cover(img.clone());
                }
            });
        }
    }

    /// Трек из строки списка: `block` говорит, из какого.
    pub(super) fn row_track(&self, block: &str, i: usize) -> Option<Track> {
        match block {
            "list" => self.view_track(i),
            "ar-popular" => self.st.borrow().artist.tracks.get(i).cloned(),
            "chart" => self.st.borrow().search.chart.get(i).cloned(),
            "results" => self.st.borrow().search.results.get(i).cloned(),
            "search-history" => self.st.borrow().search.history.get(i).and_then(SearchHistoryEntry::track).cloned(),
            "history" => self.history_track(i),
            "track-card" => self.track_card_similar(i),
            "queue" => self.player.state().upcoming.get(i).cloned(),
            "now" => self.player.state().track,
            "likes-preview" => {
                let data = self.collection()?;
                let Data::Collection(c) = &*data else { return None };
                c.likes_preview.get(i).cloned()
            }
            _ => self.landing_track(block, i),
        }
    }

    pub(super) fn play_trailer(self: &Rc<Self>, path: String) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let api = net.api.clone();
        std::thread::spawn(move || {
            let res = api.trailer(&path);
            let _ = slint::invoke_from_event_loop(move || {
                with_ctx(|c| match res {
                    Ok((title, tracks)) => {
                        c.st.borrow_mut().playback.trailer = Some(Trailer::new(tracks.iter().map(|t| t.id.clone()).collect()));
                        c.player.send(Cmd::PlayList {
                            source: Source::List { kind: ListKind::Tracks, id: format!("trailer:{path}"), title },
                            tracks,
                            start: 0,
                            after: After::Wave(Source::Wave),
                        });
                        c.start();
                    }
                    Err(e) => c.toast(format!("Трейлер недоступен: {e}")),
                })
            });
        });
    }

    /// Передать трейлеру состояние плеера и выполнить его шаг.
    pub(super) fn sync_trailer(self: &Rc<Self>, s: &yamusic_core::player::Shared) {
        let Some(t) = &s.track else { return };
        let tick = match self.st.borrow_mut().playback.trailer.as_mut() {
            Some(tr) => tr.tick(&t.id, s, Instant::now()),
            None => return,
        };
        match tick {
            Tick::Wait => {}
            Tick::Seek(from) => self.player.send(Cmd::Seek(from)),
            Tick::Next => self.player.send(Cmd::Next),
            Tick::Done { pause } => {
                self.st.borrow_mut().playback.trailer = None;
                if pause {
                    self.player.send(Cmd::PlayPause);
                }
            }
        }
    }
}

/// Привязать колбэки нижней панели, очереди, эквалайзера и переходов по треку.
pub(super) fn bind(app: &App, player: &Player) {
    let p = player.clone();
    app.on_play_pause(move || {
        let started = CTX.with(|c| c.borrow().as_ref().map(|c| c.st.borrow().started)).unwrap_or(true);
        if started {
            let paused = p.state().paused;
            p.send(Cmd::PlayPause);
            if paused {
                with_ctx(|c| c.warn_no_plus());
            }
        } else {
            with_ctx(|c| c.start());
        }
    });
    let p = player.clone();
    app.on_next(move || p.send(Cmd::Next));
    let p = player.clone();
    app.on_prev(move || p.send(Cmd::Prev));
    app.on_seek(|seconds| with_ctx(|c| {
        if let Some(position) = c.player.seek(seconds) {
            c.ui().global::<App>().set_position(position);
        }
    }));
    let p = player.clone();
    app.on_track_liked(move |id, _revision| p.is_liked(id.as_str()));
    let p = player.clone();
    app.on_like(move || {
        if let Some(t) = p.state().track {
            with_ctx(|c| c.like(t));
        }
    });
    app.on_dislike(|| with_ctx(|c| c.dislike()));
    let p = player.clone();
    app.on_cycle_repeat(move || {
        let s = p.state();
        // В волне повторять можно только трек, как у оригинала: «нет ↔ трек».
        let next = match (s.repeat, s.source.station().is_some()) {
            (Repeat::Off, true) => Repeat::One,
            (_, true) => Repeat::Off,
            (Repeat::Off, false) => Repeat::All,
            (Repeat::All, false) => Repeat::One,
            (Repeat::One, false) => Repeat::Off,
        };
        p.send(Cmd::Repeat(next));
        // Тост со значком режима, как у оригинала (3684-…js, notifications-info.change-repeat-*).
        with_ctx(|c| {
            let ui = c.ui();
            let icons = ui.global::<Icons>();
            match next {
                Repeat::All => c.toast_icon("Повтор списка воспроизведения включен", icons.get_repeat(), false),
                Repeat::One => c.toast_icon("Повтор трека включен", icons.get_repeat_one(), false),
                Repeat::Off => c.toast_icon("Повтор выключен", icons.get_repeat(), true),
            }
        });
    });
    let p = player.clone();
    app.on_toggle_shuffle(move || {
        let on = !p.state().shuffle;
        p.send(Cmd::Shuffle(on));
        // Как у оригинала (3684-…js, notifications-info.shuffle-enabled/-disabled).
        with_ctx(|c| {
            let text = if on { "Случайный порядок" } else { "Воспроизведение подряд" };
            let icon = c.ui().global::<Icons>().get_shuffle();
            c.toast_icon(text, icon, !on);
        });
    });
    let p = player.clone();
    app.on_set_volume(move |v| {
        p.send(Cmd::Volume(v));
        with_ctx(|c| {
            // Сразу, а не со следующей сверкой с плеером: щелчок колёсика с плавной прокруткой
            // приходит десятками мелких шагов, и каждый прибавляет к уже новой громкости.
            c.ui().global::<App>().set_volume(v);
            c.st.borrow_mut().cfg.volume = v;
        });
        // На диск — когда громкость перестанет меняться, а не на каждый такой шаг.
        VOLUME_SAVE.with(|t| t.start(TimerMode::SingleShot, Duration::from_millis(500), || with_ctx(|c| c.st.borrow().cfg.save())));
    });
    app.on_format_time(|s| if yamusic_core::api::CLASSIC.load(std::sync::atomic::Ordering::Relaxed) { super::classic::m_ss(s as u64) } else { mmss(s) }.into());
    app.on_jump_queue(|i| with_ctx(|c| c.player.send(Cmd::Jump(i.max(0) as usize))));
    app.on_open_current_album(|| {
        with_ctx(|c| {
            // Как у оригинала: страница альбома и справа карточка играющего трека (#188).
            let Some(t) = c.player.state().track else { return };
            if let Some(a) = t.album_id.clone() {
                c.ui().global::<App>().set_fullscreen(false);
                c.navigate(Page::List, Some(target::album(&a)), true);
                if !c.ui().global::<App>().get_classic() {
                    c.open_track_card(t);
                }
            }
        })
    });
    app.on_open_current_artist(|i| {
        with_ctx(|c| {
            if let Some(a) = c.player.state().track.and_then(|t| t.artist_list.get(i.max(0) as usize).cloned()).filter(|a| !a.id.is_empty()) {
                c.ui().global::<App>().set_fullscreen(false);
                c.navigate(Page::Artist, Some(target::artist(&a.id)), true);
            }
        })
    });
    app.on_set_quality(|q| {
        with_ctx(|c| {
            c.st.borrow_mut().cfg.quality = q.clamp(0, 2) as u8;
            c.apply_eq();
        })
    });
    app.on_eq_toggle(|| {
        with_ctx(|c| {
            let on = !c.st.borrow().cfg.eq_on;
            c.st.borrow_mut().cfg.eq_on = on;
            c.apply_eq();
        })
    });
    app.on_eq_set_band(|i, v| {
        with_ctx(|c| {
            let gain = (v * 2.0).round() / 2.0;
            {
                let mut st = c.st.borrow_mut();
                let Some(g) = st.cfg.eq_gains.get_mut(i.max(0) as usize) else { return };
                if *g == gain {
                    return;
                }
                *g = gain;
                st.cfg.eq_preset = 0;
            }
            c.apply_eq();
        })
    });
    app.on_eq_set_preamp(|v| {
        with_ctx(|c| {
            let gain = (v * 20.0).round() / 20.0;
            if c.st.borrow().cfg.eq_preamp == gain {
                return;
            }
            c.st.borrow_mut().cfg.eq_preamp = gain;
            c.apply_eq();
        })
    });
    app.on_eq_select_preset(|i| {
        with_ctx(|c| {
            let i = (i.max(0) as usize).min(yamusic_core::audio::eq::PRESETS.len() - 1);
            {
                let mut st = c.st.borrow_mut();
                st.cfg.eq_preset = i;
                if i > 0 {
                    st.cfg.eq_gains = yamusic_core::audio::eq::PRESETS[i].1;
                    st.cfg.eq_preamp = 1.0;
                }
            }
            c.apply_eq();
        })
    });
    app.on_row_open_track(|block, i| {
        with_ctx(|c| {
            if let Some(t) = c.row_track(&block, i.max(0) as usize) {
                if c.ui().global::<App>().get_classic() {
                    if let Some(a) = &t.album_id {
                        c.navigate(Page::List, Some(target::album(a)), true);
                    }
                    return;
                }
                c.open_track_card(t);
            }
        })
    });
    app.on_track_card_action(|action| with_ctx(|c| c.track_card_action(&action)));
    app.on_track_card_row(|i, like| with_ctx(|c| c.track_card_row(i.max(0) as usize, like)));
    app.on_track_card_menu(|x, y| {
        with_ctx(|c| {
            if let Some(t) = c.track_card_track() {
                c.open_menu_for(t, x, y, true);
            }
        })
    });
    app.on_row_open_album(|block, i| {
        with_ctx(|c| {
            let Some(t) = c.row_track(&block, i.max(0) as usize) else { return };
            if let Some(a) = t.album_id {
                c.navigate(Page::List, Some(target::album(&a)), true);
            }
        })
    });
    app.on_row_open_artist(|block, i, j| {
        with_ctx(|c| {
            let Some(t) = c.row_track(&block, i.max(0) as usize) else { return };
            if let Some(a) = t.artist_list.get(j.max(0) as usize).filter(|a| !a.id.is_empty()) {
                c.navigate(Page::Artist, Some(target::artist(&a.id)), true);
            }
        })
    });
    app.set_eq_presets(ModelRc::from(Rc::new(VecModel::from(
        yamusic_core::audio::eq::PRESETS.iter().map(|p| SharedString::from(p.0)).collect::<Vec<_>>(),
    ))));
    with_ctx(|c| c.apply_eq());
}
