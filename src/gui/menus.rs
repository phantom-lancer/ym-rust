//! Контекстные меню трека, списка и исполнителя, шаринг и HTML-код плеера.

use std::rc::Rc;
use std::sync::atomic::Ordering;

use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use yamusic_core::api::{target, Named, Playlist, Track};
use yamusic_core::api::links::{iframe_code, owner_link, track_link};
use yamusic_core::config::log;
use yamusic_core::data::net_store::{Data, Net};
use yamusic_core::player::{Cmd, ListKind, Repeat, Source};

use crate::platform::sys;

use super::{classic, playlist_cards, with_ctx, App, Ctx, Icons, MenuEntry, Page};

/// Исполнители трека для меню: за составным идут его части, как в ArtistItem оригинала.
fn menu_artists(t: &Track) -> Vec<&Named> {
    fn push<'a>(list: &'a [Named], out: &mut Vec<&'a Named>) {
        for a in list {
            if !a.id.is_empty() {
                out.push(a);
            }
            push(&a.decomposed, out);
        }
    }
    let mut out = Vec::new();
    push(&t.artist_list, &mut out);
    out
}

/// Тост вставки в очередь (`play-queue.*-will-be-played-next/-last`): название без кавычек,
/// у оригинала оно выделено жирным.
fn queue_toast(what: &str, title: &str, next: bool) -> String {
    let made = if what == "Глава" { "добавлена" } else { "добавлен" };
    let place = if next { "в начало" } else { "в конец" };
    format!("{what} {title} {made} {place} очереди")
}

impl Ctx {
    pub(super) fn menu_entry(&self, id: &str, text: &str, icon: Image, submenu: bool) -> MenuEntry {
        MenuEntry { id: id.into(), text: crate::i18n::tr(text).into(), icon, submenu, ..Default::default() }
    }

    fn open_track_menu(self: &Rc<Self>, x: f32, y: f32) {
        let Some(t) = self.player.state().track else { return };
        self.open_menu_for(t, x, y, false);
    }

    pub(super) fn open_menu_for(self: &Rc<Self>, t: Track, x: f32, y: f32, below: bool) {
        let ui = self.ui();
        let icons = ui.global::<Icons>();
        let liked = self.player.is_liked(&t.id);
        let current = self.player.state().track.is_some_and(|c| c.id == t.id);
        let classic = ui.global::<App>().get_classic();
        let mut items = vec![
            self.menu_entry("like", if liked { "Удалить из «Мне нравится»" } else { "Нравится" }, if liked { icons.get_m_liked() } else { icons.get_m_like() }, false),
            self.menu_entry("trailer", "Трейлер", icons.get_m_trailer(), false),
            self.menu_entry("vibe", "Моя волна по треку", icons.get_m_vibe(), false),
            self.menu_entry("download", "Скачать", icons.get_m_download(), false),
            self.menu_entry("next", "Играть следующим", icons.get_m_play_next(), false),
            self.menu_entry("last", "Добавить в конец очереди", icons.get_m_play_last(), false),
        ];
        // Дизлайк снимается из меню любого трека, например в «Моих дизлайках» (#127).
        let disliked = if current { self.player.state().disliked } else { self.player.is_disliked(&t.id) };
        items.push(if disliked {
            self.menu_entry("dislike", "Убрать из «Не нравится»", icons.get_m_disliked(), false)
        } else {
            self.menu_entry("dislike", "Не нравится", icons.get_m_dislike(), false)
        });
        if current {
            items.push(self.menu_entry("queue", "Открыть очередь", icons.get_m_queue(), false));
        }
        items.push(self.menu_entry("playlist", "Добавить в плейлист", icons.get_m_add_playlist(), true));
        if t.lyrics && (current || classic) {
            items.push(self.menu_entry("lyrics", "Показать текст песни", icons.get_m_lyrics(), false));
        }
        items.push(self.menu_entry("share", "Поделиться", icons.get_m_share(), true));
        if t.album_id.is_some() {
            items.push(self.menu_entry("album", "Перейти к альбому", icons.get_m_album(), false));
        }
        // Как у оригинала (818-…js, модуль 33139): если исполнителей вместе с частями составных
        // больше одного, «Перейти к исполнителям» открывает подменю с ними.
        let artists = menu_artists(&t);
        if artists.len() > 1 {
            self.set_menu_artists(&artists);
            items.push(self.menu_entry("artists", "Перейти к исполнителям", icons.get_m_artist(), true));
        } else if !artists.is_empty() {
            items.push(self.menu_entry("artist", "Перейти к исполнителю", icons.get_m_artist(), false));
        }
        // Заголовок по типу (`track-modal.*-title`): глава, выпуск или трек.
        let about = if t.is_chapter() { "О главе" } else if t.is_episode() { "О выпуске" } else { "О треке" };
        items.push(self.menu_entry("info", about, icons.get_m_info(), false));
        items.push(self.menu_entry("complain", "Сообщить о проблеме", icons.get_m_complain(), false));
        if classic {
            let removable = below && ui.global::<App>().get_page() == Page::List && self.own_playlist().is_some();
            let place = if below { classic::Place::Row } else { classic::Place::Player };
            classic::track_menu(&mut items, &t, place, liked, removable);
        }
        self.st.borrow_mut().menu.track = Some(t);
        self.show_menu(items, x, y, below);
        self.load_menu_playlists();
    }

