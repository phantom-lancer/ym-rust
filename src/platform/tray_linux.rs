//! Значок в области уведомлений на Linux (StatusNotifierItem через ksni).

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{StandardItem, SubMenu};
use ksni::{Icon, MenuItem, OfflineReason, ToolTip, Tray};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use yamusic_core::config::log;

const APP_ID: &str = "yamusic-rs";

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Event {
    Toggle,
    Show,
    PlayPause,
    Prev,
    Next,
    Updates,
    Terms,
    Recommendations,
    Support,
    Quit,
}

/// Состояние пунктов меню трея: окно спрятано, играет ли трек, доступны ли переключения.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct MenuState {
    pub minimized: bool,
    pub playing: bool,
    pub can_prev: bool,
    pub can_next: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct Labels {
    toggle: String,
    updates: String,
    play_pause: String,
    prev: String,
    next: String,
    about: String,
    terms: String,
    recommendations: String,
    support: String,
    quit: String,
}

impl Labels {
    fn for_state(s: MenuState) -> Self {
        let tr = crate::i18n::tr;
        Self {
            toggle: tr(if s.minimized { "Развернуть" } else { "Свернуть" }),
            updates: tr("Проверить обновления"),
            play_pause: tr(if s.playing { "Пауза" } else { "Воспроизведение" }),
            prev: tr("Предыдущая песня"),
            next: tr("Следующая песня"),
            about: tr("О приложении"),
            terms: tr("Пользовательское соглашение"),
            recommendations: tr("Правила рекомендаций"),
            support: tr("Чат с поддержкой"),
            quit: tr("Закрыть приложение"),
        }
    }
}

struct LinuxTray {
    icons: Vec<Icon>,
    state: MenuState,
    labels: Labels,
}

struct TrayHost {
    handle: Handle<LinuxTray>,
    on_event: Rc<dyn Fn(Event)>,
    state: Box<dyn Fn() -> MenuState>,
    last_state: MenuState,
    last_labels: Labels,
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static TRAY: RefCell<Option<TrayHost>> = const { RefCell::new(None) };
}

fn emit(e: Event) {
    let _ = slint::invoke_from_event_loop(move || {
        let f = TRAY.with(|t| t.borrow().as_ref().map(|t| t.on_event.clone()));
        if let Some(f) = f {
            f(e);
        }
    });
}

fn load_icon(png: &[u8]) -> Option<Icon> {
    let img = image::load_from_memory(png).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    let mut data = img.into_raw();
    for px in data.as_chunks_mut::<4>().0 {
        px.rotate_right(1);
    }
    Some(Icon { width: w as i32, height: h as i32, data })
}

fn load_icons() -> Vec<Icon> {
    [
        include_bytes!("../../packaging/icons/32.png").as_slice(),
        include_bytes!("../../packaging/icons/64.png").as_slice(),
    ]
    .into_iter()
    .filter_map(load_icon)
    .collect()
}

impl Tray for LinuxTray {
    fn id(&self) -> String {
        APP_ID.into()
    }

    fn title(&self) -> String {
        env!("APP_NAME").into()
    }

    fn icon_name(&self) -> String {
        APP_ID.into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        self.icons.clone()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip { title: env!("APP_NAME").into(), ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        emit(Event::Toggle);
    }

    fn watcher_online(&self) {
        ACTIVE.store(true, Ordering::Relaxed);
        log("трей снова доступен");
    }

    fn watcher_offline(&self, reason: OfflineReason) -> bool {
        ACTIVE.store(false, Ordering::Relaxed);
        log(format!("трей отключился: {reason:?}"));
        true
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, enabled: bool, e: Event| -> MenuItem<Self> {
            StandardItem {
                label: label.into(),
                enabled,
                activate: Box::new(move |_| emit(e)),
                ..Default::default()
            }
            .into()
        };
        vec![
            item(&self.labels.toggle, true, Event::Toggle),
            item(&self.labels.updates, true, Event::Updates),
            MenuItem::Separator,
            item(&self.labels.play_pause, true, Event::PlayPause),
            item(&self.labels.prev, self.state.can_prev, Event::Prev),
            item(&self.labels.next, self.state.can_next, Event::Next),
            MenuItem::Separator,
            SubMenu {
                label: self.labels.about.clone(),
                submenu: vec![
                    item(&self.labels.terms, true, Event::Terms),
                    item(&self.labels.recommendations, true, Event::Recommendations),
                    item(&self.labels.support, true, Event::Support),
                ],
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            item(&self.labels.quit, true, Event::Quit),
        ]
    }
}

/// Зарегистрировать значок в StatusNotifierWatcher. Без него работает без трея.
pub fn install(on_event: impl Fn(Event) + 'static, state: impl Fn() -> MenuState + 'static) {
    let initial = state();
    let labels = Labels::for_state(initial);
    let tray = LinuxTray { icons: load_icons(), state: initial, labels: labels.clone() };
    let flatpak = std::path::Path::new("/.flatpak-info").exists();
    match tray.disable_dbus_name(flatpak).spawn() {
        Ok(handle) => {
            ACTIVE.store(true, Ordering::Relaxed);
            TRAY.with(|t| {
                *t.borrow_mut() = Some(TrayHost {
                    handle,
                    on_event: Rc::new(on_event),
                    state: Box::new(state),
                    last_state: initial,
                    last_labels: labels,
                });
            });
        }
        Err(e) => {
            ACTIVE.store(false, Ordering::Relaxed);
            log(format!("трей недоступен: {e}"));
        }
    }
}

/// Доступен ли значок в системном трее.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Обновить пункты меню, если состояние окна, плеера или языка изменилось.
pub fn refresh() {
    if !active() {
        return;
    }
    TRAY.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let Some(t) = guard.as_mut() else { return };
        let state = (t.state)();
        let labels = Labels::for_state(state);
        if state == t.last_state && labels == t.last_labels {
            return;
        }
        t.last_state = state;
        t.last_labels = labels.clone();
        t.handle.update(move |tray| {
            tray.state = state;
            tray.labels = labels;
        });
    });
}

/// Снять значок из трея перед выходом.
pub fn remove() {
    ACTIVE.store(false, Ordering::Relaxed);
    let Some(t) = TRAY.with(|t| t.borrow_mut().take()) else { return };
    t.handle.shutdown().wait();
}
