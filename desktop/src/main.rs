#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod audio;

use callcore::{CallEvent, Engine, EngineConfig, Phase};
use slint::{ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::net::{IpAddr, Ipv4Addr};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

slint::include_modules!();

struct Args {
    port: u16,
    name: String,
    input: Option<String>,
    output: Option<String>,
    dial: Option<String>,
}

fn parse_args() -> Args {
    let mut args = Args {
        port: callcore::DEFAULT_PORT,
        name: default_device_name(),
        input: None,
        output: None,
        dial: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--port" | "-p" => {
                if let Some(v) = it.next() {
                    if let Ok(p) = v.parse::<u16>() {
                        if p > 0 {
                            args.port = p;
                        }
                    }
                }
            }
            "--name" | "-n" => {
                if let Some(v) = it.next() {
                    let trimmed: String = v.trim().chars().take(24).collect();
                    if !trimmed.is_empty() {
                        args.name = trimmed;
                    }
                }
            }
            "--input" => args.input = it.next(),
            "--output" => args.output = it.next(),
            "--dial" => args.dial = it.next(),
            _ => {}
        }
    }
    args
}

fn default_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "我的电脑".to_string())
}

struct AppState {
    engine: Option<Engine>,
    events: Option<Receiver<CallEvent>>,
    logs: Vec<String>,
    discovering_until: Option<Instant>,
    local_ips: Vec<IpAddr>,
    own_port: u16,
    dialed_addr: String,
    last_peers_sig: String,
    last_phase: Phase,
    phase_started: Instant,
    auto_dial: Option<(Instant, String)>,
    audio: Option<audio::AudioHandles>,
    audio_in: String,
    audio_out: String,
    audio_in_cls: u8,
    audio_out_cls: u8,
    audio_settled: bool,
}

/// 0 = 检测中, 1 = 可用, 2 = 不可用 / 已断开
fn classify_audio(line: &str) -> u8 {
    if line.contains("检测中") {
        0
    } else if line.contains("不可用") || line.contains("断开") || line.contains("失败") {
        2
    } else {
        1
    }
}

fn audio_transition_log(label: &str, msg: &str, old_cls: u8, new_cls: u8) -> Option<String> {
    if new_cls == 1 && old_cls == 2 {
        let rest = msg.split_once('：').map(|(_, r)| r).unwrap_or(msg);
        Some(format!("{label}已接入并启用：{rest}"))
    } else if new_cls == 2 && old_cls == 1 {
        Some(format!("{label}已断开，接入后将自动恢复"))
    } else {
        None
    }
}

fn push_log(state: &mut AppState, ui: &AppWindow, msg: impl Into<String>) {
    state.logs.push(msg.into());
    let max_lines = 3;
    if state.logs.len() > max_lines {
        let drop_n = state.logs.len() - max_lines;
        state.logs.drain(0..drop_n);
    }
    ui.set_log_text(state.logs.join("\n").into());
}

fn local_ipv4s() -> Vec<IpAddr> {
    let mut ips: Vec<IpAddr> = Vec::new();
    if let Ok(list) = local_ip_address::list_afinet_netifas() {
        for (_name, ip) in list {
            if let IpAddr::V4(v4) = ip {
                if v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || v4.is_broadcast() {
                    continue;
                }
                if !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
        }
    }
    ips.sort_by_key(|ip| match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if o[0] == 192 && o[1] == 168 {
                0
            } else if o[0] == 10 {
                1
            } else if o[0] == 172 && (16..=31).contains(&o[1]) {
                2
            } else {
                3
            }
        }
        IpAddr::V6(_) => 4,
    });
    ips
}

fn phase_to_int(p: Phase) -> i32 {
    match p {
        Phase::Idle => 0,
        Phase::Outgoing => 1,
        Phase::RemoteRinging => 2,
        Phase::Incoming => 3,
        Phase::InCall => 4,
    }
}

fn format_sas(sas: &str) -> String {
    if sas.len() == 6 && sas.bytes().all(|b| b.is_ascii_digit()) {
        format!("{} {}", &sas[..3], &sas[3..])
    } else {
        "—".to_string()
    }
}

