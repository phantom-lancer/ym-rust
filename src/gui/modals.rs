//! Вход, меню аккаунта, настройки и скачивание треков.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use state::ListDownload;
use yamusic_core::api::Track;
use yamusic_core::config::{log, Config};
use yamusic_core::data::net_store::Data;
use yamusic_core::data::save::{list_dir, save_track, saved_already, Naming};
use yamusic_core::fmt::tracks_word;
use yamusic_core::player::{Cmd, Loudness};

use crate::platform::sys;

use super::{keys, state, with_ctx, App, Ctx, Page, T, Theme};
use super::shell::{apply_mode, check_updates_now, clear_update};

const DONATE_URL: &str = "https://pay.cloudtips.ru/p/befb620d";

/// Чат поддержки, как `createSupportChatUrl` оригинала.
pub(super) const SUPPORT_CHAT: &str =
    "https://yandex.ru/chat?context=%7B%22entrypoint%22%3A%22web_desktop%22%7D#/user/ee219503-b69b-9484-405b-6877a510e13c";

pub(super) fn music_dir(cfg: &Config) -> std::path::PathBuf {
    if !cfg.download_dir.is_empty() {
        return cfg.download_dir.clone().into();
    }
    sys::music_dir().join("Яндекс Музыка")
}

impl Ctx {
    // ---------- вход ----------

