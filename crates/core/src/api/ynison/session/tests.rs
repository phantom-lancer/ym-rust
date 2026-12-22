use super::*;
use crate::api::ynison::{hello, player_queue, Playable, APP};
use crate::player::Repeat;
use std::net::{TcpListener, TcpStream};
use tungstenite::WebSocket;

fn queue() -> Now {
    Now {
        entity_type: "PLAYLIST",
        entity_id: "1:3".into(),
        from: "test".into(),
        tracks: ["1", "2", "1"]
            .iter()
            .map(|id| Playable { id: id.to_string(), album_id: String::new(), title: String::new(), batch_id: String::new() })
            .collect(),
        index: 2,
        shuffle_indices: Some(vec![1, 2, 0]),
        repeat: Repeat::Off,
        playback: Playback { duration_ms: 10_000, progress_ms: 100, paused: false },
        seeds: vec![],
        session: String::new(),
    }
}

#[test]
fn shadow_does_not_claim_playback_and_active_reports_volume() {
    let shadow = hello("pc", None);
    let active = hello("pc", Some(0.75));
    for msg in [&shadow, &active] {
        assert_eq!(msg["update_full_state"]["is_currently_active"], false);
        assert_eq!(msg["update_full_state"]["player_state"]["status"]["version"]["version"], 0);
        assert_eq!(msg["activity_interception_type"], "DO_NOT_INTERCEPT_BY_DEFAULT");
    }
    assert_eq!(shadow["update_full_state"]["device"]["is_shadow"], true);
    let device = &active["update_full_state"]["device"];
    assert_eq!(device["is_shadow"], false);
    assert_eq!(device["capabilities"]["can_be_player"], true);
    assert_eq!(device["capabilities"]["can_be_remote_controller"], false);
    assert_eq!(device["volume_info"]["volume"], 0.75);
    assert_eq!(device["info"]["app_name"], APP);
}

#[test]
fn latest_status_is_combined_with_pending_queue() {
    for repeat in [Repeat::Off, Repeat::One, Repeat::All] {
        let mut pending = Pending::default();
        let mut now = queue();
        now.repeat = repeat;
        let mut playback = now.playback;
        pending.push(Update::Queue(now));
        playback.progress_ms = 9_000;
        playback.paused = true;
        pending.push(Update::Status(playback));
        let msg = pending.player_request("pc", 100, false).unwrap();
        let state = parse(&msg["update_player_state"]).unwrap();
        assert_eq!(state.progress_ms, 9_000);
        assert!(state.paused);
        assert_eq!(state.index, 2);
        assert_eq!(state.repeat, repeat);
        assert_eq!(state.shuffle_indices.unwrap(), [1, 2, 0]);
        assert_eq!(msg["activity_interception_type"], "DO_NOT_INTERCEPT_BY_DEFAULT");
    }
}

#[test]
fn wave_recommendations_have_source_and_batch() {
    let mut now = queue();
    now.entity_type = "RADIO";
    now.session = "s".into();
    now.seeds = vec!["artist:5".into(), "setting:rock".into()];
    now.index = 0;
    now.shuffle_indices = None;
    now.tracks[2].batch_id = "batch".into();
    let q = player_queue(&now, &version("pc", 2));
    let wave = &q["queue"]["wave_queue"];
    assert_eq!(wave["entity_options"]["wave_entity_optional"]["seeds"], json!(now.seeds));
    assert_eq!(wave["recommended_playable_list"][0]["track_info"]["batch_id_optional"], "batch");
    assert_eq!(q["playable_list"][1]["playable_id"], "2");
    assert!(q.get("shuffle_optional").is_none());
}

#[test]
fn ignores_echoes_duplicates_and_late_events() {
    let mut pending = Pending::default();
    pending.push(Update::Queue(queue()));
    let mut state = pending.player_request("pc", 10, true).unwrap()["update_player_state"].take();
    let mut versions = Versions::default();
    state["active_device_id_optional"] = json!("pc");
    state["timestamp_ms"] = json!("100");
    assert!(versions.observe(&state, "pc", false).is_empty());
    state["player_state"]["status"]["version"] = version("phone", 20);
    state["timestamp_ms"] = json!("101");
    assert!(matches!(versions.observe(&state, "pc", false).as_slice(), [Event::Player(_, Change::Status)]));
    assert!(versions.observe(&state, "pc", false).is_empty());
    state["active_device_id_optional"] = json!("phone");
    state["timestamp_ms"] = json!("99");
    assert!(versions.observe(&state, "pc", false).is_empty());
    state["timestamp_ms"] = json!("102");
    assert!(matches!(versions.observe(&state, "pc", false).as_slice(), [Event::Lost]));
}

