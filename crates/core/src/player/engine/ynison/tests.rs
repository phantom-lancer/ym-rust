use super::*;
use crate::api::Track;
use crate::audio::{decode::Decoded, output::Output, stream::Buf};
use rodio::{buffer::SamplesBuffer, Sink};
use crate::player::{After, Cmd, ListKind, Repeat, Source};
use std::sync::Arc;
use std::time::Duration;

fn engine() -> Engine {
    Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default())
}

fn track(id: u32) -> Track {
    crate::api::parse_track(&serde_json::json!({"id":id, "title":"t", "durationMs":120000})).unwrap()
}

fn source() -> Source {
    Source::List { kind: ListKind::Album, id: "5".into(), title: String::new() }
}

#[test]
fn next_track_does_not_inherit_the_finished_sinks_position() {
    use crate::player::engine::output::prepare_sink;

    // Дочитываем 1:41 без звуковой карты и без ожидания в реальном времени.
    let (mut sink, mut audio) = Sink::new_idle();
    sink.append(SamplesBuffer::new(1, 1000, vec![0.0_f32; 101_000]));
    for _ in 0..102_000 {
        if sink.empty() {
            break;
        }
        audio.next();
    }
    assert!(sink.empty());
    assert!(sink.get_pos() >= Duration::from_secs(100));

    let mut next_audio = None;
    prepare_sink(&mut sink, || {
        let (next, output) = Sink::new_idle();
        next_audio = Some(output);
        next
    });
    sink.append(SamplesBuffer::new(1, 1000, vec![0.0_f32; 110_000]));
    sink.play();
    let mut e = engine();
    let (session, updates, _events) = Session::channel();
    e.ynison.session = Some(session);
    e.q.current = Some(track(2));
    e.loaded = true;
    e.paused = false;
    e.held_pos = Some(sink.get_pos().as_secs_f32());
    e.publish_start();
    let (_, Update::Queue(now)) = updates.try_recv().unwrap() else { panic!() };
    assert_eq!(now.playback.progress_ms, 0);

    let mut audio = next_audio.unwrap_or(audio);
    for _ in 0..8_000 {
        audio.next();
    }
    e.held_pos = Some(sink.get_pos().as_secs_f32());
    e.cmd(Cmd::PlayPause);
    let (_, Update::Status(status)) = updates.try_recv().unwrap() else { panic!() };
    assert!(status.paused);
    assert!(status.progress_ms.abs_diff(8_000) <= 10);
}

#[test]
fn transition_publishes_one_consistent_snapshot_before_the_mixer_reads() {
    use crate::player::PrefetchKey;

    #[derive(Debug, PartialEq)]
    enum Mode { Auto, Prefetch, Next, Crossfade, Repeat }

    for mode in [Mode::Auto, Mode::Prefetch, Mode::Next, Mode::Crossfade, Mode::Repeat] {
        let mut e = engine();
        let (mut old, mut new) = (track(1), track(2));
        old.duration_ms = 110_540;
        new.duration_ms = 140_300;
        new.title = "Второй трек".into();
        e.cmd(Cmd::PlayList { source: source(), tracks: vec![old, new], start: 0, after: After::Loop });
        let (session, updates, _events) = Session::channel();
        e.ynison.session = Some(session);
        let (out, _mixer) = Output::for_test();
        let (sink, mut samples) = Sink::new_idle();
        sink.append(SamplesBuffer::new(1, 1000, vec![0.0_f32; 110_544]));
        let fade = mode == Mode::Crossfade;
        for _ in 0..if fade { 109_000 } else { 111_000 } {
            if sink.empty() {
                break;
            }
            samples.next();
        }
        assert_eq!(sink.empty(), !fade);
        e.audio = Some((out, sink));
        e.loaded = true;
        e.paused = false;
        assert!(e.pos() > 108.0);
        let buf = Buf::from_bytes(include_bytes!("../../../../tests/fixtures/silence.mp3"));
        let audio = || (buf.clone(), Decoded::open(buf.reader()).unwrap(), "MP3".into());
        e.current_buf = Some(buf.clone());
        if mode != Mode::Auto {
            e.prefetch = Some((PrefetchKey::current("2"), audio()));
        }
        match mode {
            Mode::Auto => {
                e.tick();
                assert!(updates.try_recv().is_err());
                e.handle(Msg::Audio { gen: e.gen, res: Ok(audio()) });
            }
            Mode::Next => e.cmd(Cmd::Next),
            Mode::Crossfade => {
                e.crossfade = Duration::from_secs(2);
                assert!(e.crossfade_due());
                e.tick();
                assert!(e.fading.is_some());
            }
            Mode::Repeat => {
                e.q.repeat = Repeat::One;
                e.tick();
                let (_, Update::Status(status)) = updates.try_recv().unwrap() else { panic!() };
                assert_eq!(status.progress_ms, 0);
                assert_eq!(status.duration_ms, 110_540);
                assert_eq!(e.q.current.as_ref().unwrap().id, "1");
                continue;
            }
            Mode::Prefetch => e.tick(),
        }
        let (_, Update::Queue(now)) = updates.try_recv().unwrap() else { panic!("{mode:?}") };
        assert_eq!(now.index, 1, "{mode:?}");
        assert_eq!(now.tracks[now.index].id, "2", "{mode:?}");
        assert_eq!(now.tracks[now.index].title, "Второй трек");
        assert_eq!(now.playback.duration_ms, 140_300, "{mode:?}");
        assert_eq!(now.playback.progress_ms, 0, "{mode:?}");
        assert!(!now.playback.paused);
        assert!(updates.try_recv().is_err());
    }
}

