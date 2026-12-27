//! Call engine: UDP transport thread, call state machine, handshake, encrypted audio.
//!
//! The engine is transport- and platform-independent: it takes 960-sample 48 kHz mono
//! PCM frames in (`send_pcm`) and hands decoded PCM frames out (`read_playback`). Audio
//! device I/O lives in the desktop shell, so the exact same core can later back the
//! Android / iOS / macOS shells described in the handbook.

use crate::codec::{AudioDecoder, AudioEncoder, FRAME_SAMPLES, FRAME_MS};
use crate::crypto::{self, confirmation_tag, sas_code, EphemeralKey, ReplayWindow};
use crate::jitter::{JitterBuffer, JitterOutput, TARGET_DELAY_PACKETS};
use crate::protocol::*;

use rand::rngs::OsRng;
use rand::RngCore;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 9000;
pub const DEFAULT_ANSWER_TIMEOUT: Duration = Duration::from_secs(35);
pub const DEFAULT_INVITE_RETRY: Duration = Duration::from_millis(400);
pub const DEFAULT_RINGING_RETRY: Duration = Duration::from_millis(500);

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub port: u16,
    pub name: String,
    /// How long an outgoing call rings / an incoming call waits before timing out.
    pub answer_timeout: Duration,
    pub invite_retry: Duration,
    pub ringing_retry: Duration,
    /// UDP port used for LAN discovery probes (usually [`DEFAULT_PORT`]).
    pub discovery_port: u16,
    /// Jitter buffer target depth in 20 ms frames.
    pub jitter_packets: usize,
}

