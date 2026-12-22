//! Поиск: стартовый экран, подсказки, чарт и результаты запроса.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use yamusic_core::api::{target, Album, Card, Playlist, SearchHistoryEntry, Track};
use yamusic_core::data::net_store::Data;
use yamusic_core::player::ListKind;

use crate::gui::{with_ctx, App, ChartRow, Ctx, Page, SearchHistoryRow, TrackItem};

pub(in crate::gui) const SEARCH_TRACK_KIND: &str = "track";

fn card_from_album(a: &Album) -> Card {
    Card {
        title: a.title.clone(),
        subtitle: a.artists.clone(),
        year: a.year.map(|y| y.to_string()).unwrap_or_default(),
        likes: None,
        covers: a.cover.iter().cloned().collect(),
        round: false,
        explicit: false,
        target: target::album(&a.id),
        kind: a.kind.clone(),
        lines: [String::new(), yamusic_core::api::album_card(a).year.to_lowercase()],
    }
}

fn card_from_playlist(p: &Playlist) -> Card {
    Card {
        title: p.title.clone(),
        subtitle: p.owner.clone(),
        year: String::new(),
        likes: None,
        covers: p.covers.clone(),
        round: false,
        explicit: false,
        target: target::playlist(&p.uid, &p.kind),
        kind: String::new(),
        lines: crate::gui::classic::playlist_lines(p),
    }
}

impl Ctx {
    pub(in crate::gui) fn refresh_search(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let Some(net) = self.st.borrow().net.clone() else { return };
        match net.get("search-landing") {
            None => app.set_search_loading(true),
            Some(Err(e)) => {
                app.set_search_loading(false);
                self.toast(format!("Не удалось загрузить поиск: {e}"));
            }
            Some(Ok(data)) => {
                app.set_search_loading(false);
                if self.st.borrow().search.shown.as_ref().is_some_and(|d| Arc::ptr_eq(d, &data)) {
                    return;
                }
                self.st.borrow_mut().search.shown = Some(data.clone());
                let Data::SearchLanding(l) = &*data else { return };
                app.set_search_suggest(ModelRc::from(Rc::new(VecModel::from(l.suggestions.iter().map(|s| SharedString::from(s.as_str())).collect::<Vec<_>>()))));
                app.set_search_mixes(self.card_model("search-mixes", &l.mixes, 112.0));
                app.set_search_missed(self.card_model("search-missed", &l.missed, 186.0));
                app.set_search_newpl(self.card_model("search-newpl", &l.new_playlists, 186.0));
                let history_cards: Vec<Card> = l.history.iter().map(SearchHistoryEntry::to_card).collect();
                app.set_search_history(self.card_model("search-history", &history_cards, 186.0));
                app.set_search_history_rows(self.search_history_model(&l.history));
                let tracks: Vec<Track> = l.chart.iter().map(|c| c.track.clone()).collect();
                let rows = Rc::new(VecModel::from(
                    l.chart
                        .iter()
                        .map(|c| ChartRow {
                            item: self.track_item(&c.track),
                            pos: c.position.to_string().into(),
                            trend: match c.progress.as_str() {
                                "up" => 2,
                                "down" => 3,
                                "new" => 4,
                                _ => 1,
                            },
                        })
                        .collect::<Vec<_>>(),
                ));
                for (i, t) in tracks.iter().enumerate() {
                    let Some(uri) = t.cover.as_deref() else { continue };
                    let size = self.size_for(40.0);
                    let m = rows.clone();
                    self.images.get(&yamusic_core::api::pic(uri, size), size, move |img| {
                        if let Some(mut r) = m.row_data(i) {
                            r.item.cover = img.clone();
                            m.set_row_data(i, r);
                        }
                    });
                }
                app.set_search_chart(ModelRc::from(rows));
                let mut st = self.st.borrow_mut();
                st.search.chart = tracks;
                st.search.history = l.history.clone();
            }
        }
    }

