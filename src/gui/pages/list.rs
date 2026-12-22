//! Страница списка треков: плейлист, альбом, «Мне нравится», фильтр и редактирование.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use slint::{Color, ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use yamusic_core::api::{album_kind_word, target, Track, Upload, UPLOAD_LIMIT};
use yamusic_core::config::log;
use yamusic_core::data::net_store::{Data, ListData, Net};
use yamusic_core::data::save::{is_saved_in, list_dir, saved_already, saved_stems, Naming};
use yamusic_core::fmt::{date_ru, group_digits, tracks_word};
use yamusic_core::player::{After, Cmd, ListKind, Source};

use crate::platform::sys;

use crate::gui::{album_about, classic, with_ctx, App, Ctx, DiskRow, Page, TrackItem};

impl Ctx {
    pub(in crate::gui) fn refresh_list(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let (net, key) = {
            let st = self.st.borrow();
            (st.net.clone(), st.list.key.clone())
        };
        // Шапка классики выбирает вид страницы ещё до ответа.
        if let Some(kind) = key.as_deref().and_then(|k| k.split(':').next()).filter(|_| app.get_classic() && app.get_list_title().is_empty()) {
            app.set_list_kind(kind.into());
        }
        let (Some(net), Some(key)) = (net, key) else {
            app.set_list_loading(true);
            return;
        };
        self.sync_list_download();
        match net.get(&key) {
            None => app.set_list_loading(true),
            Some(Err(e)) => {
                app.set_list_loading(false);
                self.toast(format!("Не удалось загрузить: {e}"));
            }
            Some(Ok(data)) => {
                app.set_list_loading(false);
                if self.st.borrow().list.shown.as_ref().is_some_and(|d| Arc::ptr_eq(d, &data)) {
                    return;
                }
                let previous = self.st.borrow_mut().list.shown.replace(data.clone());
                if let Data::List(l) = &*data {
                    if let Some(Data::List(old)) = previous.as_deref() {
                        if old.kind == ListKind::Likes && l.kind == ListKind::Likes && self.update_liked_rows(&old.tracks, &l.tracks) {
                            self.update_list_current();
                            return;
                        }
                    }
                    self.show_list_header(l);
                    self.track_card_list_loaded(l);
                    self.apply_filter();
                }
            }
        }
    }