impl EngineConfig {
    pub fn new(port: u16, name: impl Into<String>) -> Self {
        Self {
            port,
            name: name.into(),
            answer_timeout: DEFAULT_ANSWER_TIMEOUT,
            invite_retry: DEFAULT_INVITE_RETRY,
            ringing_retry: DEFAULT_RINGING_RETRY,
            discovery_port: DEFAULT_PORT,
            jitter_packets: TARGET_DELAY_PACKETS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    /// We dialed; waiting for the first RINGING.
    Outgoing,
    /// Callee is ringing.
    RemoteRinging,
    /// Somebody is calling us.
    Incoming,
    InCall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Caller,
    Callee,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    PeerHangup,
    CancelledByPeer,
    NoAnswer,
    Missed,
}

impl EndReason {
    pub fn label(&self) -> &'static str {
        match self {
            Self::PeerHangup => "对方已挂断",
            Self::CancelledByPeer => "对方已取消呼叫",
            Self::NoAnswer => "对方无人接听",
            Self::Missed => "未接来电",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackStatus {
    Frame,
    Concealed,
    Silence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEvent {
    Incoming { call_id: u64, from: SocketAddr, name: String },
    RemoteRinging { call_id: u64 },
    Connected { call_id: u64, peer: SocketAddr, name: String, sas: String },
    Rejected { call_id: u64, reason: RejectReason },
    Ended { call_id: u64, reason: EndReason },
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub addr: SocketAddr,
    pub name: String,
    pub busy: bool,
}

struct PeerRecord {
    addr: SocketAddr,
    name: String,
    busy: bool,
    last_seen: Instant,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub phase: Phase,
    pub call_id: u64,
    pub peer_addr: Option<String>,
    pub peer_name: String,
    /// 6-digit short authentication string shown on both ends; compare verbally.
    pub sas: String,
    pub muted: bool,
    pub tx_level: f32,
    pub rx_level: f32,
    pub tx_packets: u64,
    pub rx_packets: u64,
    pub rx_lost: u64,
    pub rx_bad: u64,
    pub jitter_ms: u32,
    pub call_secs: u64,
    pub local_port: u16,
    pub local_name: String,
}

struct Session {
    call_id: u64,
    role: Role,
    peer: SocketAddr,
    peer_name: String,
    local_secret: EphemeralKey,
    local_nonce: [u8; 16],
    key: Option<[u8; 32]>,
    phase: Phase,
    connected_at: Option<Instant>,
    deadline: Option<Instant>,
    last_sent: Instant,
    retries: u32,
    sas: String,
}

struct TxMedia {
    call_id: u64,
    peer: SocketAddr,
    key: [u8; 32],
    encoder: AudioEncoder,
    seq: u32,
}

struct RxMedia {
    call_id: u64,
    peer: SocketAddr,
    key: [u8; 32],
    decoder: AudioDecoder,
    jitter: JitterBuffer,
    replay: ReplayWindow,
}

struct Inner {
    socket: UdpSocket,
    port: u16,
    config: EngineConfig,
    local_name: Mutex<String>,
    session: Mutex<Option<Session>>,
    tx_media: Mutex<Option<TxMedia>>,
    rx_media: Mutex<Option<RxMedia>>,
    events: Sender<CallEvent>,
    muted: AtomicBool,
    tx_level: AtomicU32,
    rx_level: AtomicU32,
    tx_packets: AtomicU64,
    rx_packets: AtomicU64,
    rx_bad: AtomicU64,
    stop: AtomicBool,
    peers: Mutex<Vec<PeerRecord>>,
}

impl Inner {
    fn local_name(&self) -> String {
        self.local_name.lock().unwrap().clone()
    }

    fn send_raw(
        &self,
        kind: PacketKind,
        call_id: u64,
        seq: u32,
        timestamp: u32,
        payload: &[u8],
        to: SocketAddr,
    ) -> std::io::Result<usize> {
        let pkt = build_packet(kind, call_id, seq, timestamp, payload);
        self.socket.send_to(&pkt, to)
    }

    fn emit(&self, event: CallEvent) {
        let _ = self.events.send(event);
    }

    fn reset_media(&self) {
        *self.tx_media.lock().unwrap() = None;
        *self.rx_media.lock().unwrap() = None;
        self.tx_level.store(0f32.to_bits(), Ordering::Relaxed);
        self.rx_level.store(0f32.to_bits(), Ordering::Relaxed);
    }

    fn start_media(&self, call_id: u64, peer: SocketAddr, key: [u8; 32]) -> Result<(), String> {
        let encoder = AudioEncoder::new()?;
        let decoder = AudioDecoder::new()?;
        *self.tx_media.lock().unwrap() = Some(TxMedia {
            call_id,
            peer,
            key,
            encoder,
            seq: 0,
        });
        *self.rx_media.lock().unwrap() = Some(RxMedia {
            call_id,
            peer,
            key,
            decoder,
            jitter: JitterBuffer::new(self.config.jitter_packets),
            replay: ReplayWindow::new(),
        });
        self.tx_packets.store(0, Ordering::Relaxed);
        self.rx_packets.store(0, Ordering::Relaxed);
        self.rx_bad.store(0, Ordering::Relaxed);
        Ok(())
    }
}

fn random_nonce() -> [u8; 16] {
    let mut n = [0u8; 16];
    OsRng.fill_bytes(&mut n);
    n
}

fn random_call_id() -> u64 {
    loop {
        let mut b = [0u8; 8];
        OsRng.fill_bytes(&mut b);
        let v = u64::from_be_bytes(b);
        if v != 0 {
            return v;
        }
    }
}

/// RMS level of a PCM frame in 0..=1, expanded a little so normal speech moves the meter.
fn pcm_level(pcm: &[i16]) -> f32 {
    let sum: f64 = pcm.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum / pcm.len().max(1) as f64).sqrt() / 32768.0;
    ((rms as f32) * 3.5).clamp(0.0, 1.0)
}

/// Parse "ip:port", bare IP, or hostname (default port 9000).
pub fn parse_dial_addr(input: &str) -> Result<SocketAddr, String> {
    let s = input.trim();
    if s.is_empty() {
        return Err("请输入对方地址，例如 192.168.1.20:9000".into());
    }
    if let Ok(sa) = s.parse::<SocketAddr>() {
        return Ok(sa);
    }
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, DEFAULT_PORT));
    }
    if let Some((host, port_str)) = s.rsplit_once(':') {
        if let Ok(port) = port_str.parse::<u16>() {
            if let Ok(mut it) = (host.trim_matches(['[', ']']), port).to_socket_addrs() {
                if let Some(sa) = it.next() {
                    return Ok(sa);
                }
            }
        }
    }
    if let Ok(mut it) = s.to_socket_addrs() {
        if let Some(sa) = it.next() {
            return Ok(sa);
        }
    }
    Err(format!(
        "无法识别的地址「{s}」，请使用 IP:端口 格式，例如 192.168.1.20:9000"
    ))
}

/// Handle to a running call engine. Cheap to clone; all clones share the same engine.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl Engine {
    pub fn start(port: u16, name: &str) -> Result<(Self, Receiver<CallEvent>), String> {
        Self::start_with(EngineConfig::new(port, name))
    }

