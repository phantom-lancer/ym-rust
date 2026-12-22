//! Чистая логика очереди воспроизведения: шаффл, повторы, история и фильтр треков 18+.

use std::collections::VecDeque;

use crate::api::Track;

use super::{After, Repeat, Source};

/// Перемешивание без лишних зависимостей (xorshift от времени).
pub fn shuffle<T>(v: &mut [T]) {
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
        | 1;
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.swap(i, (x % (i as u64 + 1)) as usize);
    }
}

pub(super) struct ListPlay {
    pub deferred: VecDeque<Track>,
    pub all: Vec<Track>,
    pub after: After,
}

#[derive(Default)]
pub(super) struct QueueState {
    pub source: Source,
    pub list: Option<ListPlay>,
    pub queue: VecDeque<Track>,
    /// Сколько треков в начале очереди вернулось туда по «назад»: пропуск в волне их не сбрасывает.
    pub returned: usize,
    pub history: Vec<Track>,
    /// Сколько последних записей истории относится к текущему проходу списка.
    pub list_history: usize,
    pub current: Option<Track>,
    pub repeat: Repeat,
    pub shuffle: bool,
}

impl QueueState {
    pub fn reset(&mut self) {
        self.queue.clear();
        self.returned = 0;
        self.history.clear();
        self.list_history = 0;
        self.current = None;
        self.list = None;
        self.source = Source::Wave;
    }

    pub fn clear_queue(&mut self) {
        self.queue.clear();
        self.returned = 0;
    }

    pub fn set_source(&mut self, src: Source) {
        // Повтора списка в волне нет: при включении волны снимается только Repeat::All.
        if src.station().is_some() && self.repeat == Repeat::All {
            self.repeat = Repeat::Off;
        }
        self.source = src;
    }

    pub fn is_wave(&self) -> bool {
        self.list.is_none() && self.source.station().is_some()
    }

    pub fn trim_history(&mut self) {
        // Пока играет список, Ynison нужны все позиции текущего прохода.
        let limit = if self.list.is_some() { self.list_history.max(50) } else { 50 };
        if self.history.len() > limit {
            let n = self.history.len() - limit;
            self.history.drain(..n);
        }
    }

    pub fn push_current_to_history(&mut self) {
        if let Some(cur) = self.current.take() {
            self.history.push(cur);
            self.list_history += 1;
            self.trim_history();
        }
    }

    pub fn blocked_list(&self) -> bool {
        !crate::api::allow_explicit()
            && self.list.as_ref().is_some_and(|list| !list.all.is_empty() && list.all.iter().all(|t| t.explicit))
    }

    pub fn defer_explicit(&mut self) {
        if let Some(list) = &mut self.list {
            self.queue.retain(|track| {
                if track.explicit {
                    list.deferred.push_back(track.clone());
                }
                !track.explicit
            });
        }
    }

    pub fn prepare_play_list(&mut self, mut tracks: Vec<Track>, start: usize, after: After) {
        self.list_history = 0;
        self.trim_history();
        for (i, t) in tracks.iter_mut().enumerate() {
            t.queue_index = i;
        }
        let start = start.min(tracks.len() - 1);
        let mut order: Vec<Track> = tracks.clone();
        order.rotate_left(start);
        let first = order.remove(0);
        if self.shuffle {
            shuffle(&mut order);
        }
        self.queue.push_back(first);
        self.queue.extend(order);
        self.list = Some(ListPlay { deferred: VecDeque::new(), all: tracks, after });
    }

    /// В Ynison порядок уже выбран. Повторно перемешивать список при восстановлении нельзя.
    pub fn restore_list(&mut self, mut tracks: Vec<Track>, index: usize, order: Option<Vec<usize>>) {
        for (i, t) in tracks.iter_mut().enumerate() {
            t.queue_index = i;
        }
        let order = order.unwrap_or_else(|| (0..tracks.len()).collect());
        let Some(pos) = order.iter().position(|&i| i == index) else { return };
        self.history.extend(order[..pos].iter().map(|&i| tracks[i].clone()));
        self.list_history = self.history.len();
        self.queue.extend(order[pos..].iter().map(|&i| tracks[i].clone()));
        self.list = Some(ListPlay { deferred: VecDeque::new(), all: tracks, after: After::Loop });
    }

    pub fn enqueue(&mut self, mut tracks: Vec<Track>, next: bool) {
        for t in &mut tracks {
            t.queue_index = usize::MAX;
        }
        if next {
            for t in tracks.into_iter().rev() {
                self.queue.push_front(t);
            }
        } else {
            self.queue.extend(tracks);
        }
    }

