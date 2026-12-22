//! Очередь и волна: переходы между треками, подгрузка волны, позиция в Ynison и продолжение.

use crate::api::Batch;
use crate::player::wave_session::Resume;
use crate::player::{After, Cmd, Msg, Reaction, Source, Status};

use super::{Engine, End, Repeat};
use super::output::NO_OUTPUT;

impl Engine {
    pub(super) fn start_wave(&mut self, src: Source, fetch: bool) {
        self.end_current(Some("skip"), true, "other_track");
        self.clear_queue();
        self.q.list = None;
        self.set_source(src);
        self.feedback("radioStarted", None, None);
        if fetch {
            self.fetch_batch_with(true);
        }
    }

    pub(super) fn fetch_batch(&mut self) {
        self.fetch_batch_with(false);
    }

    pub(super) fn fetch_batch_with(&mut self, replace: bool) {
        if self.wave.fetching || self.q.list.is_some() {
            return;
        }
        let Some(station) = self.q.source.station().map(String::from) else { return };
        let Some(api) = self.api.clone() else { return };
        self.wave.fetching = true;
        self.wave.retry_at = None;
        let (session, queue, feedbacks) =
            self.wave.next_batch_request(&station, &self.uid, replace, &self.q.history, self.q.current.as_ref());
        let tx = self.tx.clone();
        let gen = self.wave.batch_gen;
        let _ = self.bg.send(Box::new(move || {
            let res = api.wave_session(&station, session, &queue, &feedbacks);
            let _ = tx.send(Msg::Batch { res, replace, gen });
        }));
    }

    pub(super) fn on_batch(&mut self, b: Batch, replace: bool) {
        self.wave.batch_id = b.batch_id;
        self.wave.clone_pending = false;
        self.wave.restore_last = None;
        if !b.session.is_empty() {
            let changed = b.session != self.wave.session;
            if changed || !b.seeds.is_empty() {
                self.wave.seeds = b.seeds;
            }
            self.wave.session = b.session;
            if std::mem::take(&mut self.wave.radio_started_pending) {
                self.feedback("radioStarted", None, None);
            }
            if changed {
                self.wave.save_wave(&self.q.source, &self.uid, self.q.current.as_ref(), &self.bg);
            }
        }
        self.merge_reactions(b.liked, Reaction::Like);
        if replace {
            self.prefetch = None;
        }
        self.q.merge_batch_tracks(&b.tracks, replace);
        if replace {
            self.advance(End::Restart);
        } else if self.q.current.is_none() {
            self.play_from_queue();
        } else if self.loaded {
            self.prefetch_next();
            self.publish_queue();
        }
    }

    pub(super) fn advance(&mut self, end: End) {
        if self.loaded {
            self.errors_in_row = 0;
        }
        let (kind, reason) = match end {
            End::Finished => ("trackFinished", "finish"),
            End::Skip => ("skip", "skip"),
            End::Dislike => ("dislike", "dislike"),
            End::Restart => ("skip", "other_track"),
        };
        let loops = self.q.list.as_ref().is_some_and(|l| matches!(l.after, After::Loop) || self.q.repeat == Repeat::All);
        if self.q.queue.is_empty() && !loops {
            self.publish_end(matches!(end, End::Finished));
        }
        self.end_current(Some(kind), true, reason);
        self.q.push_current_to_history();
        self.stop_audio();
        self.play_from_queue();
        if matches!(end, End::Skip | End::Dislike) {
            self.refresh_wave();
        }
    }

    pub(super) fn refresh_wave(&mut self) {
        if !self.q.is_wave() || self.wave.session.is_empty() {
            return;
        }
        let before = self.q.queue.len();
        self.q.retain_wave_refresh();
        if self.q.queue.len() != before {
            self.publish_queue();
        }
        if let Some((key, _)) = &self.prefetch {
            if !self.q.queue.iter().any(|t| key.matches(&t.id)) {
                self.prefetch = None;
            }
        }
        self.fetch_batch();
    }