    pub fn start_with(config: EngineConfig) -> Result<(Self, Receiver<CallEvent>), String> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, config.port))
            .map_err(|e| format!("无法绑定 UDP 端口 {}: {e}（端口可能已被占用）", config.port))?;
        socket.set_read_timeout(Some(Duration::from_millis(50))).ok();
        let _ = socket.set_broadcast(true);
        let port = socket
            .local_addr()
            .map_err(|e| format!("获取本地端口失败: {e}"))?
            .port();
        let (tx, rx) = mpsc::channel();
        let inner = Arc::new(Inner {
            socket,
            port,
            local_name: Mutex::new(config.name.trim().to_string()),
            config,
            session: Mutex::new(None),
            tx_media: Mutex::new(None),
            rx_media: Mutex::new(None),
            events: tx,
            muted: AtomicBool::new(false),
            tx_level: AtomicU32::new(0),
            rx_level: AtomicU32::new(0),
            tx_packets: AtomicU64::new(0),
            rx_packets: AtomicU64::new(0),
            rx_bad: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            peers: Mutex::new(Vec::new()),
        });
        let net_inner = inner.clone();
        std::thread::Builder::new()
            .name("callcore-net".into())
            .spawn(move || net_loop(net_inner))
            .map_err(|e| format!("启动网络线程失败: {e}"))?;
        Ok((Self { inner }, rx))
    }

    pub fn port(&self) -> u16 {
        self.inner.port
    }

    pub fn local_name(&self) -> String {
        self.inner.local_name()
    }

    pub fn set_local_name(&self, name: &str) {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            *self.inner.local_name.lock().unwrap() = trimmed.chars().take(MAX_NAME_LEN).collect();
        }
    }

    /// Dial a peer. Non-blocking: results arrive as [`CallEvent`]s and via [`Engine::snapshot`].
    pub fn dial(&self, addr: &str) -> Result<SocketAddr, String> {
        let peer = parse_dial_addr(addr)?;
        let local_name = self.inner.local_name();
        let mut guard = self.inner.session.lock().unwrap();
        if guard.is_some() {
            return Err("当前已有通话或来电，请先结束".into());
        }
        self.inner.reset_media();
        let local_secret = EphemeralKey::generate();
        let local_nonce = random_nonce();
        let call_id = random_call_id();
        let now = Instant::now();
        let payload = InvitePayload {
            pubkey: local_secret.public_bytes(),
            nonce: local_nonce,
            name: local_name,
        }
        .encode();
        *guard = Some(Session {
            call_id,
            role: Role::Caller,
            peer,
            peer_name: String::new(),
            local_secret,
            local_nonce,
            key: None,
            phase: Phase::Outgoing,
            connected_at: None,
            deadline: Some(now + self.inner.config.answer_timeout),
            last_sent: now,
            retries: 1,
            sas: String::new(),
        });
        drop(guard);
        if let Err(e) = self
            .inner
            .send_raw(PacketKind::Invite, call_id, 0, 0, &payload, peer)
        {
            *self.inner.session.lock().unwrap() = None;
            return Err(format!("发送呼叫请求失败: {e}"));
        }
        Ok(peer)
    }

    /// Accept the current incoming call.
    pub fn accept(&self) -> Result<(), String> {
        let (call_id, peer, name, sas, key) = {
            let guard = self.inner.session.lock().unwrap();
            let s = guard.as_ref().ok_or("当前没有来电")?;
            if s.role != Role::Callee || s.phase != Phase::Incoming {
                return Err("当前没有等待接听的来电".into());
            }
            (
                s.call_id,
                s.peer,
                s.peer_name.clone(),
                s.sas.clone(),
                s.key.ok_or("密钥尚未协商完成")?,
            )
        };
        self.inner.start_media(call_id, peer, key)?;
        let payload = AcceptPayload {
            tag: confirmation_tag(&key, b"accept"),
        }
        .encode();
        if let Err(e) = self
            .inner
            .send_raw(PacketKind::Accept, call_id, 0, 0, &payload, peer)
        {
            self.inner.reset_media();
            return Err(format!("发送接听确认失败: {e}"));
        }
        {
            let mut guard = self.inner.session.lock().unwrap();
            if let Some(s) = guard.as_mut() {
                if s.call_id == call_id {
                    s.phase = Phase::InCall;
                    s.connected_at = Some(Instant::now());
                    s.deadline = None;
                }
            }
        }
        self.inner.emit(CallEvent::Connected {
            call_id,
            peer,
            name,
            sas,
        });
        Ok(())
    }

    /// End the current call: cancels an outgoing call, declines an incoming call, or hangs up.
    pub fn hangup(&self) -> Result<(), String> {
        let mut guard = self.inner.session.lock().unwrap();
        let s = guard.as_ref().ok_or("当前没有通话")?;
        let (call_id, peer, phase) = (s.call_id, s.peer, s.phase);
        let (kind, payload): (PacketKind, Vec<u8>) = match phase {
            Phase::Incoming => (PacketKind::Reject, vec![RejectReason::Declined as u8]),
            Phase::Outgoing | Phase::RemoteRinging | Phase::InCall => (PacketKind::Bye, Vec::new()),
            Phase::Idle => return Err("当前没有通话".into()),
        };
        *guard = None;
        drop(guard);
        self.inner.reset_media();
        let _ = self.inner.send_raw(kind, call_id, 0, 0, &payload, peer);
        Ok(())
    }

    /// Alias of [`Engine::hangup`] for declining an incoming call.
    pub fn reject(&self) -> Result<(), String> {
        self.hangup()
    }

    pub fn set_muted(&self, muted: bool) {
        self.inner.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.inner.muted.load(Ordering::Relaxed)
    }

    /// Encode and send one 20 ms PCM frame (960 samples @ 48 kHz mono) to the peer.
    /// Returns `false` when not in a call or when muted.
    pub fn send_pcm(&self, pcm: &[i16; FRAME_SAMPLES]) -> bool {
        if self.inner.muted.load(Ordering::Relaxed) {
            self.inner.tx_level.store(0f32.to_bits(), Ordering::Relaxed);
            return false;
        }
        let level = pcm_level(pcm);
        let mut guard = self.inner.tx_media.lock().unwrap();
        let Some(m) = guard.as_mut() else {
            self.inner.tx_level.store(0f32.to_bits(), Ordering::Relaxed);
            return false;
        };
        let encoded = match m.encoder.encode(pcm) {
            Ok(v) => v,
            Err(_) => return false,
        };
        let seq = m.seq;
        let timestamp = seq.wrapping_mul(FRAME_SAMPLES as u32);
        let header = Header {
            kind: PacketKind::Audio,
            flags: 0,
            call_id: m.call_id,
            seq,
            timestamp,
            payload_len: (encoded.len() + crypto::AEAD_TAG_LEN) as u16,
        };
        let aad = header.encode();
        let cipher = match crypto::seal(&m.key, seq, &aad, &encoded) {
            Ok(c) => c,
            Err(_) => return false,
        };
        if cipher.len() != header.payload_len as usize {
            return false;
        }
        let mut datagram = Vec::with_capacity(HEADER_LEN + cipher.len());
        datagram.extend_from_slice(&aad);
        datagram.extend_from_slice(&cipher);
        let ok = self.inner.socket.send_to(&datagram, m.peer).is_ok();
        if ok {
            m.seq = seq.wrapping_add(1);
            self.inner.tx_packets.fetch_add(1, Ordering::Relaxed);
            self.inner.tx_level.store(level.to_bits(), Ordering::Relaxed);
        }
        ok
    }

    /// Fill `out` with the next 20 ms of decoded playback audio.
    /// Called from the audio output clock; never blocks on the network.
    pub fn read_playback(&self, out: &mut [i16; FRAME_SAMPLES]) -> PlaybackStatus {
        let mut guard = self.inner.rx_media.lock().unwrap();
        let Some(rx) = guard.as_mut() else {
            out.fill(0);
            self.inner.rx_level.store(0f32.to_bits(), Ordering::Relaxed);
            return PlaybackStatus::Silence;
        };
        match rx.jitter.poll(Instant::now()) {
            JitterOutput::Frame(payload) => match rx.decoder.decode(&payload, out) {
                Ok(n) => {
                    if n < FRAME_SAMPLES {
                        out[n..].fill(0);
                    }
                    self.store_rx_level(pcm_level(out));
                    PlaybackStatus::Frame
                }
                Err(_) => self.conceal(rx, out),
            },
            JitterOutput::Conceal => self.conceal(rx, out),
            JitterOutput::Silence => {
                out.fill(0);
                self.inner.rx_level.store(0f32.to_bits(), Ordering::Relaxed);
                PlaybackStatus::Silence
            }
        }
    }

    fn conceal(&self, rx: &mut RxMedia, out: &mut [i16; FRAME_SAMPLES]) -> PlaybackStatus {
        match rx.decoder.conceal(out) {
            Ok(n) => {
                if n < FRAME_SAMPLES {
                    out[n..].fill(0);
                }
                self.store_rx_level(pcm_level(out));
                PlaybackStatus::Concealed
            }
            Err(_) => {
                out.fill(0);
                self.inner.rx_level.store(0f32.to_bits(), Ordering::Relaxed);
                PlaybackStatus::Silence
            }
        }
    }

    fn store_rx_level(&self, level: f32) {
        self.inner.rx_level.store(level.to_bits(), Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> Snapshot {
        let local_name = self.inner.local_name();
        let (phase, call_id, peer, peer_name, sas, call_secs) = {
            let guard = self.inner.session.lock().unwrap();
            match guard.as_ref() {
                Some(s) => (
                    s.phase,
                    s.call_id,
                    Some(s.peer),
                    s.peer_name.clone(),
                    s.sas.clone(),
                    s.connected_at.map(|t| t.elapsed().as_secs()).unwrap_or(0),
                ),
                None => (Phase::Idle, 0, None, String::new(), String::new(), 0),
            }
        };
        let (jitter_ms, rx_lost) = {
            let guard = self.inner.rx_media.lock().unwrap();
            match guard.as_ref() {
                Some(rx) => {
                    let st = rx.jitter.stats();
                    (st.buffered as u32 * FRAME_MS, st.lost)
                }
                None => (0, 0),
            }
        };
        Snapshot {
            phase,
            call_id,
            peer_addr: peer.map(|p| p.to_string()),
            peer_name,
            sas,
            muted: self.inner.muted.load(Ordering::Relaxed),
            tx_level: f32::from_bits(self.inner.tx_level.load(Ordering::Relaxed)),
            rx_level: f32::from_bits(self.inner.rx_level.load(Ordering::Relaxed)),
            tx_packets: self.inner.tx_packets.load(Ordering::Relaxed),
            rx_packets: self.inner.rx_packets.load(Ordering::Relaxed),
            rx_lost,
            rx_bad: self.inner.rx_bad.load(Ordering::Relaxed),
            jitter_ms,
            call_secs,
            local_port: self.inner.port,
            local_name,
        }
    }

    /// Send a LAN discovery probe (broadcast + loopback) to `discovery_port`.
    pub fn discover(&self) {
        let port = self.inner.config.discovery_port;
        let targets = [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), port),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
        ];
        for to in targets {
            let _ = self
                .inner
                .send_raw(PacketKind::Discover, 0, 0, 0, &[], to);
        }
    }

    /// Peers that answered a discovery probe within the last few seconds.
    pub fn peers(&self) -> Vec<PeerInfo> {
        let now = Instant::now();
        let mut guard = self.inner.peers.lock().unwrap();
        guard.retain(|p| now.saturating_duration_since(p.last_seen) < Duration::from_secs(6));
        guard
            .iter()
            .map(|p| PeerInfo {
                addr: p.addr,
                name: p.name.clone(),
                busy: p.busy,
            })
            .collect()
    }

    /// Stop the network thread. Called automatically when the last clone is dropped.
    pub fn shutdown(&self) {
        self.inner.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if Arc::strong_count(&self.inner) == 1 {
            self.inner.stop.store(true, Ordering::Relaxed);
        }
    }
}