    fn search_history_model(self: &Rc<Self>, items: &[SearchHistoryEntry]) -> ModelRc<SearchHistoryRow> {
        let rows = items
            .iter()
            .map(|entry| match entry {
                SearchHistoryEntry::Track(t) => {
                    let row = SearchHistoryRow {
                        is_track: true,
                        track: self.track_item(t),
                        round: false,
                        subtitle: SharedString::new(),
                        playlist_target: SharedString::new(),
                        has_menu: false,
                    };
                    let pics = self.cover(t.cover.as_deref(), 40.0, |r: &mut SearchHistoryRow, img| r.track.cover = img).into_iter().collect();
                    (row, pics)
                }
                SearchHistoryEntry::Card(c) => {
                    let sub = if c.target.starts_with("artist:") {
                        crate::i18n::tr("Исполнитель")
                    } else if !c.subtitle.is_empty() {
                        c.subtitle.clone()
                    } else if c.target.starts_with("playlist:") {
                        crate::i18n::tr("Плейлист")
                    } else if c.target.starts_with("album:") {
                        crate::i18n::tr(yamusic_core::api::album_kind_word(&c.kind))
                    } else {
                        String::new()
                    };
                    let playlist_target = crate::gui::playlist_cards::card_target(&c.target, &c.kind);
                    let has_menu = !playlist_target.is_empty() && !c.target.starts_with("artist:");
                    let row = SearchHistoryRow {
                        is_track: false,
                        track: TrackItem { title: c.title.clone().into(), explicit: c.explicit, ..Default::default() },
                        round: c.round,
                        subtitle: sub.into(),
                        playlist_target,
                        has_menu,
                    };
                    let pics = self.cover(c.covers.first().map(String::as_str), 40.0, |r: &mut SearchHistoryRow, img| r.track.cover = img).into_iter().collect();
                    (row, pics)
                }
            })
            .collect();
        ModelRc::from(crate::gui::CoverModel::new(&self.images, rows))
    }

    pub(in crate::gui) fn search_now(self: &Rc<Self>, text: String) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let text = text.trim().to_string();
        app.set_searching(!text.is_empty());
        if text.is_empty() {
            app.set_search_tracks_only(false);
        }
        let kind = if app.get_search_tracks_only() { SEARCH_TRACK_KIND } else { "all" };
        let key = (!text.is_empty()).then(|| format!("search:{kind}:{text}"));
        {
            let mut st = self.st.borrow_mut();
            if st.search.results_key == key {
                return;
            }
            st.search.results_key = key;
            st.search.results_shown = None;
            st.search.results.clear();
            for block in ["sr-artists", "sr-albums", "sr-playlists"] {
                st.browse.cards.remove(block);
            }
        }
        app.set_sr_tracks(ModelRc::default());
        for set_cards in [App::set_sr_artists, App::set_sr_albums, App::set_sr_playlists] {
            set_cards(&app, ModelRc::default());
        }
        app.set_results_loading(false);
        if !text.is_empty() {
            self.refresh_results();
        }
    }

    pub(in crate::gui) fn refresh_results(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let (net, key) = {
            let st = self.st.borrow();
            (st.net.clone(), st.search.results_key.clone())
        };
        let (Some(net), Some(key)) = (net, key) else { return };
        match net.get(&key) {
            None => app.set_results_loading(true),
            Some(Err(e)) => {
                app.set_results_loading(false);
                self.toast(format!("Поиск не удался: {e}"));
            }
            Some(Ok(data)) => {
                app.set_results_loading(false);
                if self.st.borrow().search.results_shown.as_ref().is_some_and(|d| Arc::ptr_eq(d, &data)) {
                    return;
                }
                self.st.borrow_mut().search.results_shown = Some(data.clone());
                let Data::Search(s) = &*data else { return };
                app.set_sr_tracks(self.track_model(&s.tracks));
                let artists: Vec<Card> = s.artists.iter().map(yamusic_core::api::artist_card).collect();
                let albums: Vec<Card> = s.albums.iter().map(card_from_album).collect();
                let pls: Vec<Card> = s.playlists.iter().map(card_from_playlist).collect();
                app.set_sr_artists(self.card_model("sr-artists", &artists, 186.0));
                app.set_sr_albums(self.card_model("sr-albums", &albums, 186.0));
                app.set_sr_playlists(self.card_model("sr-playlists", &pls, 186.0));
                self.st.borrow_mut().search.results = s.tracks.clone();
            }
        }
    }
}