    /// Меню «…» под волной (`VibeContextMenu` оригинала): закреп, повтор, звук и переходы.
    fn open_vibe_menu(self: &Rc<Self>, x: f32, y: f32) {
        let s = self.player.state();
        let Some(t) = s.track.clone() else { return };
        let ui = self.ui();
        let icons = ui.global::<Icons>();
        let mut items = Vec::new();
        // Закреп здесь, только когда его нет в меню челки.
        if let Source::Seed { station, .. } = &s.source {
            if !ui.global::<App>().get_wave_menu() {
                let pinned = self.is_pinned(&format!("station:{station}"));
                let (text, icon) = if pinned { ("Открепить Мою волну", icons.get_m_pin_filled()) } else { ("Закрепить Мою волну", icons.get_m_pin()) };
                items.push(self.menu_entry("wave-pin", text, icon, false));
            }
        }
        if !t.is_nonmusic() {
            items.push(self.menu_entry("vibe", "Моя волна по треку", icons.get_m_vibe(), false));
        }
        let repeat_icon = if s.repeat == Repeat::One { icons.get_m_repeat_one() } else { icons.get_m_repeat() };
        let repeat = MenuEntry { divider: !items.is_empty(), lit: s.repeat != Repeat::Off, ..self.menu_entry("wave-repeat", "Повторять", repeat_icon, false) };
        items.push(repeat);
        if t.lyrics {
            items.push(self.menu_entry("lyrics", "Показать текст песни", icons.get_m_sync_lyrics(), false));
        }
        items.push(self.menu_entry("queue", "Открыть очередь", icons.get_m_queue(), false));
        items.push(self.menu_entry("wave-sound", "Настройки звука", icons.get_m_settings(), false));
        items.push(MenuEntry { divider: true, ..self.menu_entry("playlist", "Добавить в плейлист", icons.get_m_add_playlist(), true) });
        items.push(self.menu_entry("share", "Поделиться", icons.get_m_share(), true));
        if t.album_id.is_some() {
            items.push(self.menu_entry("album", "Перейти к альбому", icons.get_m_album(), false));
        }
        let artists = menu_artists(&t);
        if artists.len() > 1 {
            self.set_menu_artists(&artists);
            items.push(self.menu_entry("artists", "Перейти к исполнителям", icons.get_m_artist(), true));
        } else if !artists.is_empty() {
            items.push(self.menu_entry("artist", "Перейти к исполнителю", icons.get_m_artist(), false));
        }
        self.st.borrow_mut().menu.track = Some(t);
        self.show_menu(items, x, y, false);
        self.load_menu_playlists();
    }

