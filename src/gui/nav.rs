//! Навигация по страницам: история переходов, прокрутка и освобождение скрытых экранов.

use std::rc::Rc;

use slint::{Color, ComponentHandle, Image, ModelRc, SharedString};
use yamusic_core::data::net_store::Data;

use crate::platform::sys;

use super::{scroll_memory, with_ctx, App, Classic, Ctx, Page, Theme};
use super::pages::search::SEARCH_TRACK_KIND;

impl Ctx {
    pub(super) fn navigate(self: &Rc<Self>, page: Page, key: Option<String>, remember: bool) {
        self.open_page(page, key, remember, None);
    }

    /// `back` — «Назад» или «Вперёд»: страница встанет, где была.
    pub(super) fn open_page(self: &Rc<Self>, page: Page, key: Option<String>, remember: bool, back: Option<scroll_memory::Spot>) {
        let key = match key {
            Some(k) if page == Page::List && k.strip_prefix("playlist:").and_then(|s| s.strip_suffix(":3")) == Some(self.st.borrow().uid.as_str()) => Some("likes".into()),
            key => key,
        };
        let ui = self.ui();
        let app = ui.global::<App>();
        self.check_pins();
        // Поле ввода старой страницы исчезает вместе с ней и о потере фокуса не сообщает.
        app.set_text_focused(false);
        let from = app.get_page();
        let cur = self.here();
        let moved = cur.0 != page || cur.1 != key;
        if remember {
            let mut st = self.st.borrow_mut();
            if moved && st.nav.history.last().map(|v| &v.0) != Some(&cur) {
                st.nav.history.push((cur, scroll_memory::take(&app)));
                if st.nav.history.len() > 100 {
                    st.nav.history.remove(0);
                }
            }
            st.nav.forward.clear();
        }
        if moved {
            app.set_track_card_open(false);
            app.set_track_about_open(false);
            app.set_eq_open(false);
            app.set_wave_settings_open(false);
            let classic = ui.global::<Classic>();
            classic.set_combo_open(false);
            classic.set_volume_open(false);
            app.set_tip(SharedString::new());
            scroll_memory::show(&app, back);
        }
        if page != Page::List {
            self.images.cancel_pending();
        }
        let size = ui.window().size();
        self.images.set_screen(size.width, size.height);
        app.set_menu_open(false);
        app.set_page(page);
        app.set_hint_open(false);
        app.set_cover_open(false);
        app.set_overview_open(false);
        if from != page {
            self.release_page(from);
        }
        app.set_can_back(!self.st.borrow().nav.history.is_empty());
        app.set_can_forward(!self.st.borrow().nav.forward.is_empty());
        ui.global::<Theme>().set_dark(self.page_dark(page));
        super::shell::sync_titlebar(&ui);
        match page {
            Page::List => {
                if let Some(k) = key {
                    let same = self.st.borrow().list.key.as_deref() == Some(k.as_str());
                    if !same {
                        self.images.cancel_pending();
                        let mut st = self.st.borrow_mut();
                        st.list.key = Some(k);
                        st.list.shown = None;
                        st.list.view.clear();
                        drop(st);
                        self.tracks.set_vec(Vec::new());
                        app.set_list_disks(ModelRc::default());
                        app.set_list_filter(SharedString::new());
                        app.set_list_edit(0);
                        app.set_list_desc_raw(SharedString::new());
                        app.set_list_title(SharedString::new());
                        app.set_list_desc(SharedString::new());
                        app.set_list_meta(SharedString::new());
                        app.set_list_cover(Image::default());
                        app.set_list_label(SharedString::new());
                        app.set_list_label_id(SharedString::new());
                        // Другой подкаст открывается на вкладке «О подкасте», как у оригинала.
                        app.set_list_tab(0);
                        app.set_list_tabs(ModelRc::default());
                        app.set_list_about(ModelRc::default());
                        app.set_list_downloading(false);
                        app.set_list_download_pct(0);
                    }
                }
                self.refresh_list();
            }
            Page::Collection => self.refresh_collection(),
            Page::Search => {
                let text = app.get_search_text();
                let tracks_only = key.as_deref() == Some(SEARCH_TRACK_KIND) && !text.trim().is_empty();
                self.refresh_search();
                if app.get_search_tracks_only() != tracks_only {
                    app.set_search_tracks_only(tracks_only);
                    self.search_now(text.to_string());
                } else {
                    self.refresh_results();
                }
            }
            Page::Artist => {
                if let Some(k) = key {
                    if self.st.borrow().artist.key.as_deref() != Some(k.as_str()) {
                        self.images.cancel_pending();
                        let mut st = self.st.borrow_mut();
                        st.artist.key = Some(k);
                        st.artist.shown = None;
                        drop(st);
                        app.set_ar_name(SharedString::new());
                        app.set_ar_listeners(SharedString::new());
                        app.set_ar_cover(Image::default());
                        app.set_ar_familiar(SharedString::new());
                        app.set_ar_popular(ModelRc::default());
                        for f in [App::set_ar_release, App::set_ar_studio, App::set_ar_albums, App::set_ar_playlists, App::set_ar_compilations, App::set_ar_similar] {
                            f(&app, ModelRc::default());
                        }
                        app.set_ar_tint(Color::from_argb_u8(0, 0, 0, 0));
                    }
                }
                self.refresh_artist();
            }
            Page::Artists => self.refresh_my_artists(),
            Page::Trends | Page::Concerts | Page::Nonmusic => self.refresh_landing(),
            Page::Landing => {
                // Другой лендинг: прежние блоки и заголовок не висят, пока грузится новый скелет.
                let other = key.filter(|k| self.st.borrow().browse.landing_key.as_ref() != Some(k));
                if let Some(k) = &other {
                    self.release_landing();
                    self.st.borrow_mut().browse.landing_key = Some(k.clone());
                }
                if other.is_some() || from != page {
                    app.set_landing_title(SharedString::new());
                }
                self.refresh_landing();
            }
            Page::Chart => self.refresh_chart(),
            Page::History => self.enter_history(),
            Page::Grid => {
                if let Some(k) = key {
                    let previous = self.st.borrow_mut().browse.grid_key.replace(k.clone());
                    if previous.as_ref() != Some(&k) {
                        app.set_grid_label_popular(false);
                    }
                }
                self.refresh_grid();
            }
            Page::Wave if app.get_classic() => self.enter_radio(key),
            _ => {}
        }
    }

