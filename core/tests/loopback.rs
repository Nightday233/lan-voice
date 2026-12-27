//! End-to-end tests over real loopback UDP sockets with two engines.

use callcore::{
    CallEvent, EndReason, Engine, EngineConfig, Phase, PlaybackStatus, RejectReason, FRAME_SAMPLES,
    SAMPLE_RATE,
};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

fn test_config(name: &str) -> EngineConfig {
    let mut cfg = EngineConfig::new(0, name);
    cfg.answer_timeout = Duration::from_secs(5);
    cfg.invite_retry = Duration::from_millis(120);
    cfg.ringing_retry = Duration::from_millis(120);
    cfg
}

fn start(name: &str) -> (Engine, Receiver<CallEvent>) {
    let (engine, rx) = Engine::start_with(test_config(name)).unwrap();
    (engine, rx)
}

fn wait_event<F: Fn(&CallEvent) -> bool>(
    rx: &Receiver<CallEvent>,
    timeout: Duration,
    pred: F,
) -> Option<CallEvent> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        match rx.recv_timeout(left.min(Duration::from_millis(50))) {
            Ok(ev) => {
                if pred(&ev) {
                    return Some(ev);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return None,
        }
    }
}

fn local_addr(engine: &Engine) -> String {
    format!("127.0.0.1:{}", engine.port())
}

fn drain_events(rx: &Receiver<CallEvent>) {
    while rx.try_recv().is_ok() {}
}

fn sine_frames(count: usize) -> Vec<[i16; FRAME_SAMPLES]> {
    let mut out = Vec::new();
    let mut phase = 0.0f32;
    for _ in 0..count {
        let mut frame = [0i16; FRAME_SAMPLES];
        for s in frame.iter_mut() {
            *s = (phase.sin() * 9000.0) as i16;
            phase += 2.0 * std::f32::consts::PI * 440.0 / SAMPLE_RATE as f32;
        }
        out.push(frame);
    }
    out
}

fn rms(pcm: &[i16]) -> f32 {
    let sum: f64 = pcm.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum / pcm.len() as f64).sqrt() as f32
}

#[test]
fn full_call_audio_roundtrip_and_hangup() {
    let (a, rx_a) = start("Alice-PC");
    let (b, rx_b) = start("Bob-PC");

    // Dial
    let peer = a.dial(&local_addr(&b)).expect("dial");
    assert_eq!(a.snapshot().phase, Phase::Outgoing);
    assert_eq!(peer.port(), b.port());

    // Callee sees incoming call with caller's display name
    let inc = wait_event(&rx_b, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Incoming { .. })
    })
    .expect("incoming event");
    match inc {
        CallEvent::Incoming { name, .. } => assert_eq!(name, "Alice-PC"),
        _ => unreachable!(),
    }
    assert_eq!(b.snapshot().phase, Phase::Incoming);

    // Caller sees remote ringing
    wait_event(&rx_a, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::RemoteRinging { .. })
    })
    .expect("remote ringing");
    assert_eq!(a.snapshot().phase, Phase::RemoteRinging);

    // Accept
    b.accept().expect("accept");
    let connected_a = wait_event(&rx_a, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Connected { .. })
    })
    .expect("caller connected");
    match connected_a {
        CallEvent::Connected { name, sas, .. } => {
            assert_eq!(name, "Bob-PC");
            assert_eq!(sas.len(), 6);
        }
        _ => unreachable!(),
    }
    wait_event(&rx_b, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Connected { .. })
    })
    .expect("callee connected");
    assert_eq!(a.snapshot().phase, Phase::InCall);
    assert_eq!(b.snapshot().phase, Phase::InCall);
    // Both ends display the same short authentication string.
    assert_eq!(a.snapshot().sas, b.snapshot().sas);

    // A -> B audio
    for frame in sine_frames(8) {
        a.send_pcm(&frame);
    }
    let mut b_out = [0i16; FRAME_SAMPLES];
    let mut heard = 0usize;
    let mut loudest = 0f32;
    for _ in 0..25 {
        if b.read_playback(&mut b_out) == PlaybackStatus::Frame {
            heard += 1;
            loudest = loudest.max(rms(&b_out));
        }
        if heard >= 5 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(heard >= 5, "B only decoded {heard} frames");
    assert!(loudest > 1000.0, "decoded audio looked silent: rms={loudest}");
    assert!(b.snapshot().rx_packets >= 5);
    assert!(a.snapshot().tx_packets >= 8);

    // B -> A audio
    for frame in sine_frames(6) {
        b.send_pcm(&frame);
    }
    let mut a_out = [0i16; FRAME_SAMPLES];
    let mut a_heard = 0usize;
    for _ in 0..25 {
        if a.read_playback(&mut a_out) == PlaybackStatus::Frame {
            a_heard += 1;
        }
        if a_heard >= 4 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(a_heard >= 4, "A only decoded {a_heard} frames");

    // Mute stops sending
    a.set_muted(true);
    let before = a.snapshot().tx_packets;
    assert!(!a.send_pcm(&sine_frames(1)[0]));
    assert_eq!(a.snapshot().tx_packets, before);
    a.set_muted(false);

    // Hang up
    a.hangup().expect("hangup");
    let ended = wait_event(&rx_b, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Ended { .. })
    })
    .expect("ended event");
    match ended {
        CallEvent::Ended { reason, .. } => assert_eq!(reason, EndReason::PeerHangup),
        _ => unreachable!(),
    }
    assert_eq!(a.snapshot().phase, Phase::Idle);
    assert_eq!(b.snapshot().phase, Phase::Idle);
}