fn format_call_time(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

fn initial_of(name: &str) -> String {
    name.chars()
        .find(|c| !c.is_whitespace())
        .map(|c| c.to_uppercase().collect::<String>())
        .unwrap_or_else(|| "?".to_string())
}

fn is_self_addr(addr: &std::net::SocketAddr, own_port: u16, local_ips: &[IpAddr]) -> bool {
    addr.port() == own_port && (addr.ip().is_loopback() || local_ips.contains(&addr.ip()))
}

fn do_dial(ui_weak: &slint::Weak<AppWindow>, state: &Rc<RefCell<AppState>>, addr: String) {
    let Some(ui) = ui_weak.upgrade() else { return };
    let mut st = state.borrow_mut();
    let Some(engine) = st.engine.clone() else { return };
    let addr = addr.trim().to_string();
    if addr.is_empty() {
        push_log(&mut st, &ui, "请输入对方地址，例如 192.168.1.23:9000");
        return;
    }
    match engine.dial(&addr) {
        Ok(peer) => {
            st.dialed_addr = peer.to_string();
            push_log(&mut st, &ui, format!("正在呼叫 {peer} …"));
        }
        Err(e) => {
            push_log(&mut st, &ui, format!("无法呼叫：{e}"));
        }
    }
}

fn handle_event(st: &mut AppState, ui: &AppWindow, ev: CallEvent) {
    match ev {
        CallEvent::Incoming { name, from, .. } => {
            push_log(st, ui, format!("{name} 来电（{from}）"));
        }
        CallEvent::RemoteRinging { .. } => {
            push_log(st, ui, "对方已振铃，等待接听…");
        }
        CallEvent::Connected { name, sas, .. } => {
            push_log(st, ui, format!("已与 {name} 建立通话 · 安全码 {}", format_sas(&sas)));
        }
        CallEvent::Rejected { reason, .. } => {
            push_log(st, ui, format!("呼叫未接通：{reason}"));
        }
        CallEvent::Ended { reason, .. } => {
            push_log(st, ui, format!("通话结束：{}", reason.label()));
        }
        CallEvent::Error(msg) => {
            push_log(st, ui, format!("错误：{msg}"));
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let args = parse_args();
    let local_ips = local_ipv4s();

    let ui = AppWindow::new()?;

    let (engine_opt, events_opt, start_error) =
        match Engine::start_with(EngineConfig::new(args.port, args.name.clone())) {
            Ok((engine, rx)) => (Some(engine), Some(rx), None),
            Err(e) => (None, None, Some(e)),
        };

    let own_port = engine_opt.as_ref().map(|e| e.port()).unwrap_or(args.port);
    let local_ip = local_ips
        .first()
        .copied()
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let local_addr = format!("{local_ip}:{own_port}");

    // Audio starts unconditionally when the engine is running. The supervisor threads
    // keep probing for devices, so a microphone plugged in after launch (even in the
    // middle of a call) is picked up automatically and reported through `poll_status`.
    let audio_handles = engine_opt
        .as_ref()
        .map(|engine| audio::AudioHandles::start(engine.clone(), args.input.clone(), args.output.clone()));

    ui.set_local_name(args.name.clone().into());
    ui.set_local_addr(local_addr.clone().into());
    ui.set_audio_in_info(audio::INPUT_DETECTING.into());
    ui.set_audio_out_info(audio::OUTPUT_DETECTING.into());

    let state = Rc::new(RefCell::new(AppState {
        engine: engine_opt.clone(),
        events: events_opt,
        logs: Vec::new(),
        discovering_until: None,
        local_ips: local_ips.clone(),
        own_port,
        dialed_addr: String::new(),
        last_peers_sig: String::new(),
        last_phase: Phase::Idle,
        phase_started: Instant::now(),
        auto_dial: args
            .dial
            .clone()
            .map(|a| (Instant::now() + Duration::from_millis(900), a)),
        audio: audio_handles,
        audio_in: audio::INPUT_DETECTING.to_string(),
        audio_out: audio::OUTPUT_DETECTING.to_string(),
        audio_in_cls: 0,
        audio_out_cls: 0,
        audio_settled: false,
    }));

    if let Some(err) = start_error {
        ui.set_fatal(err.into());
    } else {
        let mut st = state.borrow_mut();
        push_log(
            &mut st,
            &ui,
            format!("LAN Voice 已启动 · {} · UDP 端口 {own_port}", args.name),
        );
        if st.audio.is_some() {
            push_log(&mut st, &ui, "正在检测音频设备，插入麦克风或耳机后会自动启用");
        }
    }

    // ---- callbacks ----
    ui.on_dial({
        let ui_weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let addr = ui.get_dial_addr().to_string();
            do_dial(&ui_weak, &state, addr);
        }
    });
    ui.on_dial_peer({
        let ui_weak = ui.as_weak();
        let state = state.clone();
        move |addr: SharedString| {
            let addr = addr.to_string();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_dial_addr(addr.clone().into());
            }
            do_dial(&ui_weak, &state, addr);
        }
    });
    ui.on_accept({
        let ui_weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(engine) = st.engine.clone() else { return };
            if let Err(e) = engine.accept() {
                push_log(&mut st, &ui, format!("无法接听：{e}"));
            }
        }
    });
    ui.on_hangup({
        let ui_weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(engine) = st.engine.clone() else { return };
            let phase = engine.snapshot().phase;
            match engine.hangup() {
                Ok(()) => {
                    let msg = match phase {
                        Phase::InCall => "已挂断，通话结束",
                        Phase::Incoming => "已拒绝来电",
                        _ => "已取消呼叫",
                    };
                    push_log(&mut st, &ui, msg);
                }
                Err(e) => push_log(&mut st, &ui, format!("无法挂断：{e}")),
            }
        }
    });
    ui.on_toggle_mute({
        let ui_weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(engine) = st.engine.clone() else { return };
            let muted = !engine.is_muted();
            engine.set_muted(muted);
            push_log(&mut st, &ui, if muted { "已静音麦克风" } else { "已恢复麦克风" });
        }
    });
    ui.on_discover({
        let ui_weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(engine) = st.engine.clone() else { return };
            engine.discover();
            st.discovering_until = Some(Instant::now() + Duration::from_millis(1800));
            push_log(&mut st, &ui, "正在查找局域网内的好友…");
        }
    });
    ui.on_quit(|| {
        let _ = slint::quit_event_loop();
    });

    // ---- UI refresh loop ----
    let timer = Timer::default();
    let ui_weak = ui.as_weak();
    let state_tick = state.clone();
    let local_addr_for_ui = local_addr.clone();
    timer.start(TimerMode::Repeated, Duration::from_millis(50), move || {
        let Some(ui) = ui_weak.upgrade() else { return };
        let mut st = state_tick.borrow_mut();
        let Some(engine) = st.engine.clone() else { return };
        let now = Instant::now();

        // Audio hot-plug: supervisors report whenever a device appears, disappears or recovers.
        if let Some(audio) = &st.audio {
            let updates = audio.poll_status();
            let mut changed = false;
            for (kind, msg) in updates {
                let is_input = kind == "input";
                let label = if is_input { "麦克风" } else { "扬声器" };
                let new_cls = classify_audio(&msg);
                let old_cls = if is_input { st.audio_in_cls } else { st.audio_out_cls };
                let log_line = audio_transition_log(label, &msg, old_cls, new_cls);
                if is_input {
                    st.audio_in = msg;
                    st.audio_in_cls = new_cls;
                } else {
                    st.audio_out = msg;
                    st.audio_out_cls = new_cls;
                }
                changed = true;
                if let Some(line) = log_line {
                    push_log(&mut st, &ui, line);
                }
            }
            if changed {
                ui.set_audio_in_info(st.audio_in.clone().into());
                ui.set_audio_out_info(st.audio_out.clone().into());
            }
            if !st.audio_settled && st.audio_in_cls != 0 && st.audio_out_cls != 0 {
                st.audio_settled = true;
                if st.audio_in_cls == 1 && st.audio_out_cls == 1 {
                    push_log(&mut st, &ui, "音频设备已就绪，等待呼叫或来电");
                } else {
                    push_log(&mut st, &ui, "音频设备未完全就绪，可先接听，接入后会自动恢复");
                }
            }
        }

        // Optional auto-dial (`--dial <addr>`), fired shortly after startup.
        if st.auto_dial.as_ref().map(|(t, _)| now >= *t).unwrap_or(false) {
            if let Some((_, addr)) = st.auto_dial.take() {
                let addr = addr.trim().to_string();
                match engine.dial(&addr) {
                    Ok(peer) => {
                        st.dialed_addr = peer.to_string();
                        push_log(&mut st, &ui, format!("正在呼叫 {peer} …"));
                    }
                    Err(e) => push_log(&mut st, &ui, format!("无法呼叫：{e}")),
                }
            }
        }

        // Drain engine events.
        let events: Vec<CallEvent> = match &st.events {
            Some(rx) => {
                let mut v = Vec::new();
                loop {
                    match rx.try_recv() {
                        Ok(ev) => v.push(ev),
                        Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
                    }
                }
                v
            }
            None => Vec::new(),
        };
        for ev in events {
            handle_event(&mut st, &ui, ev);
        }

        let snap = engine.snapshot();
        let phase = snap.phase;
        if phase != st.last_phase {
            st.last_phase = phase;
            st.phase_started = now;
        }

        ui.set_phase(phase_to_int(phase));
        ui.set_local_addr(local_addr_for_ui.clone().into());
        ui.set_muted(snap.muted);

        let dots = match phase {
            Phase::Outgoing | Phase::RemoteRinging | Phase::Incoming => {
                let n = ((now.saturating_duration_since(st.phase_started).as_millis() / 380) % 3) as usize + 1;
                "·".repeat(n)
            }
            _ => String::new(),
        };

        let hint = match phase {
            Phase::Idle => "输入对方地址，或扫描局域网内的好友".to_string(),
            Phase::Outgoing => format!("正在呼叫对方 {dots}"),
            Phase::RemoteRinging => format!("对方已振铃，等待接听 {dots}"),
            Phase::Incoming => format!("有人在呼叫你 {dots}"),
            Phase::InCall => "端到端加密通话进行中".to_string(),
        };
        ui.set_status_hint(hint.into());

        let (pname, paddr) = match phase {
            Phase::Idle => (String::new(), String::new()),
            Phase::Outgoing => (st.dialed_addr.clone(), "局域网直连 · 等待响应".to_string()),
            Phase::RemoteRinging => {
                let name = if snap.peer_name.is_empty() { st.dialed_addr.clone() } else { snap.peer_name.clone() };
                (name, snap.peer_addr.clone().unwrap_or_default())
            }
            Phase::Incoming | Phase::InCall => {
                let name = if snap.peer_name.is_empty() { "未知设备".to_string() } else { snap.peer_name.clone() };
                (name, snap.peer_addr.clone().unwrap_or_default())
            }
        };
        ui.set_peer_name(pname.clone().into());
        ui.set_peer_addr(paddr.into());
        ui.set_peer_initial(initial_of(&pname).into());
        ui.set_sas_digits(format_sas(&snap.sas).into());
        ui.set_call_time(format_call_time(snap.call_secs).into());

        if phase == Phase::InCall {
            ui.set_tx_level(snap.tx_level.clamp(0.0, 1.0));
            ui.set_rx_level(snap.rx_level.clamp(0.0, 1.0));
            let mut stats = format!(
                "已发送 {} 帧 · 已接收 {} 帧 · 抖动缓冲 {} ms · 丢包 {}",
                snap.tx_packets, snap.rx_packets, snap.jitter_ms, snap.rx_lost
            );
            if snap.rx_bad > 0 {
                stats.push_str(&format!(" · 异常包 {}", snap.rx_bad));
            }
            ui.set_stats_text(stats.into());
        } else {
            ui.set_tx_level(0.0);
            ui.set_rx_level(0.0);
            ui.set_stats_text("".into());
        }

        // LAN discovery state + peer list.
        let discovering = st
            .discovering_until
            .map(|until| now < until)
            .unwrap_or(false);
        if !discovering {
            st.discovering_until = None;
        }
        ui.set_discovering(discovering);
        ui.set_scan_label(if discovering { "正在扫描…".into() } else { "查找局域网好友".into() });

        let mut labels: Vec<SharedString> = Vec::new();
        let mut addrs: Vec<SharedString> = Vec::new();
        for peer in engine.peers() {
            if is_self_addr(&peer.addr, st.own_port, &st.local_ips) {
                continue;
            }
            if labels.len() >= 4 {
                break;
            }
            let label = if peer.busy {
                format!("{}  ·  通话中", peer.name)
            } else {
                format!("{}  ·  {}", peer.name, peer.addr)
            };
            labels.push(label.into());
            addrs.push(peer.addr.to_string().into());
        }
        let sig = labels.iter().map(|s| s.to_string()).collect::<Vec<_>>().join("|");
        if sig != st.last_peers_sig {
            st.last_peers_sig = sig;
            ui.set_peer_labels(ModelRc::from(Rc::new(VecModel::from(labels))));
            ui.set_peer_addrs(ModelRc::from(Rc::new(VecModel::from(addrs))));
        }
    });

    let result = ui.run();
    timer.stop();
    if let Some(audio) = &state.borrow().audio {
        audio.stop();
    }
    if let Some(engine) = &engine_opt {
        let _ = engine.hangup();
        engine.shutdown();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_status_classification() {
        assert_eq!(classify_audio("麦克风：检测中…"), 0);
        assert_eq!(classify_audio("麦克风：耳机 (REDMI 头戴降噪耳机)"), 1);
        assert_eq!(classify_audio("扬声器：MAG274Q QD E2 (NVIDIA High Definition Audio)…"), 1);
        assert_eq!(classify_audio("麦克风不可用：未检测到输入设备 · 重试中"), 2);
        assert_eq!(classify_audio("麦克风已断开 · 正在重连…"), 2);
    }

    #[test]
    fn audio_transition_messages() {
        // 首次检测到不算“接入”
        assert_eq!(audio_transition_log("麦克风", "麦克风：USB Mic", 0, 1), None);
        // 不可用 -> 可用：提示接入并带出设备名
        assert_eq!(
            audio_transition_log("麦克风", "麦克风：耳机 (REDMI)", 2, 1).as_deref(),
            Some("麦克风已接入并启用：耳机 (REDMI)")
        );
        // 可用 -> 断开：提示会自动恢复
        assert_eq!(
            audio_transition_log("扬声器", "扬声器已断开 · 正在重连…", 1, 2).as_deref(),
            Some("扬声器已断开，接入后将自动恢复")
        );
        // 不可用 -> 仍不可用：不重复刷日志
        assert_eq!(
            audio_transition_log("麦克风", "麦克风不可用：未检测到输入设备 · 重试中", 2, 2),
            None
        );
    }
}