    pub(super) fn refresh(self: &Rc<Self>) {
        let said = self.st.borrow().net.as_ref().and_then(|n| n.toast.lock().unwrap().take());
        if let Some((msg, _)) = said {
            self.toast(msg);
        }
        match self.ui().global::<App>().get_page() {
            Page::List => self.refresh_list(),
            Page::Collection => self.refresh_collection(),
            Page::Search => {
                self.refresh_search();
                self.refresh_results();
            }
            Page::Artist => self.refresh_artist(),
            Page::Artists => self.show_my_top(),
            Page::Trends | Page::Concerts | Page::Nonmusic | Page::Landing => self.refresh_landing(),
            Page::Chart => self.refresh_chart(),
            Page::History => self.refresh_history(),
            _ => {}
        }
        if self.ui().global::<App>().get_menu_open() {
            self.load_menu_playlists();
        }
        self.refresh_dialogs();
    }

    pub(super) fn open_target(self: &Rc<Self>, target: &str, title: &str) {
        let (kind, arg) = target.split_once(':').unwrap_or((target, ""));
        match kind {
            "album" | "playlist" | "new-episodes" => self.navigate(Page::List, Some(target.to_string()), true),
            "shelf" | "nm-category" => {
                self.st.borrow_mut().browse.grid_titles.entry(target.to_string()).or_insert_with(|| title.to_string());
                self.navigate(Page::Grid, Some(target.to_string()), true);
            }
            "artist" => self.navigate(Page::Artist, Some(target.to_string()), true),
            // Подборка — сетка её плейлистов; заголовок, пока грузится, — с карточки.
            "tag" | "post" => {
                self.st.borrow_mut().browse.grid_titles.insert(target.to_string(), title.to_string());
                self.navigate(Page::Grid, Some(target.to_string()), true);
            }
            "landing" => self.navigate(Page::Landing, Some(arg.to_string()), true),
            "track" => self.play_track_card(arg),
            _ => {}
        }
    }