#[test]
fn stale_local_updates_cannot_overwrite_phone_after_disconnect() {
    let (mut session, updates, events) = Session::channel();
    let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
    let mut pending = Pending::default();
    pending.push(Update::Queue(queue()));
    let mut state = pending.player_request("phone", 60, true).unwrap()["update_player_state"].take();
    assert!(!worker.receive(&state, true).unwrap());
    state["active_device_id_optional"] = json!("pc");
    session.send(Update::Queue(queue()));
    assert!(worker.receive(&state, false).unwrap());
    assert!(matches!(session.poll(), Some(Event::Player(_, Change::Both))));
    assert!(worker.drain());
    assert!(worker.pending.queue.is_none());
    state["active_device_id_optional"] = json!("phone");
    session.send(Update::Leave(Some(queue().playback), mpsc::channel().0));
    assert!(!worker.receive(&state, false).unwrap());
}

#[test]
fn reconnect_does_not_send_pending_position_for_a_different_queue() {
    let (session, updates, events) = Session::channel();
    let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
    worker.queue_version = Some(45);
    session.send(Update::Status(queue().playback));
    let state = json!({
        "active_device_id_optional": "phone",
        "player_state": {
            "player_queue": {"version":version("phone", 60)},
            "status":{"version":version("phone", 61)}
        }
    });
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let tcp = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut socket = WebSocket::from_raw_socket(MaybeTlsStream::Plain(tcp), tungstenite::protocol::Role::Client, None);
    worker.exchange(&mut socket, &state).unwrap();
    assert_eq!(worker.sent, 0);
}

#[test]
fn socket_handles_play_seek_volume_ping_and_final_pause_on_one_connection() {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = server.local_addr().unwrap();
    let (mut session, updates, events) = Session::channel();
    let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
    let handle = std::thread::spawn(move || {
        let tcp = TcpStream::connect(addr).unwrap();
        tcp.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let (mut socket, _) = tungstenite::client(format!("ws://{addr}"), MaybeTlsStream::Plain(tcp)).unwrap();
        worker.exchange(&mut socket, &json!({})).unwrap();
    });
    let (tcp, _) = server.accept().unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut peer = tungstenite::accept(tcp).unwrap();
    let read = |ws: &mut WebSocket<TcpStream>| -> Value { serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap() };
    session.send(Update::Queue(queue()));
    let msg = read(&mut peer);
    assert_eq!(msg["activity_interception_type"], "INTERCEPT_EAGER");
    assert_eq!(msg["update_player_state"]["player_state"]["status"]["paused"], false);
    peer.send(Message::Ping(Default::default())).unwrap();
    assert!(matches!(peer.read().unwrap(), Message::Pong(_)));
    let status = Playback { progress_ms: 1234, ..queue().playback };
    session.send(Update::Status(status));
    let msg = read(&mut peer);
    assert_eq!(msg["update_playing_status"]["playing_status"]["progress_ms"], 1234);
    assert!(msg.get("update_player_state").is_none());
    session.send(Update::Volume(0.75));
    assert_eq!(read(&mut peer)["update_volume_info"]["volume_info"]["volume"], 0.75);
    let state = json!({"active_device_id_optional":"pc", "devices":[{
        "info":{"device_id":"pc"}, "volume_info":{"volume":0.25,"version":version("phone",101)}
    }]});
    peer.send(Message::text(state.to_string())).unwrap();
    let event = session.rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(event, Event::Volume(0.25)));
    session.send(Update::Leave(Some(status), mpsc::channel().0));
    assert!(matches!(peer.read().unwrap(), Message::Ping(_)));
    peer.flush().unwrap();
    let msg = read(&mut peer);
    let last = &msg["update_playing_status"]["playing_status"];
    assert_eq!(last["paused"], true);
    assert_eq!(last["progress_ms"], 1234);
    peer.send(Message::text(json!({"player_state":{"status":last}}).to_string())).unwrap();
    handle.join().unwrap();
    assert!(matches!(session.poll(), Some(Event::Lost)));
}