    /// Показать экран входа и запросить код устройства; дальше поток ждёт подтверждения.
    pub(super) fn login_start(self: &Rc<Self>) {
        static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_logged_out(true);
        app.set_login_code(SharedString::new());
        app.set_login_error(SharedString::new());
        let weak = self.ui.clone();
        std::thread::spawn(move || {
            let alive = || GEN.load(Ordering::SeqCst) == gen;
            let set = move |code: String, err: String| {
                let w = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w.upgrade() {
                        let app = ui.global::<App>();
                        let chars: Vec<SharedString> = code.chars().map(|c| SharedString::from(c.to_string())).collect();
                        app.set_login_code_chars(ModelRc::from(Rc::new(VecModel::from(chars))));
                        app.set_login_code(code.into());
                        app.set_login_error(err.into());
                    }
                });
            };
            let dc = match yamusic_core::api::auth::device_code(env!("APP_NAME"), crate::platform::sys::hostname().as_deref()) {
                Ok(dc) => dc,
                Err(e) => return set(String::new(), format!("Не удалось получить код: {e}")),
            };
            set(dc.user_code.clone(), String::new());
            let deadline = Instant::now() + Duration::from_secs(dc.expires_in);
            while alive() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_secs(dc.interval));
                if !alive() {
                    return;
                }
                match yamusic_core::api::auth::poll(&dc.device_code) {
                    yamusic_core::api::auth::Poll::Pending => continue,
                    yamusic_core::api::auth::Poll::Failed(e) => return set(String::new(), format!("Вход не удался: {e}")),
                    yamusic_core::api::auth::Poll::Done(t) => {
                        let _ = slint::invoke_from_event_loop(move || with_ctx(|c| c.login_done(t)));
                        return;
                    }
                }
            }
            if alive() {
                set(String::new(), "Код устарел".into());
            }
        });
    }

    fn login_done(self: &Rc<Self>, t: yamusic_core::api::auth::Token) {
        {
            let mut st = self.st.borrow_mut();
            st.cfg.token = Some(t.access.clone());
            if t.refresh.is_some() {
                st.cfg.refresh_token = t.refresh;
            }
            st.cfg.token_expires = t.expires_in.map(|s| yamusic_core::config::now_secs() + s);
            st.cfg.save();
        }
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_logged_out(false);
        app.set_login_code(SharedString::new());
        self.player.send(Cmd::Login(t.access));
    }

    /// Токен живёт около года: за месяц до конца продлеваем его в фоне.
    pub(super) fn refresh_token_if_needed(self: &Rc<Self>) {
        let (refresh, expires) = {
            let st = self.st.borrow();
            (st.cfg.refresh_token.clone(), st.cfg.token_expires)
        };
        let (Some(refresh), Some(expires)) = (refresh, expires) else { return };
        if expires > yamusic_core::config::now_secs() + 30 * 86400 {
            return;
        }
        std::thread::spawn(move || match yamusic_core::api::auth::refresh(&refresh) {
            Ok(t) => {
                let _ = slint::invoke_from_event_loop(move || {
                    with_ctx(|c| {
                        let mut st = c.st.borrow_mut();
                        st.cfg.token = Some(t.access);
                        if t.refresh.is_some() {
                            st.cfg.refresh_token = t.refresh;
                        }
                        st.cfg.token_expires = t.expires_in.map(|s| yamusic_core::config::now_secs() + s);
                        st.cfg.save();
                    })
                });
            }
            Err(e) => log(format!("продление токена: {e}")),
        });
    }

    fn logout(self: &Rc<Self>) {
        self.player.send(Cmd::Logout);
        {
            let mut st = self.st.borrow_mut();
            if let Some(token) = st.cfg.token.clone() {
                std::thread::spawn(move || match yamusic_core::api::auth::revoke(&token) {
                    Ok(()) => log("выход: токен отозван"),
                    Err(e) => log(format!("выход: токен не отозван: {e}")),
                });
            }
            st.cfg.forget_token();
            st.cfg.forget_refresh();
            st.cfg.token_expires = None;
            st.cfg.save();
            st.net = None;
            st.started = false;
            st.plus_warned = false;
            st.likes_private = false;
            st.uid.clear();
            st.collection.pins.clear();
            st.collection.liked_playlists.clear();
            st.collection.pending_playlist_likes.clear();
            st.collection.playlist_card_menu = None;
            st.browse.play_target_request = st.browse.play_target_request.wrapping_add(1);
            st.nav.history.clear();
            st.nav.forward.clear();
        }
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_login(SharedString::new());
        app.set_avatar(Image::default());
        app.set_pins(ModelRc::default());
        app.set_fullscreen(false);
        self.navigate(Page::Wave, None, false);
        self.login_start();
    }

    // ---------- Last.fm ----------

    fn lastfm_push_cfg(self: &Rc<Self>) {
        let cfg = crate::platform::lastfm::LastFmCfg::from_config(&self.st.borrow().cfg);
        self.platform.set_lastfm(cfg);
    }

    fn lastfm_sync_ui(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        {
            let st = self.st.borrow();
            app.set_lastfm_connected(st.cfg.lastfm_session.is_some());
            app.set_lastfm_on(st.cfg.lastfm_session.is_some() && st.cfg.lastfm_enabled);
            app.set_lastfm_user(st.cfg.lastfm_username.clone().into());
        }
        app.set_lastfm_pending(self.platform.lastfm_pending() as i32);
        app.set_lastfm_status(self.platform.lastfm_status().into());
    }

    fn lastfm_toggle(self: &Rc<Self>) {
        if self.st.borrow().cfg.lastfm_session.is_some() {
            let (on, status) = {
                let mut st = self.st.borrow_mut();
                st.cfg.lastfm_enabled = !st.cfg.lastfm_enabled;
                st.cfg.save();
                let status = if !st.cfg.lastfm_enabled {
                    "Выключено".to_string()
                } else if st.cfg.lastfm_username.is_empty() {
                    "Подключено".to_string()
                } else {
                    format!("Подключено: {}", st.cfg.lastfm_username)
                };
                (st.cfg.lastfm_enabled, status)
            };
            self.lastfm_push_cfg();
            let ui = self.ui();
            let app = ui.global::<App>();
            app.set_lastfm_on(on);
            app.set_lastfm_status(status.into());
            self.toast(if on { "Last.fm включён" } else { "Last.fm выключен" });
            return;
        }
        let (key, secret) = {
            let st = self.st.borrow();
            yamusic_core::lastfm::credentials(&st.cfg.lastfm_api_key, st.cfg.lastfm_secret.as_deref().unwrap_or(""))
        };
        self.lastfm_start_auth(key, secret);
    }

    /// Вход в Last.fm в браузере: получаем токен, открываем страницу и ждём разрешения.
    fn lastfm_start_auth(self: &Rc<Self>, key: String, secret: String) {
        static BUSY: AtomicBool = AtomicBool::new(false);
        if BUSY.swap(true, Ordering::SeqCst) {
            return;
        }
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_lastfm_busy(true);
        app.set_lastfm_status("Открываем браузер…".into());
        let weak = self.ui.clone();
        std::thread::spawn(move || {
            let fail = |msg: String| {
                BUSY.store(false, Ordering::SeqCst);
                let _ = slint::invoke_from_event_loop(move || {
                    with_ctx(|c| {
                        let ui = c.ui();
                        ui.global::<App>().set_lastfm_busy(false);
                        c.toast(format!("Last.fm: {msg}"));
                        c.lastfm_sync_ui();
                    });
                });
            };
            let client = yamusic_core::lastfm::Client::new(key.clone(), secret, "");
            let token = match client.get_token() {
                Ok(token) => token,
                Err(e) => return fail(format!("не удалось войти: {e}")),
            };
            let url = yamusic_core::lastfm::auth_url(&key, &token);
            let w = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                sys::open_url(&url);
                if let Some(ui) = w.upgrade() {
                    let app = ui.global::<App>();
                    if app.get_lastfm_busy() {
                        app.set_lastfm_status("Подтвердите доступ в браузере — подключусь сам".into());
                    }
                }
            });
            let mut last_error = String::new();
            for _ in 0..100 {
                std::thread::sleep(Duration::from_secs(3));
                match client.get_session(&token) {
                    Ok((session, user)) => {
                        BUSY.store(false, Ordering::SeqCst);
                        let _ = slint::invoke_from_event_loop(move || {
                            with_ctx(|c| c.lastfm_connected(session, user));
                        });
                        return;
                    }
                    Err(e) if e.permanent() => return fail(format!("не удалось войти: {e}")),
                    Err(e) => last_error = e.to_string(),
                }
            }
            fail(format!("не дождались подтверждения ({last_error})"));
        });
    }

    fn lastfm_connected(self: &Rc<Self>, session: String, user: String) {
        {
            let mut st = self.st.borrow_mut();
            st.cfg.lastfm_session = Some(session);
            st.cfg.lastfm_username = user.clone();
            st.cfg.lastfm_enabled = true;
            st.cfg.save();
        }
        self.lastfm_push_cfg();
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_lastfm_busy(false);
        app.set_lastfm_connected(true);
        app.set_lastfm_on(true);
        app.set_lastfm_user(user.clone().into());
        app.set_lastfm_status(format!("Подключено: {user}").into());
        self.toast(format!("Last.fm подключён: {user}"));
    }

    fn lastfm_disconnect(self: &Rc<Self>) {
        {
            let mut st = self.st.borrow_mut();
            st.cfg.lastfm_enabled = false;
            st.cfg.lastfm_username.clear();
            st.cfg.forget_lastfm_session();
            st.cfg.save();
        }
        self.lastfm_push_cfg();
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_lastfm_connected(false);
        app.set_lastfm_on(false);
        app.set_lastfm_user(SharedString::new());
        app.set_lastfm_status("Войти".into());
        self.toast("Last.fm отключён");
    }

    // ---------- аккаунт и настройки ----------

    fn account_action(self: &Rc<Self>, id: &str) {
        let ui = self.ui();
        let app = ui.global::<App>();
        if let Some(l) = id.strip_prefix("lang:") {
            yamusic_core::api::set_lang(l);
            crate::i18n::set_lang(l);
            app.set_lang(l.into());
            ui.global::<T>().set_lang(l.into());
            keys::show(&app);
            let mut st = self.st.borrow_mut();
            st.cfg.lang = l.to_string();
            st.cfg.save();
            return;
        }
        if let Some(mode) = id.strip_prefix("theme:") {
            let dark = match mode {
                "dark" => true,
                "light" => false,
                _ => !sys::system_light_theme(),
            };
            app.set_theme_mode(mode.into());
            {
                let mut st = self.st.borrow_mut();
                st.dark = dark;
                st.cfg.theme = mode.to_string();
                st.cfg.save();
            }
            ui.global::<Theme>().set_dark(self.page_dark(app.get_page()));
            super::shell::sync_titlebar(&ui);
            return;
        }
        if id == "explicit" {
            let allow = !app.get_allow_explicit();
            app.set_allow_explicit(allow);
            self.player.send(Cmd::AllowExplicit(allow));
            let mut st = self.st.borrow_mut();
            st.cfg.allow_explicit = allow;
            st.cfg.save();
            return;
        }
        app.set_account_open(false);
        match id {
            "account" => sys::open_url("https://id.yandex.ru"),
            "settings" => self.navigate(Page::Settings, None, true),
            "support" => sys::open_url(SUPPORT_CHAT),
            _ => {}
        }
    }

    fn setting(self: &Rc<Self>, id: &str) {
        let ui = self.ui();
        let app = ui.global::<App>();
        match id {
            "clear" => {
                self.images.clear();
                sys::release_memory();
                self.toast("Память очищена");
            }
            "mode:smooth" | "mode:lite" => {
                let lite = id == "mode:lite";
                apply_mode(&ui, lite);
                self.lite.set(lite);
                self.images.set_lite(lite);
                if lite {
                    sys::release_memory();
                }
                let mut st = self.st.borrow_mut();
                st.cfg.mode = if lite { "lite" } else { "smooth" }.to_string();
                st.cfg.save();
            }
            "skin:modern" | "skin:classic" => {
                let classic = id == "skin:classic";
                app.set_classic(classic);
                yamusic_core::api::CLASSIC.store(classic, Ordering::Relaxed);
                super::shell::rescale(&ui, true);
                let mut st = self.st.borrow_mut();
                st.cfg.skin = if classic { "classic" } else { "modern" }.to_string();
                st.cfg.save();
            }
            "system-frame" => {
                let on = !app.get_system_frame();
                app.set_system_frame(on);
                super::shell::sync_decorations(&ui);
                let mut st = self.st.borrow_mut();
                st.cfg.system_frame = on;
                st.cfg.save();
            }
            "less-ai" => {
                let on = !app.get_less_ai();
                app.set_less_ai(on);
                yamusic_core::api::LESS_AI.store(on, std::sync::atomic::Ordering::Relaxed);
                let Some(net) = self.st.borrow().net.clone() else { return };
                std::thread::spawn(move || {
                    if let Err(e) = net.api.set_account_setting("aiContentReductionEnabled", if on { "true" } else { "false" }) {
                        net.say(format!("Не удалось сохранить настройку: {e}"));
                    }
                });
            }
            "download-dir" => {
                let cur = music_dir(&self.st.borrow().cfg).display().to_string();
                let Some(dir) = sys::pick_folder(ui.window(), &crate::i18n::tr("Папка для скачивания"), &cur) else { return };
                app.set_download_dir(dir.clone().into());
                let mut st = self.st.borrow_mut();
                st.cfg.download_dir = dir;
                st.cfg.save();
            }
            "log-volume" => {
                let on = !app.get_log_volume();
                app.set_log_volume(on);
                self.player.send(Cmd::Loudness(if on { Loudness::Decibels } else { Loudness::Square }));
                let mut st = self.st.borrow_mut();
                st.cfg.log_volume = on;
                st.cfg.save();
            }
            "crossfade" => {
                let on = !app.get_crossfade();
                app.set_crossfade(on);
                let mut st = self.st.borrow_mut();
                st.cfg.crossfade_secs = if on { st.cfg.crossfade_len() } else { 0 };
                self.player.send(Cmd::Crossfade(st.cfg.crossfade()));
                st.cfg.save();
            }
            "wave-motion" => {
                let on = !app.get_wave_motion();
                app.set_wave_motion(on);
                let mut st = self.st.borrow_mut();
                st.cfg.wave_motion = on;
                st.cfg.save();
            }
            "nav-trends" | "nav-concerts" | "nav-nonmusic" => {
                let mut st = self.st.borrow_mut();
                let cfg = &mut st.cfg;
                match id {
                    "nav-trends" => {
                        cfg.hide_nav_trends = !cfg.hide_nav_trends;
                        app.set_hide_nav_trends(cfg.hide_nav_trends);
                    }
                    "nav-concerts" => {
                        cfg.hide_nav_concerts = !cfg.hide_nav_concerts;
                        app.set_hide_nav_concerts(cfg.hide_nav_concerts);
                    }
                    _ => {
                        cfg.hide_nav_nonmusic = !cfg.hide_nav_nonmusic;
                        app.set_hide_nav_nonmusic(cfg.hide_nav_nonmusic);
                    }
                }
                cfg.save();
            }
            "download-flac" => {
                let on = !app.get_download_flac();
                app.set_download_flac(on);
                let mut st = self.st.borrow_mut();
                st.cfg.download_flac = on;
                st.cfg.save();
            }
            "hidden-blocks" => {
                {
                    let mut st = self.st.borrow_mut();
                    st.cfg.hidden_blocks.clear();
                    st.cfg.save();
                }
                app.set_hidden_blocks(SharedString::new());
                self.toast("Скрытые блоки снова на главной");
            }
            "update-check" => check_updates_now(&ui),
            "releases" => sys::open_url(concat!(env!("CARGO_PKG_REPOSITORY"), "/releases")),
            "donate" => sys::open_url(DONATE_URL),
            "donate-hide" => {
                app.set_donate_shown(false);
                let mut st = self.st.borrow_mut();
                st.cfg.donate_hidden = env!("CARGO_PKG_VERSION").into();
                st.cfg.save();
            }
            "discord" => {
                let on = !app.get_discord_on();
                app.set_discord_on(on);
                self.platform.set_discord_enabled(on);
                let mut st = self.st.borrow_mut();
                st.cfg.discord_enabled = on;
                st.cfg.save();
            }
            "lastfm" => self.lastfm_toggle(),
            "lastfm-disconnect" => self.lastfm_disconnect(),
            "lastfm-retry" => {
                self.platform.retry_lastfm();
                self.toast("Повторяем отправку скробблов");
            }
            "autostart" => {
                let on = !app.get_autostart();
                if sys::set_autostart(on) {
                    app.set_autostart(on);
                } else {
                    self.toast("Не удалось изменить автозапуск");
                }
            }
            "update-notify-only" => {
                let on = !app.get_update_notify_only();
                app.set_update_notify_only(on);
                let mut st = self.st.borrow_mut();
                st.cfg.update_notify_only = on;
                st.cfg.save();
            }
            "check-updates" => {
                let on = !app.get_check_updates();
                app.set_check_updates(on);
                yamusic_core::update::ENABLED.store(on, Ordering::Relaxed);
                if !on {
                    app.set_update_version(SharedString::new());
                    clear_update();
                }
                let mut st = self.st.borrow_mut();
                st.cfg.check_updates = on;
                st.cfg.save();
            }
            "logout" => self.logout(),
            _ => {
                let Some(secs) = id.strip_prefix("crossfade:").and_then(|n| n.parse::<u32>().ok()) else { return };
                let mut st = self.st.borrow_mut();
                st.cfg.crossfade_len = secs;
                let secs = st.cfg.crossfade_len();
                app.set_crossfade_secs(secs as i32);
                if st.cfg.crossfade_secs > 0 {
                    st.cfg.crossfade_secs = secs;
                    self.player.send(Cmd::Crossfade(st.cfg.crossfade()));
                }
                st.cfg.save();
            }
        }
    }

    // ---------- скачивание треков ----------

    /// Скачать один трек в папку загрузок.
    pub(super) fn download_track(self: &Rc<Self>, t: Track) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let api = net.api.clone();
        let dir = music_dir(&self.st.borrow().cfg);
        let flac = self.st.borrow().cfg.download_flac;
        let tid = t.id.clone();
        self.set_track_dl_state(&tid, 2);
        self.toast(format!("Скачиваем «{}»", t.title));
        self.warn_no_plus();
        std::thread::spawn(move || {
            let vendor = concat!("yamusic-rs ", env!("CARGO_PKG_VERSION"));
            match save_track(&api, &dir, &t, Naming::Plain, flac, vendor, &AtomicBool::new(false)) {
                Ok(p) => {
                    let _ = slint::invoke_from_event_loop(move || {
                        with_ctx(|c| {
                            c.set_track_dl_state(&tid, 1);
                            c.toast_saved(&p);
                        })
                    });
                }
                Err(e) => {
                    let saved = saved_already(&dir, &t, Naming::Plain);
                    let _ = slint::invoke_from_event_loop(move || with_ctx(|c| c.set_track_dl_state(&tid, i32::from(saved))));
                    net.say(format!("Не удалось скачать: {e}"));
                }
            }
        });
    }

    /// Скачать список в «Музыка/Яндекс Музыка/<папка>», по одному треку, с прогрессом.
    /// Скачать треки в папку с названием списка.
    pub(super) fn download_list(self: &Rc<Self>, title: String, tracks: Vec<Track>) {
        let (folder, naming) = list_dir(None, &title);
        self.download_tracks(folder, naming, tracks);
    }

    fn download_tracks(self: &Rc<Self>, folder: std::path::PathBuf, naming: Naming, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        if let Some(stop) = self.st.borrow().download_stop() {
            stop.store(true, Ordering::Relaxed);
            return;
        }
        if self.st.borrow().list.download.is_some() {
            self.toast("Скачивание уже идёт");
            return;
        }
        let Some(net) = self.st.borrow().net.clone() else { return };
        let stop = Arc::new(AtomicBool::new(false));
        let Some(list_key) = self.st.borrow().list.key.clone() else { return };
        let total = tracks.len();
        self.st.borrow_mut().list.download = Some(ListDownload {
            list_key: ListDownload::key(&net.uid, &list_key),
            uid: net.uid.clone(),
            stop: stop.clone(),
            done: 0,
            total,
            active_id: None,
        });
        self.sync_list_download();
        self.toast(format!("Скачиваем {}", tracks_word(total as u64)));
        self.warn_no_plus();
        let api = net.api.clone();
        let dir = music_dir(&self.st.borrow().cfg).join(folder);
        let flac = self.st.borrow().cfg.download_flac;
        let report = |done: usize, active: Option<String>, mark: Option<(String, i32)>| {
            let _ = slint::invoke_from_event_loop(move || {
                with_ctx(|c| {
                    let same = {
                        let mut st = c.st.borrow_mut();
                        let same = st.list.download.as_ref().is_some_and(|d| d.matches(&st.uid, st.list.key.as_deref()));
                        if let Some(d) = &mut st.list.download {
                            d.done = done;
                            d.active_id = active.clone();
                        }
                        same
                    };
                    if same {
                        c.sync_list_download();
                        if let Some((id, state)) = mark {
                            c.set_track_dl_state(&id, state);
                        }
                        if let Some(id) = active {
                            c.set_track_dl_state(&id, 2);
                        }
                    }
                })
            });
        };
        std::thread::spawn(move || {
            let (mut ok, mut failed, mut last_pct) = (0usize, 0usize, 0usize);
            for t in &tracks {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if saved_already(&dir, t, naming) {
                    ok += 1;
                    let done = ok + failed;
                    let pct = done * 100 / total;
                    if pct != last_pct {
                        last_pct = pct;
                        report(done, None, Some((t.id.clone(), 1)));
                    }
                    continue;
                }
                report(ok + failed, Some(t.id.clone()), None);
                let mark = match save_track(&api, &dir, t, naming, flac, concat!("yamusic-rs ", env!("CARGO_PKG_VERSION")), &stop) {
                    Ok(_) => {
                        ok += 1;
                        1
                    }
                    Err(_) if stop.load(Ordering::Relaxed) => {
                        report(ok + failed, None, Some((t.id.clone(), 0)));
                        break;
                    }
                    Err(e) => {
                        failed += 1;
                        log(format!("скачивание {}: {e}", t.id));
                        0
                    }
                };
                let done = ok + failed;
                last_pct = done * 100 / total;
                report(done, None, Some((t.id.clone(), mark)));
            }
            net.say(if stop.load(Ordering::Relaxed) {
                format!("Скачивание отменено, скачано {ok} из {total}: {}", dir.display())
            } else if failed == 0 {
                format!("Скачано {ok} из {total}: {}", dir.display())
            } else {
                format!("Скачано {ok} из {total}, не удалось {failed}: {}", dir.display())
            });
            let _ = slint::invoke_from_event_loop(|| {
                with_ctx(|c| {
                    let (same, active) = {
                        let mut st = c.st.borrow_mut();
                        let same = st.list.download.as_ref().is_some_and(|d| d.matches(&st.uid, st.list.key.as_deref()));
                        let active = st.list.download.take().and_then(|d| d.active_id);
                        (same, active)
                    };
                    if same {
                        if let Some(id) = active {
                            c.set_track_dl_state(&id, 0);
                        }
                    }
                    c.sync_list_download();
                })
            });
        });
    }
}

