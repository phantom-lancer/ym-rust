//! Окно на Slint: связывает интерфейс с плеером и данными.

slint::include_modules!();

mod album_about;
mod classic;
mod covers;
mod fullscreen;
mod keys;
mod menus;
mod modals;
mod nav;
mod pages;
mod player_ui;
mod playlist_cards;
mod scroll_memory;
mod shell;
mod state;
mod track_about;
mod track_card;
mod wheel;

use yamusic_core::api::{Card, Track};
use yamusic_core::config::{log, Config};
use yamusic_core::fmt::{group_digits, mm_ss};
use crate::platform::{sys, PlatformHandles};
use yamusic_core::player::{Cmd, Loudness, Player};
use covers::{CoverModel, Images};
use modals::music_dir;
use shell::{apply_mode, load_assets, load_id_icons, notifier, Places, retry_assets, reveal, save_places, set_icons, start_updates};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use state::State;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering;

struct Ctx {
    ui: slint::Weak<AppWindow>,
    /// Лёгкий режим работы: без анимаций, кэши меньше.
    lite: Cell<bool>,
    player: Player,
    platform: PlatformHandles,
    images: Images,
    tracks: Rc<VecModel<TrackItem>>,
    list_covers: RefCell<covers::Recent>,
    st: RefCell<State>,
}

thread_local! {
    static CTX: RefCell<Option<Rc<Ctx>>> = const { RefCell::new(None) };
}

fn with_ctx(f: impl FnOnce(&Rc<Ctx>)) {
    let c = CTX.with(|c| c.borrow().clone());
    if let Some(c) = c {
        f(&c);
    }
}

impl Ctx {
    fn ui(&self) -> AppWindow {
        self.ui.upgrade().expect("окно живо")
    }

    /// Ближайший размер обложки для `css` логических пикселей.
    fn size_for(&self, css: f32) -> u32 {
        // Ровно под экран: картинка 1:1 рисуется без сглаживания, а это вдвое быстрее.
        // Адрес на сервере округляет `api::pic`.
        ((css * self.ui().window().scale_factor()).round() as u32).clamp(1, 1000)
    }

    fn load_cover<T: Clone + 'static>(&self, model: &Rc<VecModel<T>>, i: usize, uri: Option<&str>, css: f32, set: fn(&mut T, Image)) {
        let Some(uri) = uri else { return };
        let size = self.size_for(css);
        let m = Rc::downgrade(model);
        self.images.get(&yamusic_core::api::pic(uri, size), size, move |img| {
            let Some(m) = m.upgrade() else { return };
            if let Some(mut row) = m.row_data(i) {
                set(&mut row, img.clone());
                m.set_row_data(i, row);
            }
        });
    }

    /// Обложка строки `CoverModel`: сторона `css` — в пикселях макета.
    fn cover<T>(&self, uri: Option<&str>, css: f32, set: fn(&mut T, Image)) -> Option<covers::Cover<T>> {
        let px = self.size_for(css);
        uri.filter(|u| !u.is_empty()).map(|u| covers::Cover { url: yamusic_core::api::pic(u, px), px, set })
    }

    fn track_item(&self, t: &Track) -> TrackItem {
        TrackItem {
            id: t.id.as_str().into(),
            title: t.title.clone().into(),
            version: t.version.clone().into(),
            artists: t.artists.clone().into(),
            album: t.album_title.clone().into(),
            duration: if self.ui().global::<App>().get_classic() { classic::m_ss(t.duration_ms / 1000) } else { mm_ss(t.duration_ms) }.into(),
            cover: Image::default(),
            explicit: t.explicit,
            best: t.best,
            available: true,
            artist_names: ModelRc::from(Rc::new(VecModel::from(
                if t.artist_list.iter().all(|a| a.id.is_empty()) {
                    Vec::new()
                } else {
                    t.artist_list.iter().map(|a| SharedString::from(a.name.as_str())).collect::<Vec<_>>()
                },
            ))),
            shift: 0,
            num: 0,
            date: SharedString::new(),
            soon: false,
            dl_state: 0,
        }
    }

    fn card_model(self: &Rc<Self>, block: &str, cards: &[Card], css: f32) -> ModelRc<CardItem> {
        let rows = cards
            .iter()
            .map(|c| {
                let item = CardItem {
                    title: c.title.clone().into(),
                    playlist_target: playlist_cards::card_target(&c.target, &c.kind),
                    subtitle: c.subtitle.clone().into(),
                    round: c.round,
                    year: c.year.clone().into(),
                    likes: c.likes.map(group_digits).unwrap_or_default().into(),
                    explicit: c.explicit,
                    line2: if c.lines[0].is_empty() { c.subtitle.clone() } else { c.lines[0].clone() }.into(),
                    line3: if c.lines[1].is_empty() { c.year.to_lowercase() } else { c.lines[1].clone() }.into(),
                    ..Default::default()
                };
                let uri = |i: usize| c.covers.get(i).map(|s| s.as_str());
                let pics = [
                    self.cover(uri(0), css, |r: &mut CardItem, img| r.cover = img),
                    self.cover(uri(1), css * 0.6, |r: &mut CardItem, img| r.cover2 = img),
                    self.cover(uri(2), css * 0.6, |r: &mut CardItem, img| r.cover3 = img),
                ];
                (item, pics.into_iter().flatten().collect())
            })
            .collect();
        self.st.borrow_mut().browse.cards.insert(block.to_string(), cards.to_vec());
        ModelRc::from(CoverModel::new(&self.images, rows))
    }

    fn track_model(self: &Rc<Self>, tracks: &[Track]) -> ModelRc<TrackItem> {
        let model = Rc::new(VecModel::from(tracks.iter().map(|t| self.track_item(t)).collect::<Vec<_>>()));
        for (i, t) in tracks.iter().enumerate() {
            self.load_cover(&model, i, t.cover.as_deref(), 40.0, |r, img| r.cover = img);
        }
        ModelRc::from(model)
    }
}

