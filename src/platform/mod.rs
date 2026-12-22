//! Системный слой десктопа: ОС, хранение токена, SMTC/MPRIS, трей, панель задач и Discord.

pub mod discord;
pub mod lastfm;
#[cfg(target_os = "linux")]
pub mod mpris;
pub mod secret;
#[cfg(windows)]
pub mod smtc;
#[cfg_attr(windows, path = "sys/windows.rs")]
#[cfg_attr(target_os = "linux", path = "sys/linux.rs")]
pub mod sys;
#[cfg(windows)]
pub mod thumbbar;
#[cfg(any(windows, target_os = "linux"))]
#[cfg_attr(target_os = "linux", path = "tray_linux.rs")]
pub mod tray;
pub mod update;

use yamusic_core::player::{Player, Repeat};
use std::sync::Arc;

/// Команды управления воспроизведением от системного медиаплеера (SMTC / MPRIS).
#[allow(dead_code)]
pub enum MediaEvent {
    Play,
    Pause,
    PlayPause,
    Next,
    Prev,
    Seek(f32),
    SeekBy(f32),
    Volume(f32),
    Repeat(Repeat),
    Shuffle(bool),
    Raise,
    Quit,
}

/// Фасад системных интеграций десктопа.
pub struct PlatformHandles {
    discord: Arc<discord::Discord>,
    lastfm: Arc<lastfm::LastFm>,
}

impl PlatformHandles {
    /// Запустить системные фоновые службы (Discord RPC, Last.fm).
    pub fn spawn(
        player: &Player,
        discord_enabled: bool,
        discord_app_id: String,
        lastfm_cfg: lastfm::LastFmCfg,
    ) -> Self {
        let discord = discord::Discord::spawn(
            player.clone(),
            discord::DiscordCfg { enabled: discord_enabled, app_id: discord_app_id },
        );
        let lastfm = lastfm::LastFm::spawn(player.clone(), lastfm_cfg);
        Self { discord, lastfm }
    }

    /// Текущий статус подключения к Discord.
    pub fn discord_status(&self) -> String {
        self.discord.status()
    }

    /// Включить или выключить Discord Rich Presence на лету.
    pub fn set_discord_enabled(&self, on: bool) {
        self.discord.cfg.lock().unwrap().enabled = on;
    }

    /// Текущий статус Last.fm (вход, очередь, подключение).
    pub fn lastfm_status(&self) -> String {
        self.lastfm.status()
    }

    /// Сколько скробблов ждёт отправки в Last.fm.
    pub fn lastfm_pending(&self) -> usize {
        self.lastfm.pending()
    }

    /// Применить новые настройки Last.fm (вход, выход, переключатель, свои ключи).
    pub fn set_lastfm(&self, cfg: lastfm::LastFmCfg) {
        self.lastfm.set_cfg(cfg);
    }

    /// Повторить отправку очереди Last.fm прямо сейчас.
    pub fn retry_lastfm(&self) {
        self.lastfm.request_flush();
    }

    /// Обновить кнопки управления в превью панели задач Windows.
    pub fn update_taskbar(&self, window: &slint::Window, has_track: bool, playing: bool) {
        #[cfg(windows)]
        thumbbar::update(window, has_track, playing);
        #[cfg(not(windows))]
        let _ = (window, has_track, playing);
    }
}

/// Инициализировать папки данных и хранилище секретов десктопа.
pub fn init_config() {
    let dir = yamusic_core::config::resolve_app_dir(&sys::config_base());
    #[cfg(windows)]
    let cache_dir = dir.clone();
    #[cfg(not(windows))]
    let cache_dir = sys::cache_base().join("yamusic-rs");
    yamusic_core::config::init(dir, cache_dir, yamusic_core::config::Secrets {
        open: secret::open,
        seal: secret::seal,
        forget: secret::forget,
    });
}

/// Ранняя настройка процесса до создания окна (AUMID на Windows, имя аудиопотока на Linux).
pub fn init_process() {
    #[cfg(windows)]
    smtc::register_app_id();
    #[cfg(target_os = "linux")]
    sys::audio_identity();
}

/// Убрать значок из трея перед выходом.
pub fn cleanup_tray() {
    #[cfg(any(windows, target_os = "linux"))]
    tray::remove();
}

/// Зарегистрирован ли значок в системном трее.
pub fn tray_active() -> bool {
    #[cfg(any(windows, target_os = "linux"))]
    { tray::active() }
    #[cfg(not(any(windows, target_os = "linux")))]
    { false }
}

/// Подписаться на команды системного медиаплеера (SMTC на Windows, MPRIS на Linux).
pub fn install_media(player: &Player, on_event: impl Fn(MediaEvent) + Send + Sync + 'static) {
    #[cfg(windows)]
    smtc::spawn(player.clone(), move |e| {
        let ev = match e {
            smtc::Event::Play => MediaEvent::Play,
            smtc::Event::Pause => MediaEvent::Pause,
            smtc::Event::Next => MediaEvent::Next,
            smtc::Event::Prev => MediaEvent::Prev,
            smtc::Event::Seek(s) => MediaEvent::Seek(s),
        };
        on_event(ev);
    });
    #[cfg(target_os = "linux")]
    mpris::spawn(player.clone(), move |e| {
        let ev = match e {
            mpris::Event::PlayPause => MediaEvent::PlayPause,
            mpris::Event::Play => MediaEvent::Play,
            mpris::Event::Pause => MediaEvent::Pause,
            mpris::Event::Next => MediaEvent::Next,
            mpris::Event::Prev => MediaEvent::Prev,
            mpris::Event::Seek(s) => MediaEvent::Seek(s),
            mpris::Event::SeekBy(s) => MediaEvent::SeekBy(s),
            mpris::Event::Volume(v) => MediaEvent::Volume(v),
            mpris::Event::Repeat(r) => MediaEvent::Repeat(r),
            mpris::Event::Shuffle(on) => MediaEvent::Shuffle(on),
            mpris::Event::Raise => MediaEvent::Raise,
            mpris::Event::Quit => MediaEvent::Quit,
        };
        on_event(ev);
    });
}