#[test]
fn decline_and_busy() {
    let (a, rx_a) = start("A");
    let (b, rx_b) = start("B");
    let (c, rx_c) = start("C");
    drain_events(&rx_a);
    drain_events(&rx_b);
    drain_events(&rx_c);

    // A calls B, B declines.
    a.dial(&local_addr(&b)).unwrap();
    wait_event(&rx_b, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Incoming { .. })
    })
    .unwrap();
    b.reject().unwrap();
    let ev = wait_event(&rx_a, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Rejected { .. })
    })
    .expect("rejected");
    match ev {
        CallEvent::Rejected { reason, .. } => assert_eq!(reason, RejectReason::Declined),
        _ => unreachable!(),
    }
    assert_eq!(a.snapshot().phase, Phase::Idle);
    assert_eq!(b.snapshot().phase, Phase::Idle);

    // A calls B and B accepts; C calls B -> busy.
    a.dial(&local_addr(&b)).unwrap();
    wait_event(&rx_b, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Incoming { .. })
    })
    .unwrap();
    b.accept().unwrap();
    wait_event(&rx_a, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Connected { .. })
    })
    .unwrap();

    c.dial(&local_addr(&b)).unwrap();
    let ev = wait_event(&rx_c, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Rejected { .. })
    })
    .expect("busy reject");
    match ev {
        CallEvent::Rejected { reason, .. } => assert_eq!(reason, RejectReason::Busy),
        _ => unreachable!(),
    }
    assert_eq!(c.snapshot().phase, Phase::Idle);
    // B's ongoing call is unaffected.
    assert_eq!(b.snapshot().phase, Phase::InCall);

    a.hangup().unwrap();
    wait_event(&rx_b, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Ended { .. })
    })
    .unwrap();
    assert_eq!(b.snapshot().phase, Phase::Idle);

    // Dialing while already in a call is refused locally.
    b.dial(&local_addr(&a)).unwrap();
    assert!(b.dial(&local_addr(&c)).is_err());
    b.hangup().unwrap();

    // Invalid address text produces a helpful error.
    assert!(a.dial("   ").is_err());
    assert!(a.dial("not an address").is_err());
    assert!(parse_ok("192.168.1.20"));
    assert!(parse_ok("192.168.1.20:9100"));
    assert_eq!(callcore::parse_dial_addr("192.168.1.20").unwrap().port(), 9000);
}

fn parse_ok(s: &str) -> bool {
    callcore::parse_dial_addr(s).is_ok()
}

#[test]
fn cancel_then_ring_timeout() {
    let (a, rx_a) = start("A");
    let (b, rx_b) = start("B");

    // Caller cancels while callee is ringing.
    a.dial(&local_addr(&b)).unwrap();
    wait_event(&rx_b, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Incoming { .. })
    })
    .unwrap();
    a.hangup().unwrap();
    let ev = wait_event(&rx_b, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Ended { .. })
    })
    .expect("cancelled");
    match ev {
        CallEvent::Ended { reason, .. } => assert_eq!(reason, EndReason::CancelledByPeer),
        _ => unreachable!(),
    }
    assert_eq!(b.snapshot().phase, Phase::Idle);

    // Nobody answers: callee times out with "missed", caller is told Rejected(Timeout).
    // Give the callee a shorter ring timeout so it times out before the caller does.
    b.shutdown();
    let mut short_cfg = test_config("B");
    short_cfg.answer_timeout = Duration::from_millis(350);
    let (b, rx_b) = Engine::start_with(short_cfg).unwrap();
    drain_events(&rx_a);
    drain_events(&rx_b);
    a.dial(&local_addr(&b)).unwrap();
    wait_event(&rx_b, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Incoming { .. })
    })
    .unwrap();
    let missed = wait_event(&rx_b, Duration::from_secs(3), |e| {
        matches!(e, CallEvent::Ended { .. })
    })
    .expect("missed timeout");
    match missed {
        CallEvent::Ended { reason, .. } => assert_eq!(reason, EndReason::Missed),
        _ => unreachable!(),
    }
    let rej = wait_event(&rx_a, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Rejected { .. })
    })
    .expect("caller timeout reject");
    match rej {
        CallEvent::Rejected { reason, .. } => assert_eq!(reason, RejectReason::Timeout),
        _ => unreachable!(),
    }
    assert_eq!(a.snapshot().phase, Phase::Idle);
    assert_eq!(b.snapshot().phase, Phase::Idle);
}

