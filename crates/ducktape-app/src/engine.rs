use crate::config::{AppConfig, encode_hex};
use crate::os_setup::log_event;
use ducktape_crypto::SessionCipher;
use ducktape_input::capture::{CaptureActionSignal, CaptureLayout, spawn_capture_thread};
use ducktape_input::clipboard::{ClipboardOutgoing, spawn_clipboard_thread};
use ducktape_input::inject::InputInjector;
use ducktape_input::wifi::WifiLatencyGuard;
use ducktape_net::control::{
    FramedControlReader, LocalCaps, PeerHandshakeInfo, auth_session_initiator,
    auth_session_responder, pair_as_initiator, pair_as_responder, send_encrypted,
};
use ducktape_net::discovery::{DiscoveryEngine, IpChangeNotifier};
use ducktape_net::input_transport::{
    CapturedInputEvent, InjectCommand, InputSenderConfig, run_input_receiver, run_input_sender,
};
use ducktape_net::socket_opts::{opt_out_win11_timer_throttling, tune_tcp_stream};
use ducktape_net::video_transport::{
    DecodedVideoFrame, VideoSender, run_video_receiver_with_drops,
};
use ducktape_protocol::{ControlMsg, DeviceRole, VIDEO_FLAG_KEYFRAME, VideoCodec};
use ducktape_video::capture::{CapturedOutput, DdaCapturer, WindowFallbackCapturer};
use ducktape_video::ducktile::{DuckTileDecoder, DuckTileEncoder, TileRect};
use ducktape_video::mf_h264::{MfH264Decoder, probe_gpu_capabilities};
use ducktape_video::renderer::ProjectionViewer;
use ducktape_video::vdd::pick_primary_and_virtual;
use ducktape_video::watcher::{
    SmartSleepWatcher, find_foreground_app_window, teleport_window_to_rect,
};
use ducktape_video::{CodecPreference, HybridVideoEncoder};
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::RECT;

#[derive(Clone, Debug)]
pub struct OnlinePeerInfo {
    pub device_id_hex: String,
    pub hostname: String,
    pub ip: String,
}

pub struct SharedTelemetry {
    pub linked: AtomicBool,
    pub video_awake: AtomicBool,
    pub game_mode: AtomicBool,
    pub rtt_us: Arc<AtomicU32>,
    pub fps: AtomicU32,
    pub peer_name: Mutex<String>,
    pub peer_ip: Mutex<String>,
    pub connected_peer_id: Mutex<Option<String>>,
    pub active_codec: Mutex<String>,
    pub status_text: Mutex<String>,
    pub pairing_pin: Mutex<Option<String>>,
    pub manual_target_peer: Mutex<Option<String>>,
    pub manual_disconnect: AtomicBool,
    pub force_disconnect_flag: AtomicBool,
    pub request_keyframe_flag: AtomicBool,
    pub display_wake_meta: Mutex<(bool, String)>,
    pub discovered_peers: Mutex<Vec<OnlinePeerInfo>>,
    pub reload_flag: AtomicBool,
    pub wake_discovery_flag: AtomicBool,
    pub teleport_flag: AtomicBool,
    pub toggle_display_flag: AtomicBool,
    pub force_release_flag: AtomicBool,
    pub stop_flag: AtomicBool,
    pub config: Mutex<AppConfig>,
}

impl SharedTelemetry {
    pub fn new(cfg: AppConfig) -> Arc<Self> {
        let game = cfg.game_mode_rel;
        Arc::new(Self {
            linked: AtomicBool::new(false),
            video_awake: AtomicBool::new(false),
            game_mode: AtomicBool::new(game),
            rtt_us: Arc::new(AtomicU32::new(0)),
            fps: AtomicU32::new(0),
            peer_name: Mutex::new(String::new()),
            peer_ip: Mutex::new(String::new()),
            connected_peer_id: Mutex::new(None),
            active_codec: Mutex::new("Idle".into()),
            status_text: Mutex::new("Searching for peer...".into()),
            pairing_pin: Mutex::new(None),
            manual_target_peer: Mutex::new(None),
            manual_disconnect: AtomicBool::new(false),
            force_disconnect_flag: AtomicBool::new(false),
            request_keyframe_flag: AtomicBool::new(false),
            display_wake_meta: Mutex::new((false, "Second Monitor".into())),
            discovered_peers: Mutex::new(Vec::new()),
            reload_flag: AtomicBool::new(false),
            wake_discovery_flag: AtomicBool::new(false),
            teleport_flag: AtomicBool::new(false),
            toggle_display_flag: AtomicBool::new(false),
            force_release_flag: AtomicBool::new(false),
            stop_flag: AtomicBool::new(false),
            config: Mutex::new(cfg),
        })
    }

    pub fn format_status_line(&self) -> String {
        let linked = self.linked.load(Ordering::Relaxed);
        let peer = self.peer_name.lock().map(|g| g.clone()).unwrap_or_default();
        let ip = self.peer_ip.lock().map(|g| g.clone()).unwrap_or_default();
        let peer_id = self
            .connected_peer_id
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_default();
        let rtt = self.rtt_us.load(Ordering::Relaxed);
        let fps = self.fps.load(Ordering::Relaxed);
        let awake = self.video_awake.load(Ordering::Relaxed);
        let codec = self
            .active_codec
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let status = self
            .status_text
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let auto_conn = self.config.lock().map(|c| c.auto_connect).unwrap_or(true);
        let standby = !linked && (self.manual_disconnect.load(Ordering::Relaxed) || !auto_conn);
        format!(
            "linked={}|peer={}|ip={}|peer_id={}|rtt_us={}|fps={}|awake={}|codec={}|auto_connect={}|standby={}|status={}",
            u8::from(linked),
            peer,
            ip,
            peer_id,
            rtt,
            fps,
            u8::from(awake),
            codec,
            u8::from(auto_conn),
            u8::from(standby),
            status
        )
    }