fn net_loop(inner: Arc<Inner>) {
    let mut buf = [0u8; 2048];
    while !inner.stop.load(Ordering::Relaxed) {
        match inner.socket.recv_from(&mut buf) {
            Ok((n, src)) => {
                let data = buf[..n].to_vec();
                handle_datagram(&inner, &data, src);
            }
            Err(e) => match e.kind() {
                std::io::ErrorKind::WouldBlock
                | std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::Interrupted
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionRefused => {}
                _ => std::thread::sleep(Duration::from_millis(10)),
            },
        }
        tick(&inner);
    }
}

fn handle_datagram(inner: &Arc<Inner>, data: &[u8], src: SocketAddr) {
    let (hdr, payload) = match Header::decode(data) {
        Ok(v) => v,
        Err(_) => return,
    };
    match hdr.kind {
        PacketKind::Invite => {
            if let Ok(p) = InvitePayload::decode(payload) {
                handle_invite(inner, &hdr, p, src);
            }
        }
        PacketKind::Ringing => {
            if let Ok(p) = RingingPayload::decode(payload) {
                handle_ringing(inner, &hdr, p, src);
            }
        }
        PacketKind::Accept => {
            if let Ok(p) = AcceptPayload::decode(payload) {
                handle_accept(inner, &hdr, p, src);
            }
        }
        PacketKind::Reject => {
            handle_reject(inner, &hdr, payload, src);
        }
        PacketKind::Bye => {
            handle_bye(inner, &hdr, src);
        }
        PacketKind::Audio => {
            handle_audio(inner, &hdr, data, payload, src);
        }
        PacketKind::Discover => {
            let busy = inner.session.lock().unwrap().is_some();
            let payload = AnnouncePayload {
                name: inner.local_name(),
                port: inner.port,
                busy,
            }
            .encode();
            let _ = inner.send_raw(PacketKind::Announce, 0, 0, 0, &payload, src);
        }
        PacketKind::Announce => {
            if let Ok(p) = AnnouncePayload::decode(payload) {
                let addr = SocketAddr::new(src.ip(), p.port);
                let now = Instant::now();
                let mut guard = inner.peers.lock().unwrap();
                guard.retain(|x| now.saturating_duration_since(x.last_seen) < Duration::from_secs(10));
                if let Some(existing) = guard.iter_mut().find(|x| x.addr == addr) {
                    existing.name = p.name;
                    existing.busy = p.busy;
                    existing.last_seen = now;
                } else if guard.len() < 64 {
                    guard.push(PeerRecord {
                        addr,
                        name: p.name,
                        busy: p.busy,
                        last_seen: now,
                    });
                }
            }
        }
        PacketKind::Ping => {
            let _ = inner.send_raw(PacketKind::Pong, hdr.call_id, 0, 0, &[], src);
        }
        PacketKind::Pong => {}
    }
}