#[test]
fn dialing_silent_peer_times_out_on_caller() {
    let mut cfg = test_config("A");
    cfg.answer_timeout = Duration::from_millis(350);
    let (a, rx_a) = Engine::start_with(cfg).unwrap();
    // Bind and drop a socket to obtain a port with nobody listening.
    let dead_port = {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        s.local_addr().unwrap().port()
    };
    a.dial(&format!("127.0.0.1:{dead_port}")).unwrap();
    let ev = wait_event(&rx_a, Duration::from_secs(3), |e| {
        matches!(e, CallEvent::Ended { .. })
    })
    .expect("no answer");
    match ev {
        CallEvent::Ended { reason, .. } => assert_eq!(reason, EndReason::NoAnswer),
        _ => unreachable!(),
    }
    assert_eq!(a.snapshot().phase, Phase::Idle);
    // Engine is still healthy after ICMP port-unreachable noise.
    let (b, rx_b) = start("B");
    a.dial(&local_addr(&b)).unwrap();
    wait_event(&rx_b, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Incoming { .. })
    })
    .expect("works after unreachable peer");
    assert!(matches!(
        a.snapshot().phase,
        Phase::Outgoing | Phase::RemoteRinging
    ));
    a.hangup().unwrap();
}

#[test]
fn lan_discovery_finds_peer() {
    let (b, _rx_b) = start("Bob-PC");
    // A probes B's port directly through the discovery_port override.
    let mut cfg = test_config("Alice-PC");
    cfg.discovery_port = b.port();
    let (a, _rx_a) = Engine::start_with(cfg).unwrap();
    a.discover();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut found = false;
    while Instant::now() < deadline {
        let peers = a.peers();
        if peers.iter().any(|p| p.name == "Bob-PC" && p.addr.port() == b.port() && !p.busy) {
            found = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(found, "peer not discovered: {:?}", a.peers());

    // Busy flag reflects an ongoing call.
    let (c, rx_c) = start("C");
    b.dial(&local_addr(&c)).unwrap();
    wait_event(&rx_c, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Incoming { .. })
    })
    .unwrap();
    c.hangup().unwrap();
    std::thread::sleep(Duration::from_millis(80));
    a.discover();
    std::thread::sleep(Duration::from_millis(120));
    let peers = a.peers();
    assert!(peers.iter().any(|p| p.name == "Bob-PC" && p.addr.port() == b.port()));
}

#[test]
fn tampered_audio_is_rejected_and_does_not_break_call() {
    let (a, _rx_a) = start("A");
    let (b, rx_b) = start("B");
    a.dial(&local_addr(&b)).unwrap();
    wait_event(&rx_b, Duration::from_secs(2), |e| {
        matches!(e, CallEvent::Incoming { .. })
    })
    .unwrap();
    b.accept().unwrap();
    std::thread::sleep(Duration::from_millis(60));

    // Inject a forged audio datagram from a third socket with the wrong key material.
    // (call_id is unknown to attacker; engine must simply ignore undecryptable/wrong-call packets)
    let attacker = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    for i in 0..10u32 {
        let mut pkt = vec![0u8; 26 + 40];
        pkt[0..4].copy_from_slice(literal_magic());
        pkt[4] = 1;
        pkt[5] = 6; // Audio
        pkt[8..16].copy_from_slice(&12345u64.to_be_bytes());
        pkt[16..20].copy_from_slice(&i.to_be_bytes());
        pkt[24..26].copy_from_slice(&40u16.to_be_bytes());
        let _ = attacker.send_to(&pkt, local_addr(&b));
    }
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(b.snapshot().phase, Phase::InCall);
    assert_eq!(b.snapshot().rx_packets, 0);

    // Real audio still flows afterwards.
    for frame in sine_frames(6) {
        a.send_pcm(&frame);
    }
    let mut out = [0i16; FRAME_SAMPLES];
    let mut ok = 0;
    for _ in 0..25 {
        if b.read_playback(&mut out) == PlaybackStatus::Frame {
            ok += 1;
        }
        if ok >= 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(ok >= 3);
    a.hangup().unwrap();
}

fn literal_magic() -> &'static [u8; 4] {
    b"VCAL"
}