    /// Подменю «Перейти к исполнителям»: имена и круглые аватарки 24 px (ArtistItem оригинала).
    fn set_menu_artists(self: &Rc<Self>, artists: &[&Named]) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let names: Vec<SharedString> = artists.iter().map(|a| a.name.as_str().into()).collect();
        app.set_menu_artists(ModelRc::from(Rc::new(VecModel::from(names))));
        let covers = Rc::new(VecModel::from(vec![Image::default(); artists.len()]));
        app.set_menu_artist_covers(ModelRc::from(covers.clone()));
        let size = self.size_for(24.0);
        for (i, a) in artists.iter().enumerate() {
            if let Some(cover) = &a.cover {
                let covers = covers.clone();
                self.images.get(&yamusic_core::api::pic(cover, size), size, move |img| covers.set_row_data(i, img.clone()));
            }
        }
    }

    /// Исполнители играющего трека под заголовком волны; одного открывает сразу.
    fn open_current_artists(self: &Rc<Self>, x: f32, y: f32) {
        let Some(t) = self.player.state().track else { return };
        let artists = menu_artists(&t);
        if artists.len() < 2 {
            if let Some(a) = artists.first() {
                self.navigate(Page::Artist, Some(target::artist(&a.id)), true);
            }
            return;
        }
        self.set_menu_artists(&artists);
        let items = artists
            .iter()
            .enumerate()
            .map(|(i, a)| MenuEntry { id: format!("go-artist:{i}").into(), text: a.name.as_str().into(), ..Default::default() })
            .collect();
        self.st.borrow_mut().menu.track = Some(t);
        self.show_menu(items, x, y, true);
        self.ui().global::<App>().set_menu_avatars(true);
    }

    /// Меню «…» в шапке альбома или плейлиста.
    fn open_list_menu(self: &Rc<Self>, x: f32, y: f32) {
        let Some(data) = self.list() else { return };
        let Data::List(l) = &*data else { return };
        let ui = self.ui();
        let icons = ui.global::<Icons>();
        let app = ui.global::<App>();
        let pinned = self.list_target().is_some_and(|t| self.is_pinned(&t));
        let liked = app.get_list_liked();
        let likes = l.kind == ListKind::Likes;
        let mut items = vec![self.menu_entry(
            "list-pin",
            if pinned { "Открепить" } else { "Закрепить" },
            if pinned { icons.get_m_unpin() } else { icons.get_m_pin() },
            false,
        )];
        if app.get_classic() && !likes && !l.tracks.is_empty() {
            items.push(self.menu_entry("list-shuffle", "Перемешать", icons.get_m_vibe(), false));
        }
        if !likes && !app.get_list_own() {
            items.push(self.menu_entry(
                "list-like",
                playlist_cards::like_label(l.album.as_ref().map(|a| a.kind.as_str()), liked),
                if liked { icons.get_m_liked() } else { icons.get_m_like() },
                false,
            ));
        }
        if !likes {
            items.push(self.menu_entry("list-trailer", "Трейлер", icons.get_m_trailer(), false));
        }
        if l.playlist.is_some() || l.album.is_some() || likes {
            let vibe = if l.album.is_some() { "Моя волна по альбому" } else { "Моя волна по плейлисту" };
            items.push(self.menu_entry("list-vibe", vibe, icons.get_m_vibe(), false));
        }
        // Как у оригинала (модули 98390 и 23942): только когда что-то играет и это не волна —
        // в генеративный контекст список не вставить.
        let s = self.player.state();
        if !l.tracks.is_empty() && s.track.is_some() && s.source.station().is_none() {
            items.push(self.menu_entry("list-next", "Играть следующим", icons.get_m_play_next(), false));
            items.push(self.menu_entry("list-last", "Добавить в конец очереди", icons.get_m_play_last(), false));
        }
        if !l.tracks.is_empty() {
            items.push(self.menu_entry("list-playlist", "Добавить в плейлист", icons.get_m_add_playlist(), true));
        }
        if self.st.borrow().download_stop().is_some() {
            items.push(self.menu_entry("list-download-stop", "Отменить скачивание", icons.get_m_download(), false));
        } else if !l.tracks.is_empty() && !likes {
            // У «Мне нравится» скачивание вынесено кнопкой в шапку.
            items.push(self.menu_entry("list-download", "Скачать", icons.get_m_download(), false));
        }
        items.push(self.menu_entry("list-share", "Поделиться", icons.get_m_share(), true));
        if app.get_list_own() {
            items.push(self.menu_entry("list-rename", "Изменить название", icons.get_pencil(), false));
            let desc = if app.get_list_desc_raw().is_empty() { "Добавить описание" } else { "Изменить описание" };
            items.push(self.menu_entry("list-describe", desc, icons.get_edit(), false));
            let poster = if app.get_list_cover().size().width > 0 { "Изменить обложку" } else { "Добавить обложку" };
            items.push(self.menu_entry("list-cover", poster, icons.get_upload(), false));
            items.push(self.menu_entry("list-delete", "Удалить плейлист", icons.get_bucket_small(), false));
        }
        if likes || app.get_list_own() {
            let private = if likes { self.st.borrow().likes_private } else { l.playlist.as_ref().is_some_and(|p| p.private) };
            items.push(MenuEntry {
                toggle: true,
                checked: private,
                ..self.menu_entry("list-private", "Приватный плейлист", icons.get_m_private(), false)
            });
        }
        // Без трека menu_playlist добавит весь открытый список.
        self.st.borrow_mut().menu.track = None;
        self.show_menu(items, x, y, true);
        self.load_menu_playlists();
    }

    /// Ссылка на открытый список или код для вставки на сайт.
    fn list_link(&self, html: bool) -> Option<String> {
        let data = self.list()?;
        let Data::List(l) = &*data else { return None };
        let uid = self.st.borrow().uid.clone();
        let (page, frame) = match (&l.playlist, &l.album) {
            (Some(p), _) => {
                let owner = if p.login.is_empty() { &p.uid } else { &p.login };
                (format!("users/{owner}/playlists/{}", p.kind), format!("playlist/{owner}/{}", p.kind))
            }
            (_, Some(a)) => (format!("album/{}", a.id), format!("album/{}", a.id)),
            _ => (format!("users/{uid}/playlists/3"), format!("playlist/{uid}/3")),
        };
        let url = format!("https://music.yandex.ru/{page}");
        if !html {
            return Some(url);
        }
        // Подпись — `setListenMessage` оригинала: у альбома после названия ссылка на первого
        // исполнителя (у сборника — ничего), у плейлиста — на владельца, а без имени или логина
        // владельца подпись пустая. Размер 614 × 556 — `dm` оригинала.
        let link = format!("<a href=\"{url}\">{}</a>", l.title);
        let msg = match (&l.playlist, &l.album) {
            (Some(p), _) => owner_link(&link, &p.owner, &p.login),
            (_, Some(a)) => match a.artist_list.first().filter(|n| !n.various && !n.id.is_empty()) {
                Some(n) => format!("{link} — <a href=\"https://music.yandex.ru/artist/{}\">{}</a>", n.id, n.name),
                None => link,
            },
            _ => {
                let ui = self.ui();
                owner_link(&link, &ui.global::<App>().get_login(), &self.player.state().login)
            }
        };
        Some(iframe_code(&frame, 614, 556, &msg))
    }

    pub(super) fn open_artist_menu(self: &Rc<Self>, x: f32, y: f32) {
        let ui = self.ui();
        let icons = ui.global::<Icons>();
        let disliked = self.current_artist().is_some_and(|(id, _)| self.st.borrow().artist.disliked.as_ref().is_some_and(|d| d.contains(&id)));
        let items = vec![
            self.menu_entry("artist-vibe", "Моя волна по исполнителю", icons.get_m_vibe(), false),
            if disliked {
                self.menu_entry("artist-dislike", "Убрать из «Не нравится»", icons.get_m_disliked(), false)
            } else {
                self.menu_entry("artist-dislike", "Не нравится", icons.get_m_dislike(), false)
            },
            self.menu_entry("artist-share", "Поделиться", icons.get_m_share(), false),
        ];
        let below = ui.global::<App>().get_classic();
        self.show_menu(items, x, y, below);
    }

    /// Меню у курсора: «Копировать» для выделенного текста или «Скопировать изображение».
    fn open_copy_menu(self: &Rc<Self>, image: Option<Image>) {
        let (item, width) = if image.is_some() {
            (self.menu_entry("copy-image", "Скопировать изображение", Image::default(), false), 260.0)
        } else {
            (self.menu_entry("copy-text", "Копировать", Image::default(), false), 200.0)
        };
        self.st.borrow_mut().menu.image = image;
        let at = super::keys::cursor();
        self.show_menu(vec![item], at.x + width / 2.0, at.y, true);
        self.ui().global::<App>().set_menu_width(width);
    }

    /// Скопировать выделенный текст: Ctrl+C тексту, у которого фокус.
    fn copy_selection(&self) {
        use slint::platform::{Key, WindowEvent};
        let ui = self.ui();
        let window = ui.window();
        let (ctrl, c) = (SharedString::from(Key::Control), SharedString::from("c"));
        window.dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
        window.dispatch_event(WindowEvent::KeyPressed { text: c.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text: c });
        window.dispatch_event(WindowEvent::KeyReleased { text: ctrl });
    }

    fn copy_image(&self) {
        let Some(image) = self.st.borrow_mut().menu.image.take() else { return };
        if let Some(px) = image.to_rgba8() {
            sys::copy_image(px.width(), px.height(), px.as_bytes());
        } else if let Some(px) = image.to_rgb8() {
            let rgba: Vec<u8> = px.as_bytes().as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
            sys::copy_image(px.width(), px.height(), &rgba);
        }
    }

    pub(super) fn show_menu(&self, items: Vec<MenuEntry>, x: f32, y: f32, below: bool) {
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_menu_width(275.0);
        app.set_menu_themed(app.get_page() != Page::Wave && !app.get_fullscreen());
        let mut items = if app.get_classic() { classic::menu(items) } else { items };
        let mut height = 0.0;
        for m in &mut items {
            // Черта — 1 px и по 6 px сверху и снизу (`--ym-spacer-size-xxs`).
            if m.divider {
                height += 13.0;
            }
            m.y = height;
            height += 36.0;
        }
        app.set_menu_height(height);
        app.set_menu_below(below);
        app.set_menu_avatars(false);
        app.set_menu_items(ModelRc::from(Rc::new(VecModel::from(items))));
        app.set_menu_x(x);
        app.set_menu_y(y);
        app.set_submenu_open(-1);
        app.set_menu_open(true);
    }

    pub(super) fn load_menu_playlists(self: &Rc<Self>) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let uid = self.st.borrow().uid.clone();
        if let Some(Ok(data)) = net.get("playlists") {
            if let Data::Playlists(pls) = &*data {
                let own: Vec<Playlist> = pls.iter().filter(|p| p.uid == uid).cloned().collect();
                let names: Vec<SharedString> = own.iter().map(|p| SharedString::from(p.title.as_str())).collect();
                let ui = self.ui();
                let app = ui.global::<App>();
                app.set_menu_playlist_has(ModelRc::from(Rc::new(VecModel::from(vec![false; own.len()]))));
                app.set_menu_playlists(ModelRc::from(Rc::new(VecModel::from(names))));
                let kinds: Vec<String> = own.iter().map(|p| p.kind.clone()).collect();
                self.st.borrow_mut().menu.playlists = own;
                if let Some(t) = self.st.borrow().menu.track.clone() {
                    Self::mark_menu_playlists(net, uid, kinds, t.id);
                }
            }
        }
    }

    /// Галочки у плейлистов, где трек уже есть.
    fn mark_menu_playlists(net: Net, uid: String, kinds: Vec<String>, track_id: String) {
        std::thread::spawn(move || {
            let has = match net.api.playlists_with_track(&uid, &kinds, &track_id) {
                Ok(has) => has,
                Err(e) => return log(format!("плейлисты с треком {track_id}: {e}")),
            };
            let _ = slint::invoke_from_event_loop(move || {
                with_ctx(|c| {
                    let st = c.st.borrow();
                    if st.menu.track.as_ref().is_none_or(|t| t.id != track_id) {
                        return;
                    }
                    let marks: Vec<bool> = st.menu.playlists.iter().map(|p| has.contains(&p.kind)).collect();
                    c.ui().global::<App>().set_menu_playlist_has(ModelRc::from(Rc::new(VecModel::from(marks))));
                });
            });
        });
    }

    fn menu_action(self: &Rc<Self>, id: &str) {
        match id {
            "copy-text" => return self.copy_selection(),
            "copy-image" => return self.copy_image(),
            "wave-pin" => return self.wave_menu_action("pin"),
            "wave-repeat" => return self.ui().global::<App>().invoke_cycle_repeat(),
            "wave-sound" => return self.ui().global::<App>().set_eq_open(true),
            _ => {}
        }
        if let Some(action) = id.strip_prefix("playlist-card-") {
            self.playlist_card_menu_action(action);
            return;
        }
        if let Some(sort) = id.strip_prefix("classic-sort:") {
            return self.classic_sort(sort);
        }
        if matches!(id, "label-sort-popular" | "label-sort-date") {
            let ui = self.ui();
            let app = ui.global::<App>();
            let by_popularity = id == "label-sort-popular";
            if app.get_page() == Page::Grid && app.get_grid_label_sortable()
                && app.get_grid_label_popular() != by_popularity {
                app.set_grid_label_popular(by_popularity);
                self.refresh_grid();
            }
            return;
        }
        if let Some(room) = id.strip_prefix("vibe-room-exit:") {
            let Some(net) = self.st.borrow().net.clone() else { return };
            let room = room.to_owned();
            std::thread::spawn(move || match net.api.exit_vibe_room(&room) {
                Ok(()) => net.refresh("collection"),
                Err(e) => net.say(format!("Не удалось покинуть Мою волну для двоих: {e}")),
            });
            return;
        }
        if let Some(target) = id.strip_prefix("unpin:") {
            if self.is_pinned(target) { self.toggle_pin(target.to_owned()); }
            return;
        }
        if let Some(rest) = id.strip_prefix("artist-") {
            let Some((aid, name)) = self.current_artist() else { return };
            match rest {
                "vibe" => {
                    self.player.send(Cmd::Wave(Source::Seed { station: target::artist(&aid), header: "Моя волна по исполнителю".into(), title: name }));
                    self.start();
                }
                "dislike" => self.toggle_artist_dislike(aid, name),
                "share" => {
                    sys::copy_text(&format!("https://music.yandex.ru/artist/{aid}"));
                    self.toast("Ссылка скопирована");
                }
                _ => {}
            }
            return;
        }
        if let Some(rest) = id.strip_prefix("chart-") {
            self.chart_menu_action(rest);
            return;
        }
        if let Some(rest) = id.strip_prefix("list-") {
            match rest {
                "shuffle" => self.shuffle_header(),
                "pin" => {
                    if let Some(t) = self.list_target() {
                        self.toggle_pin(t);
                    }
                }
                "like" => self.list_like(),
                // Альбом или плейлист целиком в очередь (модуль 98158), тост с обложкой списка.
                "next" | "last" => {
                    let Some(data) = self.list() else { return };
                    let Data::List(l) = &*data else { return };
                    if l.tracks.is_empty() {
                        return;
                    }
                    let next = rest == "next";
                    let what = if l.album.is_some() { "Альбом" } else { "Плейлист" };
                    self.player.send(Cmd::Enqueue { tracks: l.tracks.clone(), next });
                    self.toast_with_cover(queue_toast(what, &l.title, next), l.covers.first().map(|c| c.as_str()));
                }
                "trailer" => self.ui().global::<App>().invoke_list_trailer(),
                "download" => self.ui().global::<App>().invoke_list_download(),
                "download-stop" => {
                    if let Some(stop) = self.st.borrow().download_stop() {
                        stop.store(true, Ordering::Relaxed);
                    }
                }
                "vibe" => {
                    let Some(data) = self.list() else { return };
                    let Data::List(l) = &*data else { return };
                    let (station, header) = match (&l.playlist, &l.album) {
                        (Some(p), _) => (p.seed(), "Моя волна по плейлисту"),
                        (_, Some(a)) => (target::album(&a.id), "Моя волна по альбому"),
                        _ if l.kind == ListKind::Likes => {
                            let uid = self.st.borrow().uid.clone();
                            if uid.is_empty() {
                                return;
                            }
                            (format!("playlist:{uid}_3"), "Моя волна по плейлисту")
                        }
                        _ => return,
                    };
                    self.player.send(Cmd::Wave(Source::Seed { station, header: header.into(), title: l.title.clone() }));
                    self.start();
                }
                "private" => self.toggle_list_private(),
                "rename" | "describe" | "delete" if self.ui().global::<App>().get_classic() => self.open_prompt(rest),
                "playlist" if self.ui().global::<App>().get_classic() => {
                    let Some(data) = self.list() else { return };
                    let Data::List(l) = &*data else { return };
                    self.open_picker(l.tracks.clone(), l.title.clone());
                }
                "rename" => self.ui().global::<App>().set_list_edit_request(1),
                "describe" => self.ui().global::<App>().set_list_edit_request(2),
                "cover" => self.list_change_cover(),
                "delete" => self.list_delete(),
                "share-link" | "share-html" => {
                    if let Some(s) = self.list_link(rest == "share-html") {
                        sys::copy_text(&s);
                        self.toast(if rest == "share-html" { "HTML-код скопирован" } else { "Ссылка скопирована" });
                    }
                }
                _ => {}
            }
            return;
        }
        let Some(t) = self.st.borrow().menu.track.clone() else { return };
        let net = self.st.borrow().net.clone();
        match id {
            "like" | "unlike" => self.like(t),
            "trailer" => self.play_trailer(format!("tracks/{}", t.id)),
            "vibe" => {
                self.player.send(Cmd::Wave(Source::Seed { station: format!("track:{}", t.id), header: "Моя волна по треку".into(), title: t.title.clone() }));
                self.start();
            }
            "download" => self.download_track(t),
            "next" | "last" => {
                let next = id == "next";
                let what = if t.is_episode() { "Выпуск" } else if t.is_chapter() { "Глава" } else { "Трек" };
                let msg = queue_toast(what, &t.title, next);
                let cover = t.cover.clone();
                self.player.send(Cmd::Enqueue { tracks: vec![t], next });
                self.toast_with_cover(msg, cover.as_deref());
            }
            "dislike" if self.player.state().track.is_some_and(|c| c.id == t.id) => self.dislike(),
            "dislike" => {
                self.player.send(Cmd::DislikeTrack(t, Some(Box::new(move |track, added, result| {
                    let Some(net) = net.filter(|_| result.is_ok()) else { return };
                    if added { net.dislike_saved(track) } else { net.forget("dislikes") }
                }))));
            }
            "lyrics" if self.ui().global::<App>().get_classic() => self.open_lyrics(t),
            "lyrics" => self.open_fullscreen(2),
            "playlist" if self.ui().global::<App>().get_classic() => {
                let title = t.title.clone();
                self.open_picker(vec![t], title);
            }
            "remove" => self.remove_from_list(t),
            "queue" => self.open_fullscreen(1),
            "share-link" => {
                sys::copy_text(&track_link(&t));
                self.toast("Ссылка скопирована");
            }
            "share-html" => {
                let frame = match &t.album_id {
                    Some(a) => format!("album/{a}/track/{}", t.id),
                    None => format!("track/{}", t.id),
                };
                let mut msg = format!("<a href=\"{}\">{}</a>", track_link(&t), t.title);
                if let Some(a) = t.artist_list.first().filter(|a| !a.id.is_empty()) {
                    msg += &format!(" — <a href=\"https://music.yandex.ru/artist/{}\">{}</a>", a.id, a.name);
                }
                sys::copy_text(&iframe_code(&frame, 614, 244, &msg));
                self.toast("HTML-код скопирован");
            }
            "album" | "podcast" => {
                if let Some(a) = &t.album_id {
                    self.ui().global::<App>().set_fullscreen(false);
                    self.navigate(Page::List, Some(target::album(a)), true);
                }
            }
            "artist" => {
                if let Some(a) = menu_artists(&t).first() {
                    self.ui().global::<App>().set_fullscreen(false);
                    self.navigate(Page::Artist, Some(target::artist(&a.id)), true);
                }
            }
            _ if id.starts_with("go-artist:") => {
                let i: usize = id["go-artist:".len()..].parse().unwrap_or(usize::MAX);
                if let Some(a) = menu_artists(&t).get(i) {
                    self.ui().global::<App>().set_fullscreen(false);
                    self.navigate(Page::Artist, Some(target::artist(&a.id)), true);
                }
            }
            "info" => self.open_track_about(t),
            "complain" => sys::open_url("https://yandex.ru/support/music/"),
            _ => {}
        }
    }

    fn menu_playlist(self: &Rc<Self>, i: usize) {
        let (t, pl, net) = {
            let st = self.st.borrow();
            (st.menu.track.clone(), st.menu.playlists.get(i).cloned(), st.net.clone())
        };
        let (Some(pl), Some(net)) = (pl, net) else { return };
        if let Some(t) = t {
            let has = self.ui().global::<App>().get_menu_playlist_has().row_data(i).unwrap_or(false);
            if !has {
                let title = t.title.clone();
                net.add_to_playlist(&pl, vec![t], title);
                return;
            }
            // Как у оригинала: повторный выбор плейлиста убирает из него трек.
            let t = t.detached();
            std::thread::spawn(move || {
                match net.api.remove_from_playlist(&pl.uid, &pl.kind, &t) {
                    Ok(()) => net.say(format!("Трек «{}» удален из плейлиста «{}»", t.title, pl.title)),
                    Err(e) => net.say(format!("{}: {e}", crate::i18n::tr("Не удалось удалить трек из плейлиста"))),
                }
                Self::refresh_playlist(&net, &pl.uid, &pl.kind);
            });
            return;
        }
        // Меню открыто у альбома или плейлиста — добавляем все его треки.
        let Some(data) = self.list() else { return };
        let Data::List(l) = &*data else { return };
        if !l.tracks.is_empty() {
            net.add_to_playlist(&pl, l.tracks.clone(), l.title.clone());
        }
    }

    /// Переключить приватность открытого плейлиста («Мне нравится» или своего).
    fn toggle_list_private(self: &Rc<Self>) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let Some(data) = self.list() else { return };
        let Data::List(l) = &*data else { return };
        let likes = l.kind == ListKind::Likes;
        let (uid, kind) = if likes {
            (self.st.borrow().uid.clone(), "3".to_string())
        } else if let Some(p) = l.playlist.as_ref().filter(|p| p.uid == self.st.borrow().uid) {
            (p.uid.clone(), p.kind.clone())
        } else {
            return;
        };
        if uid.is_empty() {
            return;
        }
        let ui = self.ui();
        let items = ui.global::<App>().get_menu_items();
        let row = (0..items.row_count()).find(|&i| items.row_data(i).is_some_and(|m| m.id == "list-private"));
        let next = !row
            .and_then(|i| items.row_data(i))
            .map(|m| m.checked)
            .unwrap_or_else(|| if likes { self.st.borrow().likes_private } else { l.playlist.as_ref().is_some_and(|p| p.private) });
        if likes {
            self.st.borrow_mut().likes_private = next;
        }
        Self::set_menu_checked(&ui, "list-private", next);
        std::thread::spawn(move || {
            match net.api.set_playlist_visibility(&uid, &kind, next) {
                Ok(()) if !likes => Self::refresh_playlist(&net, &uid, &kind),
                Ok(()) => {}
                Err(e) => {
                    log(format!("приватность плейлиста {uid}:{kind}: {e}"));
                    net.say(crate::i18n::tr("Не удалось изменить настройки приватности"));
                    let _ = slint::invoke_from_event_loop(move || {
                        with_ctx(|c| {
                            if likes {
                                c.st.borrow_mut().likes_private = !next;
                            }
                            Self::set_menu_checked(&c.ui(), "list-private", !next);
                        })
                    });
                }
            }
        });
    }

    fn set_menu_checked(ui: &super::AppWindow, id: &str, checked: bool) {
        let items = ui.global::<App>().get_menu_items();
        if let Some(i) = (0..items.row_count()).find(|&i| items.row_data(i).is_some_and(|m| m.id == id)) {
            if let Some(mut m) = items.row_data(i) {
                m.checked = checked;
                items.set_row_data(i, m);
            }
        }
    }

    /// «Создать плейлист» в подменю: новый плейлист с треком или всем списком и сразу ввод названия (#302).
    fn menu_new_playlist(self: &Rc<Self>) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let track = self.st.borrow().menu.track.clone();
        let tracks = match track {
            Some(t) => vec![t],
            None => match self.list().as_deref() {
                Some(Data::List(l)) => l.tracks.clone(),
                _ => return,
            },
        };
        let title = crate::i18n::tr("Новый плейлист");
        std::thread::spawn(move || {
            let res = net.api.create_playlist(&net.uid, &title).and_then(|pl| net.api.add_to_playlist(&net.uid, &pl.kind, &tracks).map(|()| pl));
            match res {
                Ok(pl) => {
                    net.refresh("playlists");
                    net.refresh("collection");
                    let key = target::playlist(&pl.uid, &pl.kind);
                    let _ = slint::invoke_from_event_loop(move || {
                        with_ctx(|c| {
                            c.ui().global::<App>().set_fullscreen(false);
                            c.st.borrow_mut().list.rename_key = Some(key.clone());
                            c.navigate(Page::List, Some(key), true);
                        })
                    });
                }
                Err(e) => net.say(format!("{}: {e}", crate::i18n::tr("Не удалось создать плейлист"))),
            }
        });
    }
}