    pub(super) fn open_card(self: &Rc<Self>, block: &str, i: usize) {
        match block {
            "chart" => return self.navigate(Page::Chart, None, true),
            "dislikes" => return self.navigate(Page::List, Some("dislikes".into()), true),
            "artist-tracks" => {
                if let Some((id, _)) = self.current_artist() {
                    self.navigate(Page::List, Some(format!("artist-tracks:{id}")), true);
                }
                return;
            }
            "artist-more" => {
                let (x, y) = (self.ui().window().size().width as f32 / self.ui().window().scale_factor() / 2.0, 300.0);
                return self.open_artist_menu(x, y);
            }
            _ => {}
        }
        let card = self.st.borrow().browse.cards.get(block).and_then(|c| c.get(i).cloned());
        if let Some(c) = card {
            self.open_target(&c.target, &c.title);
        }
    }

    /// Современная волна тёмная в любой теме.
    pub(super) fn page_dark(&self, page: Page) -> bool {
        (page == Page::Wave && !self.ui().global::<App>().get_classic()) || self.st.borrow().dark
    }

    /// Где мы сейчас: страница и её ключ — для истории переходов.
    pub(super) fn here(&self) -> (Page, Option<String>) {
        let st = self.st.borrow();
        let ui = self.ui();
        let app = ui.global::<App>();
        match app.get_page() {
            Page::Artist => (Page::Artist, st.artist.key.clone()),
            Page::List => (Page::List, st.list.key.clone()),
            Page::Grid => (Page::Grid, st.browse.grid_key.clone()),
            Page::Landing => (Page::Landing, st.browse.landing_key.clone()),
            Page::Wave => (Page::Wave, st.classic.radio.genre.clone()),
            Page::Search if app.get_search_tracks_only() => (Page::Search, Some(SEARCH_TRACK_KIND.into())),
            p => (p, None),
        }
    }

    pub(super) fn go_back(self: &Rc<Self>) {
        let ui = self.ui();
        let classic = ui.global::<Classic>();
        if ui.global::<App>().get_classic() && classic.get_page_open() {
            classic.invoke_close_pages();
            return;
        }
        let Some((prev, spot)) = self.st.borrow_mut().nav.history.pop() else { return };
        let cur = (self.here(), scroll_memory::take(&ui.global::<App>()));
        self.st.borrow_mut().nav.forward.push(cur);
        self.open_page(prev.0, prev.1, false, Some(spot));
    }

    pub(super) fn go_forward(self: &Rc<Self>) {
        let Some((next, spot)) = self.st.borrow_mut().nav.forward.pop() else { return };
        let cur = (self.here(), scroll_memory::take(&self.ui().global::<App>()));
        self.st.borrow_mut().nav.history.push(cur);
        self.open_page(next.0, next.1, false, Some(spot));
    }

