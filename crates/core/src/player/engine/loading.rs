//! Загрузка треков: скачивание, префетч следующего и запуск загруженного.

use std::thread;
use std::time::Instant;

use crate::api::{Api, Res, StreamUrl, Track};
use crate::audio::decode::Decoded;
use crate::audio::stream::Buf;
use crate::config::log;
use crate::player::{Audio, Msg, PrefetchKey};

use super::Engine;

pub(super) fn load_track(api: &Api, t: &Track, quality: u8) -> Res<Audio> {
    let link = api.stream_url(&t.id, quality)?;
    if !link.expects_flac() {
        return open_track(api, t, link);
    }
    open_track(api, t, link).or_else(|e| {
        log(format!("трек {}: FLAC не открылся ({e}), играет mp3", t.id));
        open_track(api, t, api.mp3_url(&t.id, quality)?)
    })
}

fn open_track(api: &Api, t: &Track, link: StreamUrl) -> Res<Audio> {
    let expect_flac = link.expects_flac();
    let (first, format) = (api.open_from(&link.url, 0)?, link.format.clone());
    let (again, id) = (api.clone(), t.id.clone());
    let buf = Buf::download(first, move |from| again.open_from(&again.stream_again(&id, &link)?, from))?;
    let dec = Decoded::open_stream(buf.reader(), expect_flac).map_err(|e| format!("не удалось декодировать: {e}"))?;
    Ok((buf, dec, format))
}

impl Engine {
    pub(super) fn start_current(&mut self) {
        self.gen += 1;
        self.loaded = false;
        self.ynison.seek_due = None;
        self.wave.listen = None;
        self.current_buf = None;
        let Some(t) = self.q.current.clone() else { return };
        self.wave.begin_listen(&self.q.source, &self.uid, &t, false, false);
        self.feedback("trackStarted", Some(&t), None);
        {
            let mut s = self.sh();
            s.track_generation = self.gen;
            s.disliked = self.dislikes.lock().unwrap().contains(&t.id);
            s.track = Some(t.clone());
            s.position = 0.0;
            s.duration = t.duration_ms as f32 / 1000.0;
            s.loading = true;
        }
        if self.prefetch.as_ref().is_some_and(|(key, _)| key.matches(&t.id)) {
            let (_, b) = self.prefetch.take().unwrap();
            self.play_loaded(b);
            return;
        }
        if self.prefetching.as_ref().is_some_and(|key| key.matches(&t.id)) {
            return;
        }
        self.prefetching = None;
        self.prefetch = None;
        self.start_download();
    }

    pub(super) fn start_download(&mut self) {
        let (Some(api), Some(t)) = (self.api.clone(), self.q.current.clone()) else { return };
        let gen = self.gen;
        let tx = self.tx.clone();
        let quality = crate::api::QUALITY.load(std::sync::atomic::Ordering::Relaxed);
        thread::spawn(move || {
            let res = load_track(&api, &t, quality);
            let _ = tx.send(Msg::Audio { gen, res });
        });
    }

    pub(super) fn prefetch_next(&mut self) {
        let near_end = {
            let s = self.shared.lock().unwrap();
            s.duration > 0.0 && s.duration - s.position <= 45.0
        };
        if !near_end {
            return;
        }
        let Some(next) = self.q.queue.front().cloned() else { return };
        let have = self.prefetch.as_ref().is_some_and(|(key, _)| key.matches(&next.id));
        if have || self.prefetching.as_ref().is_some_and(|key| key.matches(&next.id)) {
            return;
        }
        let Some(api) = self.api.clone() else { return };
        let key = PrefetchKey::current(&next.id);
        self.prefetch_request = self.prefetch_request.wrapping_add(1);
        let request = self.prefetch_request;
        self.prefetching = Some(key.clone());
        let tx = self.tx.clone();
        thread::spawn(move || {
            let res = load_track(&api, &next, key.quality);
            let _ = tx.send(Msg::Prefetch { request, key, res });
        });
    }

    pub(super) fn play_loaded(&mut self, (buf, src, format): Audio) {
        let Some(t) = self.q.current.clone() else { return };
        let paused = self.paused;
        if !paused || self.audio.is_some() {
            if !self.ensure_audio() {
                self.error("Не найдено аудиоустройство");
                self.sh().loading = false;
                return;
            }
            let fade_in = std::mem::take(&mut self.fade_in);
            let src = self.source(src, fade_in);
            if let Some(sink) = self.track_sink() {
                sink.append(src);
                if !paused {
                    sink.play();
                }
            }
            self.held_pos = None;
        } else {
            self.fade_in = std::time::Duration::ZERO;
            self.held_pos = Some(0.0);
        }
        self.current_buf = Some(buf);
        self.sh().format = format;
        self.loaded = true;
        self.sh().loading = false;
        if let Some(l) = self.wave.listen.as_mut().filter(|_| !paused) {
            l.go();
        }
        self.wave.remember_wave(&self.q.source, &self.uid, &t, &self.bg);
        self.progress_at = Instant::now();
        let resume = self.resume_at.take().filter(|(id, _)| *id == t.id).map(|(_, pos)| pos);
        if let Some(pos) = resume.or_else(|| self.progress_of(&t)) {
            if pos > 0.0 {
                self.seek_to(pos);
            }
        }
        let remote = self.ynison.remote_load.take() == Some(self.gen);
        if !remote || self.ynison.session.is_none() {
            self.publish_start();
        }
        self.prefetch_next();
    }

    pub(super) fn on_load_error(&mut self, e: String) {
        self.errors_in_row += 1;
        let name = self.q.current.as_ref().map(|t| t.title.clone()).unwrap_or_default();
        self.error(format!("«{name}» не загрузился: {e}"));
        self.wave.listen = None;
        if self.errors_in_row < 5 {
            self.q.current = None;
            self.stop_audio();
            self.play_from_queue();
        } else {
            self.sh().loading = false;
            self.release_output();
        }
    }
}