    fn show_list_header(self: &Rc<Self>, l: &ListData) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let soft = |c: [u8; 3]| Color::from_argb_u8(38, c[0], c[1], c[2]);
        app.set_list_desc(SharedString::new());
        app.set_list_year(SharedString::new());
        app.set_list_likes(SharedString::new());
        app.set_list_label(SharedString::new());
        app.set_list_label_id(SharedString::new());
        app.set_list_own(false);
        app.set_list_artist_cover(Image::default());
        app.set_list_tint(Color::from_argb_u8(0, 0, 0, 0));
        match l.kind {
            ListKind::Likes => {
                app.set_list_kind("likes".into());
                app.set_list_kind_label(crate::i18n::tr("Плейлист").into());
                app.set_list_meta(app.get_login());
                app.set_list_tint(Color::from_rgb_u8(217, 217, 217));
            }
            ListKind::Artist => {
                app.set_list_kind("artist".into());
                app.set_list_kind_label(crate::i18n::tr("Популярные треки").into());
                app.set_list_meta(tracks_word(l.tracks.len() as u64).into());
                if let Some(c) = l.artist.as_ref().and_then(|a| a.color) {
                    app.set_list_tint(soft(c));
                }
            }
            ListKind::Album => {
                let a = l.album.as_ref();
                app.set_list_kind("album".into());
                app.set_list_kind_label(crate::i18n::tr(album_kind_word(a.map(|a| a.kind.as_str()).unwrap_or(""))).into());
                app.set_list_meta(a.map(|a| a.artists.clone()).unwrap_or_default().into());
                let names: Vec<SharedString> = a.map(|a| a.artist_list.iter().map(|x| SharedString::from(x.name.as_str())).collect()).unwrap_or_default();
                app.set_list_artists(ModelRc::from(Rc::new(VecModel::from(names))));
                app.set_list_year(a.and_then(|a| a.year).map(|y| y.to_string()).unwrap_or_default().into());
                app.set_list_likes(a.map(|a| group_digits(a.likes)).unwrap_or_default().into());
                app.set_list_label(a.map(|a| a.label.clone()).unwrap_or_default().into());
                app.set_list_label_id(a.and_then(|a| a.label_id).map(|id| id.to_string()).unwrap_or_default().into());
                app.set_list_liked(a.is_some_and(|a| self.st.borrow().collection.liked_albums.contains(&a.id)));
                if let Some(c) = l.tracks.first().and_then(|t| t.color) {
                    app.set_list_tint(soft(c));
                }
                if let Some(uri) = a.and_then(|a| a.artist_cover.clone()) {
                    let size = self.size_for(20.0);
                    let w = self.ui.clone();
                    self.images.get(&yamusic_core::api::pic(&uri, size), size, move |img| {
                        if let Some(ui) = w.upgrade() {
                            ui.global::<App>().set_list_artist_cover(img.clone());
                        }
                    });
                }
            }
            _ => {
                let p = l.playlist.as_ref();
                let date = p.map(|p| date_ru(&p.modified)).unwrap_or_default();
                let mine = p.is_some_and(|p| p.uid == self.st.borrow().uid);
                let raw = p.map(|p| p.description.clone()).unwrap_or_default();
                app.set_list_desc_raw(raw.clone().into());
                let desc = match raw {
                    d if d.is_empty() && mine => format!("{} ...", crate::i18n::tr("Добавить описание")),
                    d => d,
                };
                app.set_list_kind("playlist".into());
                app.set_list_kind_label(crate::i18n::tr("Плейлист").into());
                app.set_list_own(mine);
                if let Some(p) = p {
                    let key = target::playlist(&p.uid, &p.kind);
                    app.set_list_liked(self.st.borrow().collection.liked_playlists.contains(&key));
                    if p.likes > 0 {
                        app.set_list_likes(group_digits(p.likes).into());
                    }
                }
                app.set_list_desc(desc.into());
                app.set_list_meta(
                    match p {
                        Some(p) if !date.is_empty() => format!("{} обновил плейлист {date}", p.owner),
                        Some(p) => p.owner.clone(),
                        None => String::new(),
                    }
                    .into(),
                );
                if let Some(c) = p.and_then(|p| p.color) {
                    app.set_list_tint(soft(c));
                }
            }
        }
        match self.st.borrow().list.key.as_deref() {
            Some("dislikes") => app.set_list_kind("dislikes".into()),
            Some("new-episodes") => app.set_list_kind("plain".into()),
            _ => {}
        }
        app.set_list_owner(match (l.kind, &l.playlist) {
            (ListKind::Likes, _) => app.get_login(),
            (_, Some(p)) if p.generated => "Яндекс Музыка".into(),
            (_, Some(p)) => p.owner.clone().into(),
            _ => SharedString::new(),
        });
        app.set_list_total(classic::list_total(l).into());
        self.show_album_about(l);
        app.set_list_title(l.title.clone().into());
        if l.playlist.is_some() && self.st.borrow().list.rename_key.is_some() && self.st.borrow().list.rename_key == self.st.borrow().list.key {
            self.st.borrow_mut().list.rename_key = None;
            app.set_list_edit_request(1);
        }
        app.set_pinned(self.list_target().is_some_and(|t| self.is_pinned(&t)));
        if let Some(uri) = l.covers.first() {
            let size = self.size_for(204.0);
            let weak = self.ui.clone();
            let key = self.st.borrow().list.key.clone();
            self.images.get(&yamusic_core::api::pic(uri, size), size, move |img| {
                with_ctx(|c| {
                    if c.st.borrow().list.key == key {
                        if let Some(ui) = weak.upgrade() {
                            ui.global::<App>().set_list_cover(img.clone());
                        }
                    }
                })
            });
        }
    }

    pub(in crate::gui) fn list(&self) -> Option<Arc<Data>> {
        self.st.borrow().list.shown.clone()
    }

    /// Вставляем или убираем одну строку, чтобы сохранить фильтр и загруженные обложки.
    fn update_liked_rows(&self, old: &[Track], new: &[Track]) -> bool {
        if old.len().abs_diff(new.len()) != 1 { return false; }
        let added = new.len() > old.len();
        let (long, short) = if added { (new, old) } else { (old, new) };
        let i = long.iter().zip(short).position(|(a, b)| a.id != b.id).unwrap_or(short.len());
        if !long[i + 1..].iter().zip(&short[i..]).all(|(a, b)| a.id == b.id) { return false; }
        let mut st = self.st.borrow_mut();
        let pos = st.list.view.partition_point(|&index| index < i);
        if added {
            for index in &mut st.list.view[pos..] { *index += 1; }
            let q = self.ui().global::<App>().get_list_filter().to_lowercase();
            if long[i].matches(&q) {
                st.list.view.insert(pos, i);
                let root = crate::gui::modals::music_dir(&st.cfg);
                let active = st.list.download.as_ref().filter(|d| d.matches(&st.uid, st.list.key.as_deref())).and_then(|d| d.active_id.clone());
                drop(st);
                let mut item = self.track_item(&long[i]);
                let (folder, naming) = list_dir(None, "Мне нравится");
                item.dl_state = if active.as_deref() == Some(long[i].id.as_str()) {
                    2
                } else if saved_already(&root.join(folder), &long[i], naming) || saved_already(&root, &long[i], Naming::Plain) {
                    1
                } else {
                    0
                };
                self.tracks.insert(pos, item);
            }
        } else {
            let visible = st.list.view.get(pos) == Some(&i);
            if visible { st.list.view.remove(pos); }
            for index in &mut st.list.view[pos..] { *index -= 1; }
            drop(st);
            if visible { self.tracks.remove(pos); }
        }
        true
    }

    fn apply_filter(self: &Rc<Self>) {
        let Some(data) = self.list() else { return };
        let Data::List(l) = &*data else { return };
        let q = self.ui().global::<App>().get_list_filter().to_lowercase();
        let view: Vec<usize> = l
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.matches(&q))
            .map(|(i, _)| i)
            .collect();
        // Строка с тем же треком на прежнем месте обложку заново не попросит (#261).
        let loaded: HashMap<SharedString, Image> = self.tracks.iter().filter(|r| r.cover.size().width > 0).map(|r| (r.id, r.cover)).collect();
        let root = crate::gui::modals::music_dir(&self.st.borrow().cfg);
        let (folder, naming) = list_dir(l.album.as_ref().map(|a| a.artists.as_str()), &l.title);
        let dir = root.join(folder);
        let stems = saved_stems(&dir);
        let root_stems = if dir == root { Default::default() } else { saved_stems(&root) };
        let active_id = {
            let st = self.st.borrow();
            st.list.download.as_ref().filter(|d| d.matches(&st.uid, st.list.key.as_deref())).and_then(|d| d.active_id.clone())
        };
        let mut items: Vec<TrackItem> = view
            .iter()
            .map(|&i| {
                let t = &l.tracks[i];
                let mut item = self.track_item(t);
                if let Some(cover) = loaded.get(&item.id) {
                    item.cover = cover.clone();
                }
                item.dl_state = if active_id.as_deref() == Some(t.id.as_str()) {
                    2
                } else if is_saved_in(&stems, t, naming) || is_saved_in(&root_stems, t, Naming::Plain) {
                    1
                } else {
                    0
                };
                item
            })
            .collect();
        // «Диск N» — строка той же высоты, что и трек, поэтому строка трека сдвигается на число
        // заголовков над ней, а счёт треков после заголовка идёт снова с 1. Только когда видны
        // все треки: поиска по альбому нет.
        let nonmusic = l.album.as_ref().is_some_and(|a| crate::gui::playlist_cards::is_nonmusic(&a.kind));
        if nonmusic {
            items.iter_mut().for_each(|item| item.best = false);
        }
        let mut heads: Vec<DiskRow> = Vec::new();
        if l.kind == ListKind::Album && view.len() == l.tracks.len() {
            // «Сезон N» у подкаста и книги (`isNonMusic` оригинала).
            let word = crate::i18n::tr(if nonmusic { "Сезон {number}" } else { "Диск {number}" });
            let mut start = 0;
            for (row, (item, t)) in items.iter_mut().zip(&l.tracks).enumerate() {
                if let Some(n) = t.disk {
                    heads.push(DiskRow { slot: (row + heads.len()) as i32, text: word.replace("{number}", &n.to_string()).into() });
                    start = row;
                }
                if !heads.is_empty() {
                    item.shift = heads.len() as i32;
                    item.num = (row - start + 1) as i32;
                }
            }
        }
        album_about::set_episode_dates(l, &view, &mut items);
        self.ui().global::<App>().set_list_disks(ModelRc::from(Rc::new(VecModel::from(heads))));
        self.st.borrow_mut().list.view = view;
        self.tracks.set_vec(items);
        self.sync_list_download();
        self.update_list_current();
    }

    /// Синхронизировать пилюлю прогресса скачивания в шапке с текущей страницей списка.
    pub(in crate::gui) fn sync_list_download(&self) {
        let st = self.st.borrow();
        let active = st.list.download.as_ref().filter(|d| d.matches(&st.uid, st.list.key.as_deref()));
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_list_downloading(active.is_some());
        app.set_list_download_pct(active.map_or(0, |d| d.pct()));
    }

    /// Обновить значок скачивания (0 — нет, 1 — скачан, 2 — качается) у строк с `track_id`.
    pub(in crate::gui) fn set_track_dl_state(&self, track_id: &str, state: i32) {
        for i in 0..self.tracks.row_count() {
            if let Some(mut row) = self.tracks.row_data(i) {
                if row.id == track_id && row.dl_state != state {
                    row.dl_state = state;
                    self.tracks.set_row_data(i, row);
                }
            }
        }
    }

    pub(in crate::gui) fn view_track(&self, i: usize) -> Option<Track> {
        let data = self.list()?;
        let Data::List(l) = &*data else { return None };
        let idx = *self.st.borrow().list.view.get(i)?;
        l.tracks.get(idx).cloned()
    }

    fn list_id(l: &ListData, page: &str) -> String {
        match (&l.playlist, &l.album, &l.artist) {
            (Some(p), _, _) => format!("{}:{}", p.uid, p.kind),
            (_, Some(a), _) => a.id.clone(),
            (_, _, Some(a)) => a.id.clone(),
            _ if l.kind == ListKind::Likes => "likes".into(),
            _ => page.to_owned(),
        }
    }

    pub(in crate::gui) fn shown_list_id(&self, list: &ListData) -> String {
        Self::list_id(list, self.st.borrow().list.key.as_deref().unwrap_or_default())
    }

    pub(in crate::gui) fn update_list_current(&self) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let s = self.player.state();
        let cur = (|| {
            let data = self.list()?;
            let Data::List(l) = &*data else { return None };
            // Трек из другого списка подсвечивается на странице своего альбома, как у оригинала (#188).
            let same_list = matches!(&s.source, Source::List { kind, id, .. } if *kind == l.kind && *id == self.shown_list_id(l));
            if !same_list && l.kind != ListKind::Album {
                return None;
            }
            let tid = &s.track.as_ref()?.id;
            let st = self.st.borrow();
            st.list.view.iter().position(|&i| l.tracks[i].id == *tid)
        })();
        app.set_list_current(cur.map(|i| i as i32).unwrap_or(-1));
        self.update_source(&s.source);
    }

    /// «Слушать» в шапке списка.
    pub(in crate::gui) fn play_header(self: &Rc<Self>) {
        if self.ui().global::<App>().get_list_source() {
            self.player.send(Cmd::PlayPause);
        } else {
            self.play_list(0);
        }
    }

    fn request_cover(self: &Rc<Self>, i: usize) {
        let Some(row) = self.tracks.row_data(i) else { return };
        let far = self.list_covers.borrow_mut().touch(i);
        if let Some((far, mut row)) = far.and_then(|far| Some((far, self.tracks.row_data(far)?))) {
            row.cover = Image::default();
            self.tracks.set_row_data(far, row);
        }
        if row.cover.size().width > 0 {
            return;
        }
        let Some(t) = self.view_track(i) else { return };
        let size = self.size_for(40.0);
        let Some(url) = t.cover_url(size) else { return };
        let model = self.tracks.clone();
        self.images.get_shown(&url, size, move |img| {
            with_ctx(|c| {
                if c.view_track(i).is_some_and(|x| x.id == t.id) {
                    if let Some(mut row) = model.row_data(i) {
                        row.cover = img.clone();
                        model.set_row_data(i, row);
                    }
                }
            })
        });
    }

    fn play_list(self: &Rc<Self>, i: usize) {
        let Some(data) = self.list() else { return };
        let Data::List(l) = &*data else { return };
        if l.tracks.is_empty() {
            return;
        }
        if self.ui().global::<App>().get_list_current() == i as i32 {
            self.player.send(Cmd::PlayPause);
            return;
        }
        let start = self.st.borrow().list.view.get(i).copied().unwrap_or(0);
        let wave = match (&l.playlist, &l.album, &l.artist) {
            (Some(p), _, _) => Source::Seed { station: p.seed(), header: "Моя волна по плейлисту".into(), title: p.title.clone() },
            (_, Some(a), _) => Source::Seed { station: target::album(&a.id), header: "Моя волна по альбому".into(), title: a.title.clone() },
            (_, _, Some(a)) => Source::Seed { station: target::artist(&a.id), header: "Моя волна по исполнителю".into(), title: a.name.clone() },
            _ => Source::Wave,
        };
        self.player.send(Cmd::PlayList {
            source: Source::List { kind: l.kind, id: self.shown_list_id(l), title: l.title.clone() },
            tracks: l.tracks.clone(),
            start,
            after: After::Wave(wave),
        });
        self.start();
    }

    /// Цель закрепа открытого списка; «Мне нравится» — плейлист 3 владельца.
    pub(in crate::gui) fn list_target(&self) -> Option<String> {
        let st = self.st.borrow();
        match st.list.key.as_deref()? {
            "likes" => Some(target::playlist(&st.uid, 3)),
            k => Some(
                k.strip_prefix("artist-tracks:")
                    .or_else(|| k.strip_prefix("familiar:"))
                    .map_or_else(|| k.to_string(), target::artist),
            ),
        }
    }

    /// Свой открытый плейлист: (uid, kind, название).
    pub(in crate::gui) fn own_playlist(&self) -> Option<(String, String, String)> {
        let data = self.list()?;
        let Data::List(l) = &*data else { return None };
        let p = l.playlist.as_ref()?;
        (p.uid == self.st.borrow().uid).then(|| (p.uid.clone(), p.kind.clone(), p.title.clone()))
    }

    /// После правки на сервере: перечитать плейлист, список плейлистов и коллекцию.
    pub(in crate::gui) fn refresh_playlist(net: &Net, uid: &str, kind: &str) {
        net.refresh(&target::playlist(uid, kind));
        net.refresh("playlists");
        net.refresh("collection");
    }

    /// `field` — `name` или `description`.
    pub(in crate::gui) fn list_save(self: &Rc<Self>, field: &'static str, text: String) {
        let Some((uid, kind, _)) = self.own_playlist() else { return };
        let Some(net) = self.st.borrow().net.clone() else { return };
        let ui = self.ui();
        let app = ui.global::<App>();
        let text = text.trim().to_string();
        if field == "name" {
            if text.is_empty() || text == app.get_list_title().as_str() {
                return;
            }
            app.set_list_title(text.clone().into());
            let target = target::playlist(&uid, &kind);
            let mut pins = self.st.borrow().collection.pins.clone();
            if let Some(p) = pins.iter_mut().find(|p| p.target == target) {
                p.title = text.clone();
                self.set_pins(pins);
            }
        } else {
            if text == app.get_list_desc_raw().as_str() {
                return;
            }
            app.set_list_desc_raw(text.clone().into());
            let shown = if text.is_empty() { format!("{} ...", crate::i18n::tr("Добавить описание")) } else { text.clone() };
            app.set_list_desc(shown.into());
        }
        std::thread::spawn(move || {
            match net.api.set_playlist_field(&uid, &kind, field, &text) {
                Ok(()) => {}
                Err(e) => {
                    let what = if field == "name" { "Не удалось изменить название плейлиста" } else { "Не удалось изменить описание плейлиста" };
                    net.say(format!("{}: {e}", crate::i18n::tr(what)));
                }
            }
            Self::refresh_playlist(&net, &uid, &kind);
            Self::reload_pins(&net);
        });
    }

    pub(in crate::gui) fn list_change_cover(self: &Rc<Self>) {
        let Some((uid, kind, _)) = self.own_playlist() else { return };
        let Some(net) = self.st.borrow().net.clone() else { return };
        let ui = self.ui();
        let Some(path) = sys::pick_image(ui.window(), &crate::i18n::tr("Изменить обложку")) else { return };
        std::thread::spawn(move || {
            let res = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|bytes| {
                // Ограничение оригинала: файл до 20 МБ.
                if bytes.len() > 20_000_000 {
                    return Err("файл больше 20 МБ".to_string());
                }
                net.api.upload_playlist_cover(&uid, &kind, &path, bytes)
            });
            if let Err(e) = res {
                net.say(format!("{}: {e}", crate::i18n::tr("Не удалось изменить обложку плейлиста")));
            }
            Self::refresh_playlist(&net, &uid, &kind);
            Self::reload_pins(&net);
        });
    }

    /// «Загрузить трек»: свои файлы по одному в плейлист, итог тостом, как у оригинала.
    fn list_upload(self: &Rc<Self>) {
        let Some((uid, kind, title)) = self.own_playlist() else { return };
        let Some(net) = self.st.borrow().net.clone() else { return };
        let ui = self.ui();
        let files = sys::pick_audio(ui.window(), &crate::i18n::tr("Загрузить трек"));
        if files.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            let mut failed = false;
            for path in files.iter().map(std::path::Path::new) {
                if std::fs::metadata(path).is_ok_and(|m| m.len() > UPLOAD_LIMIT) {
                    net.say(crate::i18n::tr("Файл слишком большой для загрузки"));
                    failed = true;
                    continue;
                }
                match net.api.upload_track(&uid, &kind, path) {
                    Ok(Upload::Sent) => Self::refresh_playlist(&net, &uid, &kind),
                    Ok(Upload::TooManyFiles) => {
                        net.say(crate::i18n::tr("Превышен лимит по количеству загруженных треков"));
                        return;
                    }
                    Err(e) => {
                        log(format!("загрузка {}: {e}", path.display()));
                        failed = true;
                    }
                }
            }
            net.say(if failed {
                format!("Ошибка при загрузке треков в плейлист «{title}»")
            } else {
                format!("Загрузили все треки в плейлист «{title}»")
            });
            // Сервер обрабатывает файл не сразу: дочитать плейлист, когда треки станут доступны.
            std::thread::sleep(std::time::Duration::from_secs(10));
            Self::refresh_playlist(&net, &uid, &kind);
        });
    }

    fn list_remove_track(self: &Rc<Self>, row: usize) {
        let Some(at) = self.st.borrow().list.view.get(row).copied() else { return };
        let Some(t) = self.list().and_then(|d| match &*d {
            Data::List(l) => l.tracks.get(at).cloned(),
            _ => None,
        }) else {
            return;
        };
        self.remove_from_list(t);
    }

    pub(in crate::gui) fn remove_from_list(&self, t: Track) {
        let Some((uid, kind, title)) = self.own_playlist() else { return };
        let Some(net) = self.st.borrow().net.clone() else { return };
        std::thread::spawn(move || {
            match net.api.remove_from_playlist(&uid, &kind, &t) {
                Ok(()) => net.say(format!("Трек «{}» удален из плейлиста «{title}»", t.title)),
                Err(e) => net.say(format!("{}: {e}", crate::i18n::tr("Не удалось удалить трек из плейлиста"))),
            }
            Self::refresh_playlist(&net, &uid, &kind);
        });
    }

    pub(in crate::gui) fn list_delete(self: &Rc<Self>) {
        let Some((uid, kind, _)) = self.own_playlist() else { return };
        let Some(net) = self.st.borrow().net.clone() else { return };
        let target = target::playlist(&uid, &kind);
        if self.is_pinned(&target) {
            let p: Vec<_> = self.st.borrow().collection.pins.iter().filter(|p| p.target != target).cloned().collect();
            self.set_pins(p);
        }
        self.go_back();
        std::thread::spawn(move || {
            if let Err(e) = net.api.delete_playlist(&uid, &kind) {
                net.say(format!("{}: {e}", crate::i18n::tr("Не удалось удалить плейлист")));
            }
            net.refresh("playlists");
            net.refresh("collection");
            if let Ok(p) = net.api.pins() {
                let _ = slint::invoke_from_event_loop(move || with_ctx(|c| c.set_pins(p)));
            }
        });
    }

    pub(in crate::gui) fn list_like(self: &Rc<Self>) {
        let Some(data) = self.list() else { return };
        let Data::List(l) = &*data else { return };
        if let Some(p) = &l.playlist {
            let key = target::playlist(&p.uid, &p.kind);
            self.toggle_playlist_like(&key, &l.title);
            return;
        }
        let Some(a) = &l.album else { return };
        self.toggle_album_like(&a.id, &a.kind, &l.title, a.cover.as_deref());
    }
}