    /// Ушли со страницы: отдать её модели и обложки. Данные остаются в кэше сети,
    /// при возврате страница собирается заново.
    pub(super) fn release_page(&self, page: Page) {
        if page == Page::Wave {
            self.release_radio();
        }
        let ui = self.ui();
        let app = ui.global::<App>();
        let mut st = self.st.borrow_mut();
        match page {
            Page::List => {
                st.list.shown = None;
                st.list.view.clear();
                drop(st);
                self.tracks.set_vec(Vec::new());
                app.set_list_disks(ModelRc::default());
                app.set_list_cover(Image::default());
                app.set_list_artist_cover(Image::default());
            }
            Page::Artist => {
                st.artist.shown = None;
                drop(st);
                app.set_ar_cover(Image::default());
                app.set_ar_popular(ModelRc::default());
                for f in [App::set_ar_release, App::set_ar_studio, App::set_ar_albums, App::set_ar_playlists, App::set_ar_compilations, App::set_ar_similar] {
                    f(&app, ModelRc::default());
                }
            }
            Page::Search => {
                st.search.shown = None;
                st.search.results_shown = None;
                drop(st);
                for f in [App::set_search_mixes, App::set_search_missed, App::set_search_newpl, App::set_search_history, App::set_sr_artists, App::set_sr_albums, App::set_sr_playlists] {
                    f(&app, ModelRc::default());
                }
                app.set_search_chart(ModelRc::default());
                app.set_search_history_rows(ModelRc::default());
                app.set_sr_tracks(ModelRc::default());
            }
            Page::Collection => {
                st.collection.shown = None;
                drop(st);
                app.set_likes_cover(Image::default());
                app.set_likes_preview(ModelRc::default());
                app.set_top_artists(ModelRc::default());
                app.set_playlists(ModelRc::default());
                app.set_albums(ModelRc::default());
            }
            Page::Trends | Page::Concerts | Page::Nonmusic | Page::Landing => {
                drop(st);
                self.release_landing();
            }
            Page::Chart => {
                drop(st);
                self.release_chart();
            }
            Page::History => {
                drop(st);
                self.release_history();
            }
            Page::Artists => {
                drop(st);
                app.set_top_artists(ModelRc::default());
                app.set_my_artists(ModelRc::default());
            }
            Page::Grid => {
                st.browse.cards.remove("label-releases");
                st.browse.cards.remove("label-artists");
                st.browse.cards.remove("grid");
                st.browse.grid.clear();
                drop(st);
                app.set_grid_cards(ModelRc::default());
                app.set_grid_label_releases(ModelRc::default());
                app.set_grid_label_artists(ModelRc::default());
            }
            _ => {}
        }
        self.images.trim();
        if self.lite.get() {
            sys::release_memory();
        }
    }
}

/// Привязать колбэки навигации, бокового меню и просмотра обложки.
pub(super) fn bind(app: &App) {
    app.on_navigate(|page| with_ctx(|c| c.navigate(page, None, true)));
    app.on_go_back(|| with_ctx(|c| c.go_back()));
    app.on_go_forward(|| with_ctx(|c| c.go_forward()));
    app.on_toast_reveal(|| with_ctx(|c| sys::reveal_file(&c.ui().global::<App>().get_toast_path())));
    app.on_toast_open(|collection| {
        with_ctx(|c| {
            if collection {
                c.navigate(Page::Collection, None, true);
            } else {
                let target = c.ui().global::<App>().get_toast_target().to_string();
                c.navigate(Page::List, Some(target), true);
            }
        })
    });
    app.on_open_url(|url| sys::open_url(&url));
    app.on_open_card(|block, i| with_ctx(|c| c.open_card(&block, i.max(0) as usize)));
    app.on_toggle_navbar(|| {
        with_ctx(|c| {
            let ui = c.ui();
            let app = ui.global::<App>();
            let v = !app.get_nav_collapsed();
            app.set_nav_collapsed(v);
            let mut st = c.st.borrow_mut();
            st.cfg.navbar_collapsed = v;
            st.cfg.save();
        })
    });
    app.on_open_cover(|what| {
        with_ctx(|c| {
            let uri = match what.as_str() {
                "artist" => c.st.borrow().artist.shown.clone().and_then(|d| match &*d {
                    Data::Artist(a) => a.cover.clone(),
                    _ => None,
                }),
                _ => c.list().and_then(|d| match &*d {
                    Data::List(l) => l.covers.first().cloned(),
                    _ => None,
                }),
            };
            let Some(uri) = uri else { return };
            let ui = c.ui();
            let app = ui.global::<App>();
            app.set_cover_view(Image::default());
            app.set_cover_open(true);
            let size = c.size_for(600.0);
            let w = c.ui.clone();
            c.images.get(&yamusic_core::api::pic(&uri, size), size, move |img| {
                if let Some(ui) = w.upgrade() {
                    ui.global::<App>().set_cover_view(img.clone());
                }
            });
        })
    });
}