/// Привязать колбэки входа, аккаунта, настроек и скачивания списка.
pub(super) fn bind(app: &App) {
    app.on_account_action(|id| with_ctx(|c| c.account_action(&id)));
    app.on_setting(|id| with_ctx(|c| c.setting(&id)));
    app.on_login_start(|| with_ctx(|c| c.login_start()));
    app.on_login_open(|| sys::open_url("https://ya.ru/device"));
    app.on_login_copy(|| {
        with_ctx(|c| {
            sys::copy_text(&c.ui().global::<App>().get_login_code());
            c.toast("Код скопирован");
        })
    });
    app.on_list_download(|| {
        with_ctx(|c| {
            let Some(data) = c.list() else { return };
            let Data::List(l) = &*data else { return };
            let (folder, naming) = list_dir(l.album.as_ref().map(|a| a.artists.as_str()), &l.title);
            c.download_tracks(folder, naming, l.tracks.clone());
        })
    });
}

#[cfg(test)]
#[test]
fn download_cancellation_belongs_to_the_selected_list() {
    let job = ListDownload { uid: "10".into(), list_key: "playlist:10:7".into(), stop: Arc::default(), done: 3, total: 4, active_id: None };
    assert_eq!(job.pct(), 75);
    // У плейлистов разных владельцев могут совпадать и название, и номер.
    assert!(job.stop_for("10", Some("playlist:20:7")).is_none());
    assert!(job.stop_for("10", Some("album:7")).is_none());
    assert!(job.stop_for("10", None).is_none());
    job.stop_for("10", Some("playlist:10:7")).unwrap().store(true, Ordering::Relaxed);
    assert!(job.stop.load(Ordering::Relaxed));

    // У «Мне нравится» ключ страницы одинаков для всех аккаунтов.
    let likes = ListDownload { list_key: ListDownload::key("10", "likes"), ..job };
    assert!(likes.stop_for("10", Some("playlist:10:3")).is_some());
    assert!(likes.stop_for("20", Some("likes")).is_none());
    assert!(likes.stop_for("10", Some("likes")).is_some());
}