/// Привязать колбэки контекстных меню.
pub(super) fn bind(app: &App) {
    app.on_open_track_menu(|x, y| with_ctx(|c| c.open_track_menu(x, y)));
    app.on_open_vibe_menu(|x, y| with_ctx(|c| c.open_vibe_menu(x, y)));
    app.on_open_current_artists(|x, y| with_ctx(|c| c.open_current_artists(x, y)));
    app.on_open_list_menu(|x, y| with_ctx(|c| c.open_list_menu(x, y)));
    app.on_row_menu(|block, i, x, y| {
        with_ctx(|c| {
            if let Some(t) = c.row_track(&block, i.max(0) as usize) {
                c.open_menu_for(t, x, y, true);
            }
        })
    });
    app.on_text_menu(|| with_ctx(|c| c.open_copy_menu(None)));
    app.on_image_menu(|image| with_ctx(|c| c.open_copy_menu(Some(image))));
    app.on_menu_action(|id| with_ctx(|c| c.menu_action(&id)));
    app.on_menu_playlist(|i| with_ctx(|c| c.menu_playlist(i.max(0) as usize)));
    app.on_menu_new_playlist(|| with_ctx(|c| c.menu_new_playlist()));
}

#[cfg(test)]
#[test]
fn queue_toasts_match_the_original_dictionary() {
    assert_eq!(queue_toast("Альбом", "Sea", true), "Альбом Sea добавлен в начало очереди");
    assert_eq!(queue_toast("Плейлист", "Мне нравится", false), "Плейлист Мне нравится добавлен в конец очереди");
    assert_eq!(queue_toast("Глава", "Пролог", true), "Глава Пролог добавлена в начало очереди");
    assert_eq!(queue_toast("Выпуск", "№1", false), "Выпуск №1 добавлен в конец очереди");
}

#[cfg(test)]
#[test]
fn menu_artists_skips_empty_ids() {
    let ugc = yamusic_core::api::parse_track(&serde_json::json!({
        "id": "1",
        "title": "UGC",
        "artists": [{"name": "Local"}]
    }))
    .unwrap();
    assert!(menu_artists(&ugc).is_empty());

    let mixed = yamusic_core::api::parse_track(&serde_json::json!({
        "id": "2",
        "title": "Mix",
        "artists": [{"name": "Local"}, {"id": 42, "name": "Real"}]
    }))
    .unwrap();
    assert_eq!(menu_artists(&mixed).iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), vec!["42"]);
}