    /// Format known paired devices and their live reachability for Tray/Settings/CLI.
    /// Each line: `PEER|<hex>|<hostname>|<ip>|<auto_connect:0/1>|<state:connected/online/offline>`
    pub fn format_peers_response(&self) -> String {
        let cfg = self.config.lock().unwrap().clone();
        let online = self.discovered_peers.lock().unwrap().clone();
        let conn_id = self.connected_peer_id.lock().unwrap().clone();
        let mut peers = cfg.paired_peers.clone();
        peers.sort_by(|a, b| {
            let ac = conn_id.as_deref() == Some(a.device_id_hex.as_str());
            let bc = conn_id.as_deref() == Some(b.device_id_hex.as_str());
            bc.cmp(&ac)
                .then_with(|| b.last_connected_ts.cmp(&a.last_connected_ts))
        });
        let mut lines = Vec::with_capacity(peers.len() + 1);
        lines.push(format!("AUTO_CONNECT={}", u8::from(cfg.auto_connect)));
        for p in peers {
            let live = online
                .iter()
                .find(|o| o.device_id_hex.eq_ignore_ascii_case(&p.device_id_hex));
            let state = if conn_id
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(&p.device_id_hex))
            {
                "connected"
            } else if live.is_some() {
                "online"
            } else {
                "offline"
            };
            let ip = live
                .map(|l| l.ip.clone())
                .or(p.last_ip.clone())
                .unwrap_or_default();
            let hostname = live
                .map(|l| l.hostname.clone())
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| p.hostname.clone());
            lines.push(format!(
                "PEER|{}|{}|{}|{}|{}",
                p.device_id_hex,
                hostname,
                ip,
                u8::from(p.auto_connect),
                state
            ));
        }
        lines.join("\n")
    }

    fn set_status(&self, s: &str) {
        if let Ok(mut g) = self.status_text.lock() {
            *g = s.to_string();
        }
    }
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

fn bind_reusable_tcp_listener(port: u16) -> std::io::Result<TcpListener> {
    let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    sock.set_reuse_address(true)?;
    sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into())?;
    sock.listen(8)?;
    let listener: TcpListener = sock.into();
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn is_peer_allowed(
    cfg: &AppConfig,
    manual_target: Option<&str>,
    manual_disconnect: bool,
    peer_did: &[u8; 16],
    peer_spub: &[u8; 32],
) -> bool {
    let Some(peer) = cfg
        .paired_peers
        .iter()
        .find(|p| p.device_id() == Some(*peer_did) && p.static_pub() == Some(*peer_spub))
    else {
        return false;
    };
    let did_hex = encode_hex(peer_did);
    if let Some(target) = manual_target {
        return target.eq_ignore_ascii_case(&did_hex);
    }
    if manual_disconnect {
        return false;
    }
    cfg.auto_connect && peer.auto_connect
}

fn collect_cached_ips(cfg: &AppConfig) -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    if let Ok(ip) = cfg.peer_ip_override.trim().parse::<Ipv4Addr>() {
        ips.push(ip);
    }
    for p in &cfg.paired_peers {
        if let Some(ip) = p.last_ipv4()
            && !ips.contains(&ip)
        {
            ips.push(ip);
        }
    }
    ips
}

fn local_caps(cfg: &AppConfig, h264_hw: bool) -> LocalCaps {
    let (primary, _) = pick_primary_and_virtual(None);
    let (w, h) = primary
        .map(|m| (m.width.max(640) as u16, m.height.max(480) as u16))
        .unwrap_or((1920, 1080));
    LocalCaps {
        role: cfg.device_role(),
        hostname: cfg.hostname.clone(),
        screen_w: w,
        screen_h: h,
        dpi_pct: 100,
        h264_hw,
        input_port: cfg.input_port,
        video_port: cfg.video_port,
    }
}