fn handle_invite(inner: &Arc<Inner>, hdr: &Header, p: InvitePayload, src: SocketAddr) {
    let name = inner.local_name();
    let mut ringing: Option<Vec<u8>> = None;
    let mut reject_reason: Option<RejectReason> = None;
    let mut event: Option<CallEvent> = None;

    {
        let mut guard = inner.session.lock().unwrap();
        match guard.as_mut() {
            Some(s) if s.role == Role::Callee && s.call_id == hdr.call_id && s.peer == src => {
                // Duplicate INVITE (retry): re-send RINGING while still ringing.
                if s.phase == Phase::Incoming {
                    if let Some(key) = s.key {
                        ringing = Some(
                            RingingPayload {
                                pubkey: s.local_secret.public_bytes(),
                                nonce: s.local_nonce,
                                tag: confirmation_tag(&key, b"ringing"),
                                name: name.clone(),
                            }
                            .encode(),
                        );
                        s.last_sent = Instant::now();
                    }
                }
            }
            Some(_) => reject_reason = Some(RejectReason::Busy),
            None => {
                let local_secret = EphemeralKey::generate();
                let local_nonce = random_nonce();
                match local_secret.derive_session_key(&p.pubkey, hdr.call_id, &p.nonce, &local_nonce) {
                    Ok(key) => {
                        ringing = Some(
                            RingingPayload {
                                pubkey: local_secret.public_bytes(),
                                nonce: local_nonce,
                                tag: confirmation_tag(&key, b"ringing"),
                                name: name.clone(),
                            }
                            .encode(),
                        );
                        let now = Instant::now();
                        let display_name = if p.name.trim().is_empty() {
                            src.ip().to_string()
                        } else {
                            p.name.clone()
                        };
                        *guard = Some(Session {
                            call_id: hdr.call_id,
                            role: Role::Callee,
                            peer: src,
                            peer_name: display_name.clone(),
                            local_secret,
                            local_nonce,
                            key: Some(key),
                            phase: Phase::Incoming,
                            connected_at: None,
                            deadline: Some(now + inner.config.answer_timeout),
                            last_sent: now,
                            retries: 0,
                            sas: sas_code(&key),
                        });
                        event = Some(CallEvent::Incoming {
                            call_id: hdr.call_id,
                            from: src,
                            name: display_name,
                        });
                    }
                    Err(_) => reject_reason = Some(RejectReason::Unsupported),
                }
            }
        }
    }

    if let Some(payload) = ringing {
        let _ = inner.send_raw(PacketKind::Ringing, hdr.call_id, 0, 0, &payload, src);
    } else if let Some(reason) = reject_reason {
        let _ = inner.send_raw(PacketKind::Reject, hdr.call_id, 0, 0, &[reason as u8], src);
    }
    if let Some(ev) = event {
        inner.emit(ev);
    }
}