    pub fn set_shuffle(&mut self, on: bool) -> bool {
        if self.shuffle == on {
            return false;
        }
        self.shuffle = on;
        if self.list.is_none() {
            return false;
        }
        let mut v: Vec<Track> = self.queue.drain(..).collect();
        if on {
            shuffle(&mut v);
        } else {
            // Сохраняем несыгранные дубликаты и ручные добавления.
            v.sort_by_key(|t| t.queue_index);
        }
        self.queue.extend(v);
        true
    }

    pub fn jump(&mut self, i: usize) -> bool {
        if i >= self.queue.len() {
            return false;
        }
        let skipped: Vec<Track> = self.queue.drain(..i).collect();
        if let Some(cur) = self.current.take() {
            self.history.push(cur);
            self.list_history += 1;
        }
        self.list_history += skipped.len();
        self.history.extend(skipped);
        self.trim_history();
        true
    }

    pub fn merge_batch_tracks(&mut self, tracks: &[Track], replace: bool) {
        if replace {
            self.queue.clear();
            self.returned = 0;
        }
        let queued = |t: &Track| {
            self.queue.iter().any(|q| q.id == t.id) || (!replace && self.current.as_ref().is_some_and(|c| c.id == t.id))
        };
        let no_explicit = !crate::api::allow_explicit();
        let next: Vec<Track> = tracks.iter().filter(|t| !(queued(t) || no_explicit && t.explicit)).cloned().collect();
        self.queue.extend(next);
    }

    /// Убирает несыгранные треки волны при пропуске, сохраняя возвращённые по «назад» и ручные.
    pub fn retain_wave_refresh(&mut self) {
        let back: Vec<Track> = self.queue.drain(..self.returned.min(self.queue.len())).collect();
        self.queue.retain(|t| t.batch_id.is_empty());
        for t in back.into_iter().rev() {
            self.queue.push_front(t);
        }
    }

    /// Фильтрация очереди при смене переключателя «Треки 18+».
    pub fn apply_explicit_filter(&mut self, allow: bool, wave: bool, skip_current: bool) {
        if wave {
            self.queue.retain(|t| t.batch_id.is_empty());
        }
        if !allow {
            if self.blocked_list() {
                if skip_current {
                    self.queue.push_front(self.current.as_ref().unwrap().clone());
                }
                self.defer_explicit();
            } else {
                self.queue.retain(|t| !t.explicit);
            }
        }
    }

    /// Берёт следующий трек из очереди. Возвращает `Some(Source)`, если список перешёл в волну.
    pub fn pop_next(&mut self) -> (Option<Track>, Option<Source>) {
        let blocked_list = self.blocked_list();
        if blocked_list {
            self.defer_explicit();
        } else if crate::api::allow_explicit() {
            if let Some(list) = &mut self.list {
                self.queue.append(&mut list.deferred);
            }
        } else {
            self.queue.retain(|t| !t.explicit);
        }
        let mut wave_after = None;
        if self.queue.is_empty() && self.list.is_some() && !blocked_list {
            self.list_history = 0;
            self.trim_history();
            match (&self.list, self.repeat) {
                (Some(l), Repeat::All) => {
                    let all = l.all.clone();
                    self.queue.extend(all);
                }
                _ => {
                    if let Some(l) = self.list.take() {
                        match l.after {
                            After::Loop => {
                                let mut all = l.all.clone();
                                if self.shuffle {
                                    shuffle(&mut all);
                                }
                                self.queue.extend(all);
                                self.list = Some(l);
                            }
                            After::Wave(src) => wave_after = Some(src),
                        }
                    }
                }
            }
        }
        if !crate::api::allow_explicit() {
            self.queue.retain(|t| !t.explicit);
        }
        self.returned = self.returned.saturating_sub(1);
        (self.queue.pop_front(), wave_after)
    }

    /// Берёт предыдущий трек из истории, возвращая текущий в начало очереди.
    pub fn pop_prev(&mut self) -> Option<Track> {
        if !crate::api::allow_explicit() {
            self.history.retain(|t| !t.explicit);
        }
        let p = self.history.pop()?;
        self.list_history = self.list_history.saturating_sub(1);
        if let Some(c) = self.current.take() {
            self.queue.push_front(c);
            self.returned += 1;
        }
        Some(p)
    }

    pub fn upcoming(&self, limit: usize) -> Vec<Track> {
        self.queue.iter().take(limit).cloned().collect()
    }

    pub fn find_in_wave(&self, track_id: &str) -> Option<Track> {
        self.current
            .iter()
            .chain(self.queue.iter())
            .chain(self.history.iter())
            .find(|w| w.id == track_id && !w.batch_id.is_empty())
            .cloned()
    }
}