pub fn run_daemon_engine(state: Arc<SharedTelemetry>) {
    opt_out_win11_timer_throttling();
    let gpu_caps = probe_gpu_capabilities();
    let ip_notifier = IpChangeNotifier::register();
    let ip_flag = ip_notifier.as_ref().map(|n| n.flag());
    log_event(&format!(
        "Engine started | GPU={} FL=0x{:x} H264_HW={} FLIP_Safe={}",
        gpu_caps.adapter_name,
        gpu_caps.feature_level,
        gpu_caps.h264_hw_decode_safe,
        gpu_caps.flip_discard_safe
    ));

    while !state.stop_flag.load(Ordering::Acquire) {
        let cfg = state.config.lock().unwrap().clone();
        let identity = cfg.identity();
        let role = cfg.device_role();
        let caps = local_caps(&cfg, gpu_caps.h264_hw_decode_safe);

        state.linked.store(false, Ordering::Release);
        state.video_awake.store(false, Ordering::Release);
        *state.connected_peer_id.lock().unwrap() = None;
        state.set_status(if cfg.auto_connect && !state.manual_disconnect.load(Ordering::Relaxed) {
            "Searching for paired peers..."
        } else {
            "Standby (Auto-Connect disabled)"
        });

        let listener = match bind_reusable_tcp_listener(cfg.control_port) {
            Ok(l) => Some(l),
            Err(e) => {
                log_event(&format!("TCP bind error on {}: {e}", cfg.control_port));
                state.set_status(&format!("TCP port {} busy: {e}", cfg.control_port));
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };

        let cached_ips = collect_cached_ips(&cfg);
        let mut disc = DiscoveryEngine::new(
            cfg.discovery_port,
            role,
            identity.device_id(),
            identity.public_bytes(),
            cfg.control_port,
            cfg.input_port,
            cfg.video_port,
            cfg.hostname.clone(),
            cached_ips,
        )
        .ok();

        let loop_start = Instant::now();
        let mut last_probe = Instant::now() - Duration::from_secs(1);
        let mut last_dial = Instant::now() - Duration::from_secs(2);
        let mut last_direct_dial = Instant::now() - Duration::from_secs(2);
        let mut session_pair: Option<(TcpStream, Ipv4Addr, PeerHandshakeInfo, SessionCipher)> = None;

        while !state.stop_flag.load(Ordering::Acquire)
            && !state.reload_flag.load(Ordering::Acquire)
        {
            if ip_flag
                .as_ref()
                .is_some_and(|f| f.swap(false, Ordering::AcqRel))
                || state.wake_discovery_flag.swap(false, Ordering::AcqRel)
            {
                last_dial = Instant::now() - Duration::from_secs(5);
                last_direct_dial = Instant::now() - Duration::from_secs(5);
                if let Some(d) = disc.as_mut() {
                    let snap = state.config.lock().unwrap().clone();
                    d.set_cached_peer_ips(collect_cached_ips(&snap));
                    d.refresh_adapters();
                    d.send_probes();
                }
            }

            // 1. Drain queued incoming TCP connections before any outgoing dial
            if let Some(l) = &listener {
                let mut accepted = 0u8;
                while accepted < 8
                    && let Ok((mut stream, addr)) = l.accept()
                {
                    accepted += 1;
                    if tune_tcp_stream(&stream).is_err() {
                        continue;
                    }
                    let pin_opt = state.pairing_pin.lock().unwrap().clone();
                    let auth_res = if let Some(pin) = pin_opt {
                        pair_as_responder(&mut stream, &identity, &caps, &pin)
                    } else {
                        let cfg_snap = state.config.lock().unwrap().clone();
                        let target_opt = state.manual_target_peer.lock().unwrap().clone();
                        let manual_disc = state.manual_disconnect.load(Ordering::Acquire);
                        auth_session_responder(&mut stream, &identity, &caps, |did, spub| {
                            is_peer_allowed(&cfg_snap, target_opt.as_deref(), manual_disc, did, spub)
                        })
                    };
                    if let Ok((peer_info, cipher)) = auth_res {
                        let peer_ip = match addr.ip() {
                            IpAddr::V4(v4) => v4,
                            _ => Ipv4Addr::LOCALHOST,
                        };
                        session_pair = Some((stream, peer_ip, peer_info, cipher));
                        break;
                    }
                }
                if session_pair.is_some() {
                    break;
                }
            }

            // 2. Discovery probes, live online peer tracking & outgoing dial
            let pin_opt = state.pairing_pin.lock().unwrap().clone();
            let cfg_snap = state.config.lock().unwrap().clone();
            let target_opt = state.manual_target_peer.lock().unwrap().clone();
            let manual_disc = state.manual_disconnect.load(Ordering::Acquire);

            if let Some(d) = disc.as_mut() {
                if last_probe.elapsed() >= Duration::from_millis(500) {
                    d.send_probes();
                    last_probe = Instant::now();
                }
                let peers = d.poll_once();
                *state.discovered_peers.lock().unwrap() = peers
                    .iter()
                    .map(|p| OnlinePeerInfo {
                        device_id_hex: encode_hex(&p.beacon.device_id),
                        hostname: p.beacon.hostname.clone(),
                        ip: p.ip.to_string(),
                    })
                    .collect();

                // Update standby message cleanly when disconnected
                if pin_opt.is_some() {
                    state.set_status("Waiting for pairing PIN handshake...");
                } else if target_opt.is_some() {
                    state.set_status("Connecting to selected device...");
                } else if manual_disc || !cfg_snap.auto_connect {
                    let online_cnt = cfg_snap
                        .paired_peers
                        .iter()
                        .filter(|tp| {
                            peers
                                .iter()
                                .any(|o| tp.device_id() == Some(o.beacon.device_id))
                        })
                        .count();
                    state.set_status(&format!("Standby ({online_cnt} paired online)"));
                } else if cfg_snap.paired_peers.is_empty() {
                    state.set_status("Unpaired — open Settings to pair");
                } else {
                    state.set_status("Searching for paired peers...");
                }

                // Choose highest-priority eligible discovered candidate.
                // Enforce role-asymmetric dialing (Server dials immediately; Client waits in listen queue
                // until staggered fallback) so peers never deadlock in simultaneous TCP open.
                type DialCandidate = (Ipv4Addr, u16, Option<[u8; 32]>, [u8; 16], u64);
                let mut best: Option<DialCandidate> = None;
                let client_fallback_ms = 2400 + u64::from(identity.device_id()[0] % 5) * 350;
                let allow_asymmetric_dial =
                    loop_start.elapsed() >= Duration::from_millis(client_fallback_ms);
                for p in &peers {
                    let turn = role == DeviceRole::Server
                        || (role == p.beacon.role && identity.device_id() < p.beacon.device_id)
                        || target_opt.is_some()
                        || allow_asymmetric_dial;
                    if !turn {
                        continue;
                    }
                    if pin_opt.is_some() {
                        let is_new = cfg_snap
                            .paired_peers
                            .iter()
                            .all(|tp| tp.device_id() != Some(p.beacon.device_id));
                        if is_new || peers.len() == 1 {
                            best = Some((p.ip, p.beacon.control_port, None, p.beacon.device_id, 0));
                            break;
                        }
                    } else if let Some(tp) = cfg_snap.paired_peers.iter().find(|tp| {
                        tp.static_pub().is_some_and(|spub| {
                            is_peer_allowed(
                                &cfg_snap,
                                target_opt.as_deref(),
                                manual_disc,
                                &p.beacon.device_id,
                                &spub,
                            )
                        })
                    }) && let Some(spub) = tp.static_pub()
                    {
                        let replace = best
                            .as_ref()
                            .is_none_or(|b| tp.last_connected_ts > b.4);
                        if replace {
                            best = Some((
                                p.ip,
                                p.beacon.control_port,
                                Some(spub),
                                p.beacon.device_id,
                                tp.last_connected_ts,
                            ));
                        }
                    }
                }

                if let Some((ip, port, trusted_pub, _, _)) = best
                    && last_dial.elapsed() >= Duration::from_millis(800)
                {
                    last_dial = Instant::now();
                    let sa = SocketAddr::new(IpAddr::V4(ip), port);
                    if let Ok(mut stream) =
                        TcpStream::connect_timeout(&sa, Duration::from_millis(500))
                        && tune_tcp_stream(&stream).is_ok()
                    {
                        let res = if let Some(pin) = pin_opt.as_deref() {
                            pair_as_initiator(&mut stream, &identity, &caps, pin)
                        } else if let Some(spub) = trusted_pub {
                            auth_session_initiator(&mut stream, &identity, &caps, &spub)
                        } else {
                            continue;
                        };
                        if let Ok((peer_info, cipher)) = res {
                            session_pair = Some((stream, ip, peer_info, cipher));
                            break;
                        }
                    }
                }

                // Direct cached-IP / manual-IP dial fallback when UDP beacons are delayed or blocked
                if session_pair.is_none()
                    && (role == DeviceRole::Server
                        || target_opt.is_some()
                        || pin_opt.is_some()
                        || allow_asymmetric_dial)
                    && last_direct_dial.elapsed() >= Duration::from_secs(2)
                {
                    last_direct_dial = Instant::now();
                    let mut direct_targets: Vec<(Ipv4Addr, Option<[u8; 32]>)> = Vec::new();
                    if let Ok(manual_ip) = cfg_snap.peer_ip_override.trim().parse::<Ipv4Addr>() {
                        if pin_opt.is_some() {
                            direct_targets.push((manual_ip, None));
                        } else if let Some(ref tid) = target_opt {
                            if let Some(spub) = cfg_snap
                                .paired_peers
                                .iter()
                                .find(|tp| tp.device_id_hex.eq_ignore_ascii_case(tid))
                                .and_then(|tp| tp.static_pub())
                            {
                                direct_targets.push((manual_ip, Some(spub)));
                            }
                        } else if cfg_snap.auto_connect
                            && !manual_disc
                            && let Some(spub) = cfg_snap.primary_peer().and_then(|p| p.static_pub())
                        {
                            direct_targets.push((manual_ip, Some(spub)));
                        }
                    }
                    if pin_opt.is_none() && (!manual_disc || target_opt.is_some()) {
                        let mut saved = cfg_snap.paired_peers.clone();
                        saved.sort_by_key(|a| std::cmp::Reverse(a.last_connected_ts));
                        for tp in saved {
                            if let Some(did) = tp.device_id()
                                && let Some(spub) = tp.static_pub()
                                && is_peer_allowed(
                                    &cfg_snap,
                                    target_opt.as_deref(),
                                    manual_disc,
                                    &did,
                                    &spub,
                                )
                                && let Some(ip) = tp.last_ipv4()
                            {
                                direct_targets.push((ip, Some(spub)));
                            }
                        }
                    }
                    for (ip, trusted_pub) in direct_targets {
                        let sa = SocketAddr::new(IpAddr::V4(ip), cfg_snap.control_port);
                        if let Ok(mut stream) =
                            TcpStream::connect_timeout(&sa, Duration::from_millis(450))
                            && tune_tcp_stream(&stream).is_ok()
                        {
                            let res = if let Some(pin) = pin_opt.as_deref() {
                                pair_as_initiator(&mut stream, &identity, &caps, pin)
                            } else if let Some(spub) = trusted_pub {
                                auth_session_initiator(&mut stream, &identity, &caps, &spub)
                            } else {
                                continue;
                            };
                            if let Ok((peer_info, cipher)) = res {
                                session_pair = Some((stream, ip, peer_info, cipher));
                                break;
                            }
                        }
                    }
                    if session_pair.is_some() {
                        break;
                    }
                }
            } else {
                std::thread::sleep(Duration::from_millis(120));
            }
        }

        if state.reload_flag.swap(false, Ordering::AcqRel) {
            continue;
        }

        if let Some((stream, peer_ip, peer_info, master_cipher)) = session_pair {
            *state.pairing_pin.lock().unwrap() = None;
            {
                let mut g = state.config.lock().unwrap();
                g.upsert_peer(
                    peer_info.device_id,
                    peer_info.static_pub,
                    peer_info.hostname.clone(),
                    Some(peer_ip),
                );
                let _ = g.save();
            }
            drop(listener);
            drop(disc);
            run_active_session(
                Arc::clone(&state),
                stream,
                peer_ip,
                peer_info,
                master_cipher,
                &gpu_caps,
            );
        }
    }
}

fn run_active_session(
    state: Arc<SharedTelemetry>,
    stream: TcpStream,
    peer_ip: Ipv4Addr,
    peer: PeerHandshakeInfo,
    master_cipher: SessionCipher,
    gpu_caps: &ducktape_video::mf_h264::GpuCapabilities,
) {
    let cfg = state.config.lock().unwrap().clone();
    let session_stop = Arc::new(AtomicBool::new(false));
    let peer_hex = encode_hex(&peer.device_id);

    state.linked.store(true, Ordering::Release);
    state.force_disconnect_flag.store(false, Ordering::Release);
    *state.connected_peer_id.lock().unwrap() = Some(peer_hex.clone());
    *state.peer_name.lock().unwrap() = peer.hostname.clone();
    *state.peer_ip.lock().unwrap() = peer_ip.to_string();
    state.set_status(&format!("Connected to {} ({peer_ip})", peer.hostname));
    log_event(&format!(
        "Session connected: peer={} id={} ip={} role={:?}",
        peer.hostname, peer_hex, peer_ip, peer.role
    ));

    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let Ok(write_stream) = stream.try_clone() else {
        return;
    };
    let mut read_stream = stream;

    let ctrl_tx_cipher = master_cipher.derive_channel(b"ctrl");
    let mut ctrl_rx_cipher = master_cipher.derive_channel(b"ctrl");
    let input_cipher = master_cipher.derive_channel(b"input");
    let video_cipher = master_cipher.derive_channel(b"video");

    let ctrl_tx = Arc::new(Mutex::new((write_stream, ctrl_tx_cipher)));

    // Clipboard sync thread
    let (tx_clip_out, rx_clip_out) = std::sync::mpsc::channel();
    let (clip_handle, clip_pending, clip_thread) = spawn_clipboard_thread(tx_clip_out);
    let clip_stop = Arc::clone(&session_stop);
    let clip_ctrl = Arc::clone(&ctrl_tx);
    let clip_enabled = cfg.clipboard_sync;
    let clip_fwd = std::thread::Builder::new()
        .name("ducktape-clip-tx".into())
        .spawn(move || {
            while !clip_stop.load(Ordering::Acquire) {
                match rx_clip_out.recv_timeout(Duration::from_millis(200)) {
                    Ok(item) if clip_enabled => {
                        let msg = match item {
                            ClipboardOutgoing::Text { seq, text } => {
                                ControlMsg::ClipboardText { seq, text }
                            }
                            ClipboardOutgoing::ImageLz4 {
                                seq,
                                raw_len,
                                lz4_dib,
                            } => ControlMsg::ClipboardImageLz4 {
                                seq,
                                raw_len,
                                lz4_dib,
                            },
                        };
                        if let Ok(mut guard) = clip_ctrl.lock() {
                            let (ref mut s, ref mut c) = *guard;
                            if send_encrypted(s, c, &msg).is_err() {
                                break;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(_) => break,
                }
            }
        })
        .unwrap();

    let mut worker_threads: Vec<std::thread::JoinHandle<()>> = Vec::new();
    let mut capture_handle_opt = None;
    let mut _wifi_guard = None;
    let mut viewer_wake_flag: Option<Arc<AtomicBool>> = None;

    if cfg.device_role() == DeviceRole::Server {
        let (primary_mon, virtual_mon) =
            pick_primary_and_virtual(Some(cfg.preferred_virtual_monitor.as_str()));
        let server_rect = primary_mon
            .as_ref()
            .map(|m| m.rect)
            .unwrap_or(RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            });
        let layout = CaptureLayout {
            server_rect,
            client_w: i32::from(peer.screen_w.max(640)),
            client_h: i32::from(peer.screen_h.max(480)),
            edge: cfg.client_edge,
            vertical_offset_px: cfg.vertical_offset_px,
            edge_resistance_px: cfg.edge_resistance_px,
            corner_deadzone_px: cfg.corner_deadzone_px,
            virtual_monitor_rect: virtual_mon.as_ref().map(|m| m.rect),
        };

        let (prod, cons) = rtrb::RingBuffer::<CapturedInputEvent>::new(4096);
        let state_sig = Arc::clone(&state);
        let (cap_handle, cap_thread) = spawn_capture_thread(layout, prod, move |sig| match sig {
            CaptureActionSignal::TeleportActiveWindow => {
                state_sig.teleport_flag.store(true, Ordering::Release);
            }
            CaptureActionSignal::ToggleNativeVsVdd => {
                state_sig.toggle_display_flag.store(true, Ordering::Release);
            }
        });
        let shared_cap = Arc::clone(&cap_handle.shared);
        capture_handle_opt = Some(cap_handle);
        worker_threads.push(cap_thread);

        let sender_cfg = InputSenderConfig {
            remote_w: i32::from(peer.screen_w.max(640)),
            remote_h: i32::from(peer.screen_h.max(480)),
            scale_x: 1.0,
            scale_y: 1.0,
            game_mode_rel: cfg.game_mode_rel,
            rate_hz: cfg.input_rate_hz,
        };
        let in_stop = Arc::clone(&session_stop);
        let srtt_out = Arc::clone(&state.rtt_us);
        let peer_in_addr = SocketAddr::new(IpAddr::V4(peer_ip), peer.input_port);
        let in_thread = std::thread::Builder::new()
            .name("ducktape-in-tx".into())
            .spawn(move || {
                let _ = run_input_sender(
                    0,
                    peer_in_addr,
                    input_cipher,
                    cons,
                    sender_cfg,
                    in_stop,
                    srtt_out,
                );
            })
            .unwrap();
        worker_threads.push(in_thread);

        let vid_stop = Arc::clone(&session_stop);
        let vid_state = Arc::clone(&state);
        let vid_ctrl = Arc::clone(&ctrl_tx);
        let peer_vid_addr = SocketAddr::new(IpAddr::V4(peer_ip), peer.video_port);
        let client_h264_hw = peer.h264_hw;
        let vid_thread = std::thread::Builder::new()
            .name("ducktape-vid-tx".into())
            .spawn(move || {
                run_host_video_loop(
                    vid_state,
                    vid_stop,
                    vid_ctrl,
                    shared_cap,
                    video_cipher,
                    peer_vid_addr,
                    virtual_mon.map(|m| m.rect),
                    client_h264_hw,
                );
            })
            .unwrap();
        worker_threads.push(vid_thread);
    } else {
        // Client role
        if cfg.wifi_shield {
            _wifi_guard = WifiLatencyGuard::acquire();
        }
        let (tx_inj, rx_inj) = std::sync::mpsc::channel::<Vec<InjectCommand>>();
        let inj_stop = Arc::clone(&session_stop);
        let inj_thread = std::thread::Builder::new()
            .name("ducktape-inject".into())
            .spawn(move || {
                let mut injector = InputInjector::new();
                while !inj_stop.load(Ordering::Acquire) {
                    match rx_inj.recv_timeout(Duration::from_millis(200)) {
                        Ok(cmds) => {
                            let _ = injector.execute_batch(&cmds);
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => break,
                    }
                }
                injector.release_all();
            })
            .unwrap();
        worker_threads.push(inj_thread);

        let in_stop = Arc::clone(&session_stop);
        let bind_in_port = cfg.input_port;
        let in_rx_thread = std::thread::Builder::new()
            .name("ducktape-in-rx".into())
            .spawn(move || {
                let _ = run_input_receiver(bind_in_port, input_cipher, in_stop, |cmds| {
                    let _ = tx_inj.send(cmds.to_vec());
                });
            })
            .unwrap();
        worker_threads.push(in_rx_thread);

        let latest_slot: Arc<(Mutex<Option<DecodedVideoFrame>>, Condvar)> =
            Arc::new((Mutex::new(None), Condvar::new()));
        let slot_rx = Arc::clone(&latest_slot);
        let v_rx_stop = Arc::clone(&session_stop);
        let vid_drop_flag = Arc::new(AtomicBool::new(false));
        let vid_drop_rx = Arc::clone(&vid_drop_flag);
        let bind_vid_port = cfg.video_port;
        let v_rx_thread = std::thread::Builder::new()
            .name("ducktape-vid-rx".into())
            .spawn(move || {
                let _ = run_video_receiver_with_drops(
                    bind_vid_port,
                    video_cipher,
                    v_rx_stop,
                    Some(vid_drop_rx),
                    |frame| {
                        let (lock, cv) = &*slot_rx;
                        if let Ok(mut g) = lock.lock() {
                            *g = Some(frame);
                            cv.notify_one();
                        }
                    },
                );
            })
            .unwrap();
        worker_threads.push(v_rx_thread);

        let wake_flag = Arc::new(AtomicBool::new(false));
        viewer_wake_flag = Some(Arc::clone(&wake_flag));
        let (primary_mon, _) = pick_primary_and_virtual(None);
        let mon_rect = primary_mon.map(|m| m.rect).unwrap_or(RECT {
            left: 0,
            top: 0,
            right: 1366,
            bottom: 768,
        });
        let flip_safe = gpu_caps.flip_discard_safe;
        let disp_stop = Arc::clone(&session_stop);
        let disp_state = Arc::clone(&state);
        let disp_ctrl = Arc::clone(&ctrl_tx);
        let disp_thread = std::thread::Builder::new()
            .name("ducktape-viewer".into())
            .spawn(move || {
                run_client_viewer_loop(
                    disp_state,
                    disp_stop,
                    wake_flag,
                    vid_drop_flag,
                    disp_ctrl,
                    latest_slot,
                    mon_rect,
                    flip_safe,
                );
            })
            .unwrap();
        worker_threads.push(disp_thread);
    }

    // Timeout-safe control loop with 5-second dead-peer watchdog
    let mut framed = FramedControlReader::new();
    let mut last_ping = Instant::now();
    let mut last_peer_rx = Instant::now();
    let mut end_reason = "stream closed";

    while !state.stop_flag.load(Ordering::Acquire)
        && !state.reload_flag.load(Ordering::Acquire)
        && !session_stop.load(Ordering::Acquire)
    {
        if state.force_disconnect_flag.swap(false, Ordering::AcqRel) {
            end_reason = "manual disconnect";
            break;
        }
        if last_peer_rx.elapsed() >= Duration::from_secs(5) {
            end_reason = "peer heartbeat timeout (5s)";
            break;
        }
        if state.force_release_flag.swap(false, Ordering::AcqRel)
            && let Some(ch) = &capture_handle_opt
        {
            ch.force_release_local();
        }
        if last_ping.elapsed() >= Duration::from_secs(1) {
            last_ping = Instant::now();
            if let Ok(mut g) = ctrl_tx.lock() {
                let (ref mut s, ref mut c) = *g;
                if send_encrypted(s, c, &ControlMsg::Ping { ts_us: now_us() }).is_err() {
                    end_reason = "control ping write error";
                    break;
                }
            }
        }

        match framed.try_read_encrypted(&mut read_stream, &mut ctrl_rx_cipher) {
            Ok(Some(msg)) => {
                last_peer_rx = Instant::now();
                match msg {
                    ControlMsg::Ping { ts_us } => {
                        if let Ok(mut g) = ctrl_tx.lock() {
                            let (ref mut s, ref mut c) = *g;
                            let _ = send_encrypted(s, c, &ControlMsg::Pong { ts_us });
                        }
                    }
                    ControlMsg::Pong { ts_us } => {
                        let rtt = now_us().saturating_sub(ts_us) as u32;
                        if rtt < 2_000_000 {
                            state.rtt_us.store(rtt, Ordering::Relaxed);
                        }
                    }
                    ControlMsg::ClipboardText { .. } | ControlMsg::ClipboardImageLz4 { .. } => {
                        if cfg.clipboard_sync {
                            clip_handle.apply_remote(msg, &clip_pending);
                        }
                    }
                    ControlMsg::DisplayWake {
                        seamless_window,
                        title,
                        ..
                    } => {
                        *state.display_wake_meta.lock().unwrap() = (seamless_window, title);
                        state.video_awake.store(true, Ordering::Release);
                        if let Some(wf) = &viewer_wake_flag {
                            wf.store(true, Ordering::Release);
                        }
                    }
                    ControlMsg::DisplaySleep => {
                        state.video_awake.store(false, Ordering::Release);
                        if let Some(wf) = &viewer_wake_flag {
                            wf.store(false, Ordering::Release);
                        }
                    }
                    ControlMsg::RequestKeyframe => {
                        state.request_keyframe_flag.store(true, Ordering::Release);
                    }
                    ControlMsg::StatsFeedback { rtt_us, fps, .. } => {
                        if rtt_us > 0 {
                            state.rtt_us.store(rtt_us, Ordering::Relaxed);
                        }
                        state.fps.store(u32::from(fps), Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
            Ok(None) => continue,
            Err(e) => {
                log_event(&format!("Control read ended ({end_reason}): {e}"));
                end_reason = "control socket closed";
                break;
            }
        }
    }

    log_event(&format!(
        "Session disconnected: peer={} reason={}",
        peer.hostname, end_reason
    ));

    // Only clear manual_target_peer once session actually ran & ended, unless user is switching
    if end_reason != "manual disconnect" {
        *state.manual_target_peer.lock().unwrap() = None;
    }

    session_stop.store(true, Ordering::Release);
    if let Some(ch) = capture_handle_opt {
        ch.stop();
    }
    clip_handle.stop();
    let _ = clip_thread.join();
    let _ = clip_fwd.join();
    for h in worker_threads {
        let _ = h.join();
    }
    state.linked.store(false, Ordering::Release);
    state.video_awake.store(false, Ordering::Release);
    state.fps.store(0, Ordering::Relaxed);
    *state.connected_peer_id.lock().unwrap() = None;
    *state.active_codec.lock().unwrap() = "Idle".into();
}

#[allow(clippy::too_many_arguments)]
fn run_host_video_loop(
    state: Arc<SharedTelemetry>,
    stop: Arc<AtomicBool>,
    ctrl_tx: Arc<Mutex<(TcpStream, SessionCipher)>>,
    shared_cap: Arc<ducktape_input::capture::SharedCaptureState>,
    video_cipher: SessionCipher,
    peer_vid_addr: SocketAddr,
    mut virtual_rect: Option<RECT>,
    client_h264_hw: bool,
) {
    let Ok(mut sender) = VideoSender::connect(0, peer_vid_addr, video_cipher) else {
        return;
    };
    let mut watcher = virtual_rect.map(SmartSleepWatcher::new);
    let mut dda: Option<DdaCapturer> = None;
    let mut hybrid: Option<HybridVideoEncoder> = None;
    let mut last_vdd_probe = Instant::now();

    // Zero-driver fallback window stream state
    let mut fallback_win: Option<(WindowFallbackCapturer, DuckTileEncoder, String)> = None;
    let mut was_awake = false;
    let mut pending_kf = false;
    let mut fps_count = 0u32;
    let mut fps_timer = Instant::now();

    while !stop.load(Ordering::Acquire) {
        let cfg_snap = state.config.lock().unwrap().clone();
        let force_kf = state.request_keyframe_flag.swap(false, Ordering::AcqRel);

        if virtual_rect.is_none() && last_vdd_probe.elapsed() >= Duration::from_secs(3) {
            last_vdd_probe = Instant::now();
            let (_, vmon) = pick_primary_and_virtual(Some(cfg_snap.preferred_virtual_monitor.as_str()));
            if let Some(m) = vmon {
                log_event(&format!(
                    "Detected newly attached virtual display: {} ({}x{})",
                    m.device_string, m.width, m.height
                ));
                virtual_rect = Some(m.rect);
                watcher = Some(SmartSleepWatcher::new(m.rect));
                shared_cap.vdd_left.store(m.rect.left, Ordering::Release);
                shared_cap.vdd_top.store(m.rect.top, Ordering::Release);
                shared_cap.vdd_right.store(m.rect.right, Ordering::Release);
                shared_cap.vdd_bottom.store(m.rect.bottom, Ordering::Release);
                shared_cap.vdd_present.store(true, Ordering::Release);
            }
        }

        if state.teleport_flag.swap(false, Ordering::AcqRel) {
            if let Some(vr) = virtual_rect {
                if let Some((hwnd, _, _)) = find_foreground_app_window() {
                    let _ = teleport_window_to_rect(hwnd, vr);
                }
            } else if fallback_win.is_some() {
                fallback_win = None;
            } else if let Some((hwnd, title, _)) = find_foreground_app_window()
                && let Ok(cap) = WindowFallbackCapturer::new(hwnd)
            {
                fallback_win = Some((cap, DuckTileEncoder::new(1280, 720), title));
            }
        }

        // Handle Zero-Driver Single-Window Stream fallback if active
        if let Some((ref mut wcap, ref mut tenc, ref title)) = fallback_win {
            if !was_awake {
                was_awake = true;
                state.video_awake.store(true, Ordering::Release);
                if let Ok(mut g) = ctrl_tx.lock() {
                    let (ref mut s, ref mut c) = *g;
                    let _ = send_encrypted(
                        s,
                        c,
                        &ControlMsg::DisplayWake {
                            width: 1280,
                            height: 720,
                            seamless_window: true,
                            title: title.clone(),
                        },
                    );
                }
            }
            if force_kf {
                tenc.invalidate();
            }
            match wcap.capture() {
                Ok((w, h, bgra)) => {
                    tenc.resize(w, h);
                    let dirty = [TileRect { x: 0, y: 0, w, h }];
                    let (codec, payload) = tenc.encode_frame(
                        &bgra,
                        usize::from(w) * 4,
                        &[],
                        &dirty,
                        force_kf,
                        false,
                    );
                    if !payload.is_empty() {
                        let _ = sender.send_frame(
                            1,
                            codec,
                            VIDEO_FLAG_KEYFRAME,
                            w,
                            h,
                            0,
                            0,
                            &payload,
                            cfg_snap.fec_percent,
                        );
                        *state.active_codec.lock().unwrap() = "DuckTile (Window)".into();
                        fps_count += 1;
                    }
                }
                Err(_) => {
                    fallback_win = None;
                }
            }
            if fps_timer.elapsed() >= Duration::from_secs(1) {
                state.fps.store(fps_count, Ordering::Relaxed);
                fps_count = 0;
                fps_timer = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(16));
            continue;
        }

        // Virtual Monitor Smart-Sleep path
        let mut awake_now = false;
        let mut wake_title = String::new();
        if let Some(w) = watcher.as_mut() {
            let pres = w.poll();
            shared_cap
                .dragging_window
                .store(pres.is_dragging, Ordering::Release);
            if cfg_snap.smart_sleep_vdd {
                awake_now = pres.any_window_on_virtual;
                wake_title = pres.top_title;
            } else {
                awake_now = true;
                wake_title = "Second Monitor".into();
            }
            shared_cap
                .edge_guard_empty_vdd
                .store(!awake_now, Ordering::Release);
        }

        let mut woke_this_tick = false;
        if awake_now != was_awake {
            was_awake = awake_now;
            state.video_awake.store(awake_now, Ordering::Release);
            if awake_now {
                woke_this_tick = true;
                if let Some(vr) = virtual_rect {
                    match DdaCapturer::for_monitor_rect(vr) {
                        Ok(cap) => {
                            let w = cap.width;
                            let h = cap.height;
                            let enc = HybridVideoEncoder::new(
                                Some((&cap.device, &cap.context)),
                                w,
                                h,
                                cfg_snap.codec_mode,
                                client_h264_hw,
                                i64::from(cfg_snap.target_bitrate_mbps.max(2)) * 1_000_000,
                            );
                            dda = Some(cap);
                            hybrid = Some(enc);
                            log_event(&format!("Virtual display woke ({w}x{h})"));
                            if let Ok(mut g) = ctrl_tx.lock() {
                                let (ref mut s, ref mut c) = *g;
                                let _ = send_encrypted(
                                    s,
                                    c,
                                    &ControlMsg::DisplayWake {
                                        width: w,
                                        height: h,
                                        seamless_window: false,
                                        title: wake_title,
                                    },
                                );
                            }
                        }
                        Err(e) => {
                            log_event(&format!("DdaCapturer init failed for virtual display: {e}"));
                        }
                    }
                }
            } else {
                dda = None;
                hybrid = None;
                state.fps.store(0, Ordering::Relaxed);
                *state.active_codec.lock().unwrap() = "Sleeping (0%)".into();
                log_event("Virtual display went to sleep (0% load)");
                if let Ok(mut g) = ctrl_tx.lock() {
                    let (ref mut s, ref mut c) = *g;
                    let _ = send_encrypted(s, c, &ControlMsg::DisplaySleep);
                }
            }
        }

        if !awake_now {
            std::thread::sleep(Duration::from_millis(40));
            continue;
        }

        if let (Some(cap), Some(enc)) = (dda.as_mut(), hybrid.as_mut()) {
            if woke_this_tick || force_kf {
                pending_kf = true;
            }
            if force_kf {
                enc.invalidate_keyframe();
            }
            let need_cpu =
                pending_kf || cfg_snap.codec_mode != CodecPreference::H264Prefer || !enc.has_amf();
            let mut emit_frame = |frame: ducktape_video::EncodedFrame,
                                  w: u16,
                                  h: u16,
                                  cx: i16,
                                  cy: i16| {
                let label = match frame.codec {
                    VideoCodec::DuckTileLossless => "DuckTile 4:4:4",
                    VideoCodec::DuckTileMotion => "DuckTile Motion",
                    VideoCodec::H264AnnexB => "AMF H.264 HW",
                };
                *state.active_codec.lock().unwrap() = label.into();
                let _ = sender.send_frame(
                    frame.tile_gen,
                    frame.codec,
                    frame.flags,
                    w,
                    h,
                    cx,
                    cy,
                    &frame.payload,
                    cfg_snap.fec_percent,
                );
                fps_count += 1;
            };
            let kf_cursor = match cap.capture_next(16, need_cpu) {
                Ok(CapturedOutput::Timeout) => Some((0i16, 0i16)),
                Ok(CapturedOutput::CursorOnly { x, y, .. }) => Some((x as i16, y as i16)),
                Ok(CapturedOutput::Frame {
                    width,
                    height,
                    bgra,
                    gpu_texture,
                    moves,
                    dirty,
                    cursor_x,
                    cursor_y,
                    ..
                }) => {
                    if let Some(frame) = enc.encode(
                        &bgra,
                        gpu_texture.as_ref(),
                        &moves,
                        &dirty,
                        pending_kf,
                        true,
                    ) {
                        emit_frame(frame, width, height, cursor_x as i16, cursor_y as i16);
                        pending_kf = false;
                    }
                    None
                }
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(50));
                    None
                }
            };
            if let Some((cx, cy)) = kf_cursor
                && pending_kf
                && let Some(bgra) = cap.last_frame_bgra()
            {
                enc.invalidate_keyframe();
                if let Some(frame) = enc.encode(bgra, None, &[], &[], true, true) {
                    emit_frame(frame, cap.width, cap.height, cx, cy);
                    pending_kf = false;
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(40));
        }

        if fps_timer.elapsed() >= Duration::from_secs(1) {
            state.fps.store(fps_count, Ordering::Relaxed);
            fps_count = 0;
            fps_timer = Instant::now();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_client_viewer_loop(
    state: Arc<SharedTelemetry>,
    stop: Arc<AtomicBool>,
    wake_flag: Arc<AtomicBool>,
    vid_drop_flag: Arc<AtomicBool>,
    ctrl_tx: Arc<Mutex<(TcpStream, SessionCipher)>>,
    latest_slot: Arc<(Mutex<Option<DecodedVideoFrame>>, Condvar)>,
    mon_rect: RECT,
    flip_safe: bool,
) {
    let Ok(mut viewer) = ProjectionViewer::create(mon_rect, flip_safe) else {
        log_event("ProjectionViewer::create failed");
        return;
    };
    let mut tile_dec = DuckTileDecoder::new(1366, 768);
    let mut h264_dec: Option<MfH264Decoder> = None;
    let mut h264_bgra = Vec::new();
    let mut peek_native = false;
    let mut fps_count = 0u32;
    let mut fps_timer = Instant::now();
    let mut last_frame_at = Instant::now();
    let mut last_kf_req = Instant::now() - Duration::from_secs(2);
    let mut was_showing = false;

    while !stop.load(Ordering::Acquire) {
        if state.toggle_display_flag.swap(false, Ordering::AcqRel) {
            peek_native = !peek_native;
        }
        let should_show = wake_flag.load(Ordering::Acquire) && !peek_native;
        if should_show != was_showing {
            was_showing = should_show;
            let (seamless, title) = state.display_wake_meta.lock().unwrap().clone();
            viewer.set_borderless(!seamless);
            viewer.set_visible(should_show, Some(&title));
            if should_show {
                last_frame_at = Instant::now();
            }
        }
        viewer.pump_messages();

        let frame_opt = {
            let (lock, cv) = &*latest_slot;
            let mut g = lock.lock().unwrap();
            if g.is_none() {
                let (ng, _) = cv.wait_timeout(g, Duration::from_millis(40)).unwrap();
                g = ng;
            }
            g.take()
        };

        if let Some(frame) = frame_opt {
            match frame.codec {
                VideoCodec::DuckTileLossless | VideoCodec::DuckTileMotion => {
                    if tile_dec.decode_into_canvas(&frame.payload).is_ok() {
                        last_frame_at = Instant::now();
                        *state.active_codec.lock().unwrap() =
                            if frame.codec == VideoCodec::DuckTileLossless {
                                "DuckTile 4:4:4".into()
                            } else {
                                "DuckTile Motion".into()
                            };
                        viewer.present_bgra(
                            tile_dec.width,
                            tile_dec.height,
                            &tile_dec.canvas_bgra,
                            frame.cursor_x,
                            frame.cursor_y,
                            true,
                        );
                        fps_count += 1;
                    }
                }
                VideoCodec::H264AnnexB => {
                    if h264_dec.is_none() {
                        h264_dec = MfH264Decoder::new(frame.width, frame.height).ok();
                    }
                    if let Some(dec) = h264_dec.as_mut()
                        && let Ok(Some((dw, dh))) = dec.decode_annex_b(&frame.payload, &mut h264_bgra)
                    {
                        last_frame_at = Instant::now();
                        *state.active_codec.lock().unwrap() = "H.264 DXVA/MFT".into();
                        viewer.present_bgra(
                            dw,
                            dh,
                            &h264_bgra,
                            frame.cursor_x,
                            frame.cursor_y,
                            true,
                        );
                        fps_count += 1;
                    }
                }
            }
        } else if should_show
            && (vid_drop_flag.swap(false, Ordering::AcqRel)
                || last_frame_at.elapsed() >= Duration::from_millis(700))
            && last_kf_req.elapsed() >= Duration::from_secs(1)
        {
            last_kf_req = Instant::now();
            if let Ok(mut g) = ctrl_tx.lock() {
                let (ref mut s, ref mut c) = *g;
                let _ = send_encrypted(s, c, &ControlMsg::RequestKeyframe);
            }
        }

        if fps_timer.elapsed() >= Duration::from_secs(1) {
            state.fps.store(fps_count, Ordering::Relaxed);
            fps_count = 0;
            fps_timer = Instant::now();
        }
    }
    viewer.set_visible(false, None);
}