fn handle_ringing(inner: &Arc<Inner>, hdr: &Header, p: RingingPayload, src: SocketAddr) {
    let mut event: Option<CallEvent> = None;
    {
        let mut guard = inner.session.lock().unwrap();
        if let Some(s) = guard.as_mut() {
            if s.role == Role::Caller
                && s.call_id == hdr.call_id
                && s.peer == src
                && s.phase == Phase::Outgoing
            {
                match s.local_secret.derive_session_key(
                    &p.pubkey,
                    s.call_id,
                    &s.local_nonce,
                    &p.nonce,
                ) {
                    Ok(key) => {
                        if confirmation_tag(&key, b"ringing") == p.tag {
                            s.key = Some(key);
                            s.phase = Phase::RemoteRinging;
                            s.sas = sas_code(&key);
                            s.deadline = Some(Instant::now() + inner.config.answer_timeout);
                            s.peer_name = if p.name.trim().is_empty() {
                                src.ip().to_string()
                            } else {
                                p.name
                            };
                            event = Some(CallEvent::RemoteRinging { call_id: s.call_id });
                        } else {
                            event = Some(CallEvent::Error("握手校验失败：无法确认对方身份".into()));
                        }
                    }
                    Err(_) => event = Some(CallEvent::Error("握手密钥协商失败".into())),
                }
            }
        }
    }
    if let Some(ev) = event {
        inner.emit(ev);
    }
}