#[test]
fn restored_position_survives_starting_the_next_source() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut e = engine();
    e.cmd(Cmd::PlayList { source: source(), tracks: vec![track(1), track(2)], start: 0, after: After::Loop });
    e.cmd(Cmd::Next);
    e.resume_at = Some(("2".into(), 1.5));
    let (out, mut samples) = Output::for_test();
    let sink = out.sink();
    e.audio = Some((out, sink));
    let (session, updates, _events) = Session::channel();
    e.ynison.session = Some(session);
    let buf = Buf::from_bytes(&include_bytes!("../../../../tests/fixtures/silence.mp3").repeat(100));
    let src = Decoded::open(buf.reader()).unwrap();
    // try_seek ждёт подтверждения от микшера. Воспроизведение остаётся на паузе.
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done.load(Ordering::Relaxed) && Instant::now() < deadline {
                samples.next();
            }
        });
        e.play_loaded((buf, src, "MP3".into()));
        done.store(true, Ordering::Relaxed);
    });
    let (_, Update::Queue(now)) = updates.try_recv().unwrap() else { panic!() };
    assert_eq!(now.index, 1);
    assert_eq!(now.tracks[now.index].id, "2");
    assert!(now.playback.paused);
    assert_eq!(now.playback.progress_ms, 1500);
}

#[test]
fn restored_track_does_not_claim_session_until_played() {
    let mut e = engine();
    e.api = Some(crate::api::Api::new(""));
    e.q.current = Some(track(1));
    e.loaded = true;
    e.held_pos = Some(35.0);
    e.publish_start();
    e.cmd(Cmd::Repeat(Repeat::One));
    e.cmd(Cmd::Volume(0.9));
    assert!(e.ynison.session.is_none());
    let (done, rx) = mpsc::channel();
    e.leave(done);
    rx.recv_timeout(Duration::from_secs(1)).unwrap();
}

#[test]
fn playlist_snapshot_keeps_duplicates_and_actual_order_after_jump_and_enqueue() {
    let mut e = engine();
    e.cmd(Cmd::PlayList { source: source(), tracks: vec![track(7), track(8), track(7), track(9)], start: 0, after: After::Loop });
    e.cmd(Cmd::Jump(1));
    e.cmd(Cmd::Enqueue { tracks: vec![track(10)], next: true });
    let now = e.ynison_now().unwrap();
    assert_eq!(now.index, 2);
    assert_eq!(now.tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["7", "8", "7", "10", "9"]);
    e.cmd(Cmd::Shuffle(true));
    let now = e.ynison_now().unwrap();
    let order = now.shuffle_indices.unwrap();
    assert_eq!(order[2], now.index);
    let next: Vec<_> = order[3..].iter().map(|&i| &now.tracks[i].id).collect();
    assert_eq!(next, e.q.queue.iter().map(|t| &t.id).collect::<Vec<_>>());
    e.cmd(Cmd::Shuffle(false));
    assert_eq!(e.q.queue.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["9", "10"]);
}

#[test]
fn phone_volume_is_reported_without_attenuating_audio_twice() {
    let mut e = engine();
    e.cmd(Cmd::Volume(1.0));
    e.cmd(Cmd::SystemVolume(4, 15));
    e.ynison.reset();
    assert_eq!(e.ynison.system_volume, Some(4.0 / 15.0));
    let (session, updates, _events) = Session::channel();
    e.ynison.session = Some(session);
    e.cmd(Cmd::SystemVolume(6, 15));
    e.cmd(Cmd::SystemVolume(9, 15));
    assert!(updates.try_recv().is_err());
    e.ynison.volume_due = Some(Instant::now());
    e.tick_ynison();
    assert!(matches!(updates.try_recv(), Ok((_, Update::Volume(0.6)))));
    assert_eq!(e.gain(), 1.0);
    e.cmd(Cmd::SystemVolume(9, 15));
    e.cmd(Cmd::SystemVolume(1, 0));
    assert!(e.ynison.volume_due.is_none());
    e.cmd(Cmd::SystemVolume(0, 15));
    e.ynison.volume_due = Some(Instant::now());
    e.tick_ynison();
    assert!(matches!(updates.try_recv(), Ok((_, Update::Volume(0.0)))));
}