/// Привязать колбэки поиска и результатов.
pub(super) fn bind(app: &App) {
    app.on_search_edited(|text| {
        with_ctx(|c| {
            let text = text.to_string();
            if text.trim().is_empty() {
                c.st.borrow_mut().search.timer = None;
                c.search_now(String::new());
                return;
            }
            let t = Timer::default();
            t.start(TimerMode::SingleShot, Duration::from_millis(350), move || {
                with_ctx(|c| {
                    if c.ui().global::<App>().get_search_text().as_str() == text {
                        c.search_now(text.clone());
                    }
                });
            });
            c.st.borrow_mut().search.timer = Some(t);
        })
    });
    app.on_open_search_tracks(|| with_ctx(|c| c.navigate(Page::Search, Some(SEARCH_TRACK_KIND.into()), true)));
    app.on_open_suggest(|i| {
        with_ctx(|c| {
            let ui = c.ui();
            let app = ui.global::<App>();
            if let Some(s) = app.get_search_suggest().row_data(i.max(0) as usize) {
                app.set_search_text(s.clone());
                c.search_now(s.to_string());
            }
        })
    });
    app.on_play_chart(|i| {
        with_ctx(|c| {
            let tracks = c.st.borrow().search.chart.clone();
            c.play_tracks(tracks, i.max(0) as usize, ListKind::Playlist, "414787002:1076", "Чарт");
        })
    });
    app.on_like_chart(|i| {
        with_ctx(|c| {
            let Some(t) = c.st.borrow().search.chart.get(i.max(0) as usize).cloned() else { return };
            c.like(t);
        })
    });
    app.on_play_result(|i| {
        with_ctx(|c| {
            let tracks = c.st.borrow().search.results.clone();
            c.play_tracks(tracks, i.max(0) as usize, ListKind::Tracks, "search", "Поиск");
        })
    });
    app.on_like_result(|i| {
        with_ctx(|c| {
            let Some(t) = c.st.borrow().search.results.get(i.max(0) as usize).cloned() else { return };
            c.like(t);
        })
    });
    app.on_play_search_history(|i| {
        with_ctx(|c| {
            let idx = i.max(0) as usize;
            let (tracks, pos) = {
                let st = c.st.borrow();
                let mut tracks = Vec::new();
                let mut pos = None;
                for (k, entry) in st.search.history.iter().enumerate() {
                    if let Some(t) = entry.track() {
                        if k == idx {
                            pos = Some(tracks.len());
                        }
                        tracks.push(t.clone());
                    }
                }
                (tracks, pos)
            };
            if let Some(pos) = pos {
                c.play_tracks(tracks, pos, ListKind::Tracks, "search-history", "История поиска");
            }
        })
    });
    app.on_like_search_history(|i| {
        with_ctx(|c| {
            let Some(t) = c.st.borrow().search.history.get(i.max(0) as usize).and_then(SearchHistoryEntry::track).cloned() else { return };
            c.like(t);
        })
    });
    app.on_open_search_history(|i| {
        with_ctx(|c| {
            let Some(card) = c.st.borrow().search.history.get(i.max(0) as usize).map(SearchHistoryEntry::to_card) else { return };
            c.open_target(&card.target, &card.title);
        })
    });
    app.on_clear_search_history(|| {
        with_ctx(|c| {
            if let Some(net) = c.st.borrow().net.clone() {
                net.clear_search_history();
            }
        })
    });
}