fn handle_accept(inner: &Arc<Inner>, hdr: &Header, p: AcceptPayload, src: SocketAddr) {
    let mut start: Option<(u64, SocketAddr, [u8; 32], String, String)> = None;
    let mut error: Option<String> = None;
    {
        let mut guard = inner.session.lock().unwrap();
        if let Some(s) = guard.as_mut() {
            if s.role == Role::Caller
                && s.call_id == hdr.call_id
                && s.peer == src
                && matches!(s.phase, Phase::Outgoing | Phase::RemoteRinging)
            {
                if let Some(key) = s.key {
                    if confirmation_tag(&key, b"accept") == p.tag {
                        s.phase = Phase::InCall;
                        s.connected_at = Some(Instant::now());
                        s.deadline = None;
                        start = Some((s.call_id, s.peer, key, s.peer_name.clone(), s.sas.clone()));
                    } else {
                        error = Some("接听确认校验失败，已忽略".into());
                    }
                }
            }
        }
    }
    if let Some(msg) = error {
        inner.emit(CallEvent::Error(msg));
    }
    if let Some((call_id, peer, key, name, sas)) = start {
        match inner.start_media(call_id, peer, key) {
            Ok(()) => inner.emit(CallEvent::Connected {
                call_id,
                peer,
                name,
                sas,
            }),
            Err(e) => inner.emit(CallEvent::Error(e)),
        }
    }
}

fn handle_reject(inner: &Arc<Inner>, hdr: &Header, payload: &[u8], src: SocketAddr) {
    let reason = RejectReason::from_u8(payload.first().copied().unwrap_or(0));
    let mut rejected = None;
    {
        let mut guard = inner.session.lock().unwrap();
        let matches = guard
            .as_ref()
            .map(|s| {
                s.role == Role::Caller
                    && s.call_id == hdr.call_id
                    && s.peer == src
                    && matches!(s.phase, Phase::Outgoing | Phase::RemoteRinging)
            })
            .unwrap_or(false);
        if matches {
            guard.take();
            rejected = Some(hdr.call_id);
        }
    }
    if let Some(call_id) = rejected {
        inner.reset_media();
        inner.emit(CallEvent::Rejected { call_id, reason });
    }
}

fn handle_bye(inner: &Arc<Inner>, hdr: &Header, src: SocketAddr) {
    let mut ended: Option<(u64, EndReason)> = None;
    {
        let mut guard = inner.session.lock().unwrap();
        let matches = guard
            .as_ref()
            .map(|s| s.call_id == hdr.call_id && s.peer == src)
            .unwrap_or(false);
        if matches {
            if let Some(s) = guard.take() {
                let reason = match s.phase {
                    Phase::Incoming => EndReason::CancelledByPeer,
                    _ => EndReason::PeerHangup,
                };
                ended = Some((s.call_id, reason));
            }
        }
    }
    if let Some((call_id, reason)) = ended {
        inner.reset_media();
        inner.emit(CallEvent::Ended { call_id, reason });
    }
}