/// Привязать колбэки страницы списка треков.
pub(super) fn bind(app: &App) {
    app.on_play_header(|| with_ctx(|c| c.play_header()));
    app.on_play_list(|i| with_ctx(|c| c.play_list(i as usize)));
    app.on_like_track(|i| {
        with_ctx(|c| {
            let Some(t) = c.view_track(i as usize) else { return };
            c.like(t);
        })
    });
    app.on_request_cover(|i| with_ctx(|c| c.request_cover(i as usize)));
    app.on_filter_changed(|_| with_ctx(|c| c.apply_filter()));
    app.on_list_pin(|| {
        with_ctx(|c| {
            if let Some(t) = c.list_target() {
                c.toggle_pin(t);
            }
        })
    });
    app.on_list_like(|| with_ctx(|c| c.list_like()));
    app.on_list_save_title(|t| with_ctx(|c| c.list_save("name", t.to_string())));
    app.on_list_save_desc(|t| with_ctx(|c| c.list_save("description", t.to_string())));
    app.on_list_change_cover(|| with_ctx(|c| c.list_change_cover()));
    app.on_list_upload(|| with_ctx(|c| c.list_upload()));
    app.on_list_remove_track(|i| with_ctx(|c| c.list_remove_track(i.max(0) as usize)));
    app.on_list_open_artist(|i| {
        with_ctx(|c| {
            let Some(data) = c.list() else { return };
            let Data::List(l) = &*data else { return };
            let id = l.album.as_ref().and_then(|a| a.artist_list.get(i.max(0) as usize)).map(|a| a.id.clone()).filter(|id| !id.is_empty());
            if let Some(id) = id {
                c.navigate(Page::Artist, Some(target::artist(&id)), true);
            }
        })
    });
    app.on_list_trailer(|| {
        with_ctx(|c| {
            let Some(data) = c.list() else { return };
            let Data::List(l) = &*data else { return };
            let path = match (&l.playlist, &l.album) {
                (Some(p), _) => format!("users/{}/playlists/{}", p.uid, p.kind),
                (_, Some(a)) => format!("albums/{}", a.id),
                _ => return,
            };
            c.play_trailer(path);
        })
    });
}

#[cfg(test)]
#[test]
fn collection_header_distinguishes_its_playback_queue() {
    let mut list = ListData {
        kind: ListKind::Tracks, title: String::new(), covers: Vec::new(), tracks: Vec::new(),
        playlist: None, album: None, artist: None,
    };
    let dislikes = Ctx::list_id(&list, "dislikes");
    let episodes = Ctx::list_id(&list, "new-episodes");
    list.kind = ListKind::Likes;
    let likes = Ctx::list_id(&list, "likes");
    assert_ne!(dislikes, episodes);
    assert_ne!(dislikes, likes);
    assert_ne!(episodes, likes);
}