pub fn run(start_hidden: bool) -> Result<(), slint::PlatformError> {
    // Настроек ещё нет — первый запуск: язык берём из языков системы, как оригинал. Дальше
    // он сохраняется вместе с остальными настройками и уже не меняется сам.
    let first_run = !yamusic_core::config::dir().join("config.json").exists();
    let mut cfg = Config::load();
    if first_run {
        let preferred = sys::preferred_languages();
        cfg.lang = crate::i18n::system_lang(&preferred, crate::i18n::available()).into();
        log(format!("язык интерфейса по языкам системы {preferred:?}: {}", cfg.lang));
    }
    yamusic_core::api::set_lang(&cfg.lang);
    crate::i18n::set_lang(&cfg.lang);
    let dark = match cfg.theme.as_str() {
        "dark" => true,
        "light" => false,
        _ => !sys::system_light_theme(),
    };
    let assets = load_assets();
    if assets.is_none() {
        log("шрифты и иконки недоступны — нет ни оригинала, ни сети, пробуем ещё в фоне");
    }

    let ui = AppWindow::new()?;
    ui.global::<Theme>().set_dark(dark || cfg.skin != "classic");
    let lite = cfg.mode == "lite";
    apply_mode(&ui, lite);
    match &assets {
        Some(sprite) => set_icons(&ui, sprite),
        None => retry_assets(&ui),
    }
    load_id_icons(&ui);
    yamusic_core::update::ENABLED.store(cfg.check_updates, Ordering::Relaxed);
    start_updates(&ui);

    yamusic_core::api::ALLOW_EXPLICIT.store(cfg.allow_explicit, Ordering::Relaxed);
    let player = Player::spawn(notifier());
    player.send(Cmd::Volume(cfg.volume));
    if cfg.log_volume {
        player.send(Cmd::Loudness(Loudness::Decibels));
    }
    player.send(Cmd::Crossfade(cfg.crossfade()));
    if let Some(t) = cfg.token.clone() {
        player.send(Cmd::Login(t));
    }

    let tracks = Rc::new(VecModel::<TrackItem>::default());
    let app = ui.global::<App>();
    app.set_tracks(ModelRc::from(tracks.clone()));
    app.set_version(env!("CARGO_PKG_VERSION").into());
    app.set_donate_shown(cfg.donate_hidden != env!("CARGO_PKG_VERSION"));
    app.set_app_name(env!("APP_NAME").into());
    app.set_repository(env!("CARGO_PKG_REPOSITORY").into());
    app.set_theme_mode(cfg.theme.clone().into());
    app.set_lang(cfg.lang.clone().into());
    ui.global::<T>().set_lang(cfg.lang.clone().into());
    ui.global::<T>().on_tr(|s: SharedString| SharedString::from(crate::i18n::tr(s.as_str())));
    app.set_nav_collapsed(cfg.navbar_collapsed);
    app.set_hide_nav_trends(cfg.hide_nav_trends);
    app.set_hide_nav_concerts(cfg.hide_nav_concerts);
    app.set_hide_nav_nonmusic(cfg.hide_nav_nonmusic);
    app.set_classic(cfg.skin == "classic");
    app.set_system_frame(cfg.system_frame);
    yamusic_core::api::CLASSIC.store(cfg.skin == "classic", Ordering::Relaxed);

    let lastfm_cfg = crate::platform::lastfm::LastFmCfg::from_config(&cfg);
    let lastfm_status = if cfg.lastfm_session.is_none() {
        "Войти".to_string()
    } else if !cfg.lastfm_enabled {
        "Выключено".to_string()
    } else if cfg.lastfm_username.is_empty() {
        "Подключено".to_string()
    } else {
        format!("Подключено: {}", cfg.lastfm_username)
    };
    app.set_lastfm_connected(cfg.lastfm_session.is_some());
    app.set_lastfm_on(cfg.lastfm_session.is_some() && cfg.lastfm_enabled);
    app.set_lastfm_user(cfg.lastfm_username.clone().into());
    app.set_lastfm_status(lastfm_status.into());
    let platform = PlatformHandles::spawn(&player, cfg.discord_enabled, cfg.discord_app_id.clone(), lastfm_cfg);
    app.set_discord_on(cfg.discord_enabled);
    app.set_autostart(sys::autostart_enabled());
    app.set_check_updates(cfg.check_updates);
    app.set_update_install_supported(cfg!(windows));
    app.set_update_notify_only(cfg.update_notify_only);
    app.set_allow_explicit(cfg.allow_explicit);
    app.set_linux(cfg!(target_os = "linux"));
    app.set_translations(crate::i18n::available());
    app.set_download_dir(music_dir(&cfg).display().to_string().into());
    app.set_download_flac(cfg.download_flac);
    keys::init(&app, &cfg.hotkeys);
    app.set_log_volume(cfg.log_volume);
    app.set_wave_motion(cfg.wave_motion);
    app.set_crossfade(cfg.crossfade_secs > 0);
    app.set_crossfade_secs(cfg.crossfade_len() as i32);
    app.set_hidden_blocks(pages::landing::hidden_titles(&cfg).into());
    let places = Rc::new(Places::default());
    places.mini.set(cfg.mini_pos.map(|[x, y]| slint::PhysicalPosition::new(x, y)));
    places.classic_mini.set(cfg.mini_size.map(|[w, h]| slint::PhysicalSize::new(w, h)));
    if let Some([w, h]) = cfg.window_size {
        let size = slint::PhysicalSize::new(w, h);
        places.restored.set(Some(size));
        ui.window().set_size(size);
    }
    if let Some([x, y]) = cfg.window_pos {
        ui.window().set_position(slint::PhysicalPosition::new(x, y));
    }
    if cfg.window_maximized {
        ui.window().set_maximized(true);
        app.set_maximized(true);
    }
    let ctx = Rc::new(Ctx {
        ui: ui.as_weak(),
        lite: Cell::new(lite),
        player: player.clone(),
        platform,
        images: Images::new(lite),
        tracks,
        list_covers: Default::default(),
        st: RefCell::new(State::new(cfg, dark)),
    });
    CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));
    if ctx.st.borrow().cfg.token.is_none() {
        ctx.login_start();
    } else {
        ctx.refresh_token_if_needed();
    }

    player_ui::bind(&app, &player);
    nav::bind(&app);
    fullscreen::bind(&app);
    menus::bind(&app);
    modals::bind(&app);
    pages::bind(&app);
    playlist_cards::register(&app);
    classic::register(&app);
    classic::dialogs::register(&ui);
    classic::radio::register(&app);
    scroll_memory::register(&app);
    track_about::register(&app);
    pages::landing::load_concert_assets(&app);

    let _timers = shell::bind_window(&ui, &places, &player);

    if !start_hidden || !crate::platform::tray_active() {
        reveal(&ui);
    }
    slint::run_event_loop_until_quit()?;
    player.leave();
    save_places(&ui, &places);
    sys::cleanup();
    // Фоновые потоки (аудио, сеть, обложки) не ждём: иначе процесс может остаться
    // без окна и держать мьютекс, и следующий запуск молча закроется.
    std::process::exit(0)
}