fn handle_audio(inner: &Arc<Inner>, hdr: &Header, raw: &[u8], payload: &[u8], src: SocketAddr) {
    let now = Instant::now();
    let aad = &raw[..HEADER_LEN];

    // Normal path: media is established.
    {
        let mut guard = inner.rx_media.lock().unwrap();
        if let Some(rx) = guard.as_mut() {
            if rx.call_id == hdr.call_id && rx.peer == src {
                if payload.is_empty() || !rx.replay.accept(hdr.seq) {
                    return;
                }
                match crypto::open(&rx.key, hdr.seq, aad, payload) {
                    Ok(plain) => {
                        rx.jitter.push(hdr.seq, plain, now);
                        inner.rx_packets.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(_) => {
                        inner.rx_bad.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            return;
        }
    }

    // Early media: caller started sending audio before callee processed ACCEPT
    // (for example ACCEPT was lost). Valid AEAD data proves key agreement.
    let promote: Option<(u64, SocketAddr, [u8; 32], String, String)> = {
        let mut guard = inner.session.lock().unwrap();
        match guard.as_mut() {
            Some(s)
                if s.role == Role::Callee
                    && s.phase == Phase::Incoming
                    && s.call_id == hdr.call_id
                    && s.peer == src =>
            {
                match s.key {
                    Some(key) if !payload.is_empty() && crypto::open(&key, hdr.seq, aad, payload).is_ok() => {
                        s.phase = Phase::InCall;
                        s.connected_at = Some(now);
                        s.deadline = None;
                        Some((s.call_id, s.peer, key, s.peer_name.clone(), s.sas.clone()))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    };

    if let Some((call_id, peer, key, name, sas)) = promote {
        if inner.start_media(call_id, peer, key).is_ok() {
            inner.emit(CallEvent::Connected {
                call_id,
                peer,
                name,
                sas,
            });
            let mut guard = inner.rx_media.lock().unwrap();
            if let Some(rx) = guard.as_mut() {
                if rx.call_id == call_id && rx.peer == peer && rx.replay.accept(hdr.seq) {
                    if let Ok(plain) = crypto::open(&rx.key, hdr.seq, aad, payload) {
                        rx.jitter.push(hdr.seq, plain, now);
                        inner.rx_packets.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
    }
}

fn tick(inner: &Arc<Inner>) {
    let now = Instant::now();
    let mut outbound: Option<(PacketKind, u64, Vec<u8>, SocketAddr)> = None;
    let mut ended: Option<(u64, EndReason)> = None;

    {
        let mut guard = inner.session.lock().unwrap();
        let mut clear = false;
        if let Some(s) = guard.as_mut() {
            match s.phase {
                Phase::Outgoing => {
                    if s.deadline.map(|d| now >= d).unwrap_or(false) {
                        outbound = Some((PacketKind::Bye, s.call_id, Vec::new(), s.peer));
                        ended = Some((s.call_id, EndReason::NoAnswer));
                        clear = true;
                    } else if s.retries < 5 && now.saturating_duration_since(s.last_sent) >= inner.config.invite_retry {
                        let payload = InvitePayload {
                            pubkey: s.local_secret.public_bytes(),
                            nonce: s.local_nonce,
                            name: inner.local_name(),
                        }
                        .encode();
                        outbound = Some((PacketKind::Invite, s.call_id, payload, s.peer));
                        s.last_sent = now;
                        s.retries += 1;
                    }
                }
                Phase::RemoteRinging => {
                    if s.deadline.map(|d| now >= d).unwrap_or(false) {
                        outbound = Some((PacketKind::Bye, s.call_id, Vec::new(), s.peer));
                        ended = Some((s.call_id, EndReason::NoAnswer));
                        clear = true;
                    }
                }
                Phase::Incoming => {
                    if s.deadline.map(|d| now >= d).unwrap_or(false) {
                        outbound = Some((
                            PacketKind::Reject,
                            s.call_id,
                            vec![RejectReason::Timeout as u8],
                            s.peer,
                        ));
                        ended = Some((s.call_id, EndReason::Missed));
                        clear = true;
                    } else if s.retries < 80
                        && now.saturating_duration_since(s.last_sent) >= inner.config.ringing_retry
                    {
                        if let Some(key) = s.key {
                            let payload = RingingPayload {
                                pubkey: s.local_secret.public_bytes(),
                                nonce: s.local_nonce,
                                tag: confirmation_tag(&key, b"ringing"),
                                name: inner.local_name(),
                            }
                            .encode();
                            outbound = Some((PacketKind::Ringing, s.call_id, payload, s.peer));
                            s.last_sent = now;
                            s.retries += 1;
                        }
                    }
                }
                Phase::InCall | Phase::Idle => {}
            }
        }
        if clear {
            *guard = None;
        }
    }

    if let Some((kind, call_id, payload, to)) = outbound {
        let _ = inner.send_raw(kind, call_id, 0, 0, &payload, to);
    }
    if let Some((call_id, reason)) = ended {
        inner.reset_media();
        inner.emit(CallEvent::Ended { call_id, reason });
    }
}