#[test]
fn status_queue_and_volume_are_sent_separately() {
    let mut e = engine();
    e.cmd(Cmd::PlayList { source: source(), tracks: vec![track(1), track(2)], start: 0, after: After::Loop });
    let (session, updates, _events) = Session::channel();
    e.ynison.session = Some(session);
    e.loaded = true;
    e.paused = false;
    e.held_pos = Some(37.5);
    e.publish_start();
    let (_, Update::Queue(now)) = updates.try_recv().unwrap() else { panic!() };
    assert!(!now.playback.paused);
    assert_eq!(now.playback.progress_ms, 37_500);
    e.cmd(Cmd::PlayPause);
    assert!(matches!(updates.try_recv(), Ok((_, Update::Status(Playback { paused: true, .. })))));
    e.cmd(Cmd::Seek(19.0));
    e.cmd(Cmd::Prev);
    e.cmd(Cmd::Volume(2.0));
    assert!(updates.try_recv().is_err());
    e.ynison.seek_due = Some(Instant::now());
    e.ynison.volume_due = Some(Instant::now());
    e.tick();
    assert!(matches!(updates.try_recv(), Ok((_, Update::Status(Playback { progress_ms: 0, .. })))));
    assert!(matches!(updates.try_recv(), Ok((_, Update::Volume(1.0)))));
    e.cmd(Cmd::Repeat(Repeat::All));
    e.cmd(Cmd::Enqueue { tracks: vec![track(3)], next: false });
    e.cmd(Cmd::Shuffle(true));
    for _ in 0..3 {
        assert!(matches!(updates.try_recv(), Ok((_, Update::Queue(Now { repeat: Repeat::All, .. })))));
    }
    e.cmd(Cmd::Seek(12.5));
    e.leave(mpsc::channel().0);
    assert!(matches!(updates.try_recv(), Ok((_, Update::Leave(Some(Playback { paused: true, progress_ms: 12_500, .. }), _)))));
}

#[test]
fn wave_uses_all_recommendations_and_source_seeds() {
    let mut e = engine();
    e.set_source(Source::Seed { station: "artist:5,genre:pop".into(), header: String::new(), title: String::new() });
    e.wave.session = "radio".into();
    e.q.current = Some(track(1));
    e.q.queue.extend((2..32).map(track));
    let now = e.ynison_now().unwrap();
    assert_eq!(now.tracks.len(), 31);
    assert_eq!(now.seeds, ["artist:5", "genre:pop"]);
}

#[test]
fn end_of_queue_sends_pause_before_clearing_track() {
    let mut e = engine();
    let (session, updates, _events) = Session::channel();
    e.ynison.session = Some(session);
    e.q.current = Some(track(1));
    e.loaded = true;
    e.paused = false;
    e.finish_track();
    assert!(e.q.current.is_none());
    assert!(matches!(updates.try_recv(), Ok((_, Update::Status(Playback { progress_ms: 120_000, paused: true, .. })))));
}

#[test]
fn remote_repeat_does_not_reload_or_seek_to_old_status() {
    let mut e = engine();
    e.cmd(Cmd::PlayList { source: source(), tracks: vec![track(1)], start: 0, after: After::Loop });
    let (session, updates, events) = Session::channel();
    e.ynison.session = Some(session);
    e.loaded = true;
    e.paused = false;
    e.held_pos = Some(22.0);
    let playing = Playing {
        entity_type: "ALBUM".into(),
        entity_id: "5".into(),
        track_ids: vec!["1".into()],
        repeat: Repeat::One,
        progress_ms: 100,
        ..Playing::default()
    };
    events.send(Event::Player(playing, Change::Queue)).unwrap();
    e.poll_ynison();
    assert_eq!(e.q.repeat, Repeat::One);
    assert_eq!(e.pos(), 22.0);
    assert!(e.loaded && !e.paused);
    assert!(updates.try_recv().is_err());
}

#[test]
fn remote_pause_and_handoff_do_not_echo_or_write_on_leave() {
    let mut e = engine();
    let (session, updates, events) = Session::channel();
    e.ynison.session = Some(session);
    e.q.current = Some(track(1));
    e.loaded = true;
    e.held_pos = Some(5.0);
    e.paused = false;
    let state = Playing { track_ids: vec!["1".into()], paused: true, progress_ms: 36_500, ..Playing::default() };
    events.send(Event::Player(state, Change::Status)).unwrap();
    events.send(Event::Volume(0.25)).unwrap();
    e.poll_ynison();
    assert!(e.paused);
    assert_eq!(e.pos(), 36.5);
    assert_eq!(e.volume, 0.25);
    e.paused = false;
    events.send(Event::Lost).unwrap();
    e.poll_ynison();
    assert!(e.paused && e.ynison.session.is_none());
    e.leave(mpsc::channel().0);
    assert!(updates.try_recv().is_err());
}