    pub(super) fn set_allow_explicit(&mut self, allow: bool) {
        crate::api::ALLOW_EXPLICIT.store(allow, std::sync::atomic::Ordering::Relaxed);
        let wave = self.q.is_wave();
        let skip_current = !allow && self.q.current.as_ref().is_some_and(|t| t.explicit);
        self.q.apply_explicit_filter(allow, wave, skip_current);
        self.prefetch = None;
        if skip_current {
            if self.q.queue.is_empty() {
                self.publish_end(false);
            }
            self.end_current(Some("skip"), true, "skip");
            self.q.push_current_to_history();
            self.stop_audio();
        }
        if wave {
            self.wave.flush_feedback(self.api.clone(), &self.bg);
            self.wave.session.clear();
            self.wave.fetching = false;
            self.wave.batch_gen += 1;
        }
        if skip_current {
            self.play_from_queue();
        } else {
            self.publish_queue();
        }
        if wave {
            self.fetch_batch();
        }
    }

    pub(super) fn resume(&mut self) {
        let was_paused = self.paused;
        self.play();
        if was_paused && self.loaded && !self.paused {
            if self.ynison.session.is_none() {
                self.publish_start();
            } else {
                self.publish_status();
            }
        }
    }

    pub(super) fn play(&mut self) {
        self.paused = false;
        if let Some(pos) = self.held_pos.filter(|_| self.loaded && self.audio.is_none()) {
            if !self.restore_at(pos) {
                self.paused = true;
                self.error(NO_OUTPUT);
                return;
            }
        }
        let loaded = self.loaded;
        if let Some(l) = self.wave.listen.as_mut().filter(|_| loaded) {
            l.go();
        }
        if self.q.current.is_none() {
            if self.q.list.is_some() {
                self.play_from_queue();
                return;
            }
            if self.sh().status == Status::Ready {
                self.fetch_batch();
            }
        }
        if let Some(sink) = self.sink() {
            sink.play();
        }
    }

    pub(super) fn play_from_queue(&mut self) {
        let (next, wave_after) = self.q.pop_next();
        if let Some(src) = wave_after {
            self.wave.flush_feedback(self.api.clone(), &self.bg);
            self.set_source(src);
            self.wave.session.clear();
            self.feedback("radioStarted", None, None);
        }
        match next {
            Some(t) => {
                self.q.current = Some(t);
                self.start_current();
            }
            None => {
                self.q.current = None;
                self.current_buf = None;
                if self.q.list.is_some() {
                    self.paused = true;
                }
                self.release_output();
                self.gen += 1;
                let mut s = self.sh();
                s.track = None;
                s.loading = self.q.is_wave();
            }
        }
        if self.q.queue.is_empty() {
            self.fetch_batch();
        }
    }

    pub(super) fn prev(&mut self) {
        if self.loaded && self.pos() > 4.0 {
            self.cmd(Cmd::Seek(0.0));
            return;
        }
        if let Some(p) = self.q.pop_prev() {
            self.end_current(Some("skip"), false, "back_skip");
            self.stop_audio();
            self.q.current = Some(p);
            self.start_current();
        } else if self.loaded {
            self.cmd(Cmd::Seek(0.0));
        }
    }

    pub(super) fn apply_resume(&mut self, r: Resume) {
        let Some(track) = r.tracks.get(r.index).cloned() else { return };
        if !crate::api::allow_explicit() && track.explicit {
            self.fetch_batch();
            return;
        }
        self.end_current(Some("skip"), true, "other_track");
        self.stop_audio();
        self.clear_queue();
        self.q.reset();
        self.ynison.last_playback = None;
        self.q.repeat = r.repeat;
        self.q.shuffle = r.order.is_some();
        self.set_source(r.source);
        self.resume_at = Some((track.id.clone(), r.position));
        self.ynison.remote_load = Some(self.gen + 1);
        if self.q.is_wave() {
            self.feedback("radioStarted", None, None);
            self.q.queue.push_back(track);
        } else {
            self.q.restore_list(r.tracks, r.index, r.order);
        }
        self.play_from_queue();
        if self.q.is_wave() {
            self.fetch_batch();
        }
        self.sh().resumed = true;
    }
}
