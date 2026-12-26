use crate::config::{AppConfig, DisplayMode, encode_hex};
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
use ducktape_protocol::{
    ControlMsg, DeviceRole, RWIN_INPUT_BTN_DOWN, RWIN_INPUT_BTN_UP, RWIN_INPUT_FOCUS_LOST,
    RWIN_INPUT_HWHEEL, RWIN_INPUT_KEY_DOWN, RWIN_INPUT_KEY_UP, RWIN_INPUT_MOVE, RWIN_INPUT_WHEEL,
    VIDEO_FLAG_KEYFRAME, VideoCodec,
};
use ducktape_video::capture::{CapturedOutput, DdaCapturer, WindowFallbackCapturer};
use ducktape_video::ducktile::{DuckTileDecoder, DuckTileEncoder, TileRect};
use ducktape_video::mf_h264::{MfH264Decoder, probe_gpu_capabilities};
use ducktape_video::renderer::{ProjectionViewer, ViewerEvent};
use ducktape_video::vdd::{ensure_vdd_ready_for_resolution, pick_primary_and_virtual};
use ducktape_video::watcher::{
    SmartSleepWatcher, bring_window_to_foreground, find_foreground_app_window,
    get_window_bounds_raw, is_valid_app_window, resize_window_to_size,
    restore_hidden_or_minimized_placement, restore_window_to_rect, stage_window_on_virtual,
    teleport_window_to_rect,
};
use ducktape_video::{CodecPreference, HybridVideoEncoder};
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
    pub display_wake_meta: Mutex<(u16, u16, bool, String)>,
    pub display_wake_gen: AtomicU64,
    pub discovered_peers: Mutex<Vec<OnlinePeerInfo>>,
    pub reload_flag: AtomicBool,
    pub wake_discovery_flag: AtomicBool,
    pub teleport_flag: AtomicBool,
    pub return_window_flag: AtomicBool,
    pub hosted_window_title: Mutex<String>,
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
            display_wake_meta: Mutex::new((1366, 768, false, "Second Monitor".into())),
            display_wake_gen: AtomicU64::new(0),
            discovered_peers: Mutex::new(Vec::new()),
            reload_flag: AtomicBool::new(false),
            wake_discovery_flag: AtomicBool::new(false),
            teleport_flag: AtomicBool::new(false),
            return_window_flag: AtomicBool::new(false),
            hosted_window_title: Mutex::new(String::new()),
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
    let hosted_window: Arc<Mutex<Option<HostedWindow>>> = Arc::new(Mutex::new(None));

    if cfg.device_role() == DeviceRole::Server {
        let (primary_mon, mut virtual_mon) =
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
        let need_vdd_align = cfg.preferred_virtual_monitor.is_empty()
            || virtual_mon.as_ref().is_none_or(|m| m.is_virtual_candidate);
        if need_vdd_align
            && let Some(m) =
                ensure_vdd_ready_for_resolution(peer.screen_w, peer.screen_h, server_rect)
        {
            log_event(&format!(
                "Virtual display aligned to client native {}x{}: {} ({}x{})",
                peer.screen_w, peer.screen_h, m.device_string, m.width, m.height
            ));
            virtual_mon = Some(m);
        }
        let layout = CaptureLayout {
            server_rect,
            client_w: i32::from(peer.screen_w.max(640)),
            client_h: i32::from(peer.screen_h.max(480)),
            edge: cfg.client_edge,
            vertical_offset_px: cfg.vertical_offset_px,
            edge_resistance_px: cfg.edge_resistance_px,
            corner_deadzone_px: cfg.corner_deadzone_px,
            virtual_monitor_rect: virtual_mon.as_ref().map(|m| m.rect),
            seamless_window_mode: cfg.display_mode == DisplayMode::SeamlessWindow,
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
        let vid_hosted = Arc::clone(&hosted_window);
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
                    vid_hosted,
                    video_cipher,
                    peer_vid_addr,
                    server_rect,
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

    // Timeout-safe control loop with 8-second dead-peer watchdog
    let mut framed = FramedControlReader::new();
    let mut last_ping = Instant::now();
    let mut last_peer_rx = Instant::now();
    let mut end_reason = "stream closed";
    let mut remote_win_injector = InputInjector::new();

    while !state.stop_flag.load(Ordering::Acquire)
        && !state.reload_flag.load(Ordering::Acquire)
        && !session_stop.load(Ordering::Acquire)
    {
        if state.force_disconnect_flag.swap(false, Ordering::AcqRel) {
            end_reason = "manual disconnect";
            break;
        }
        if last_peer_rx.elapsed() >= Duration::from_secs(8) {
            end_reason = "peer heartbeat timeout (8s)";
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
                        width,
                        height,
                        seamless_window,
                        title,
                    } => {
                        *state.display_wake_meta.lock().unwrap() =
                            (width, height, seamless_window, title);
                        state.display_wake_gen.fetch_add(1, Ordering::AcqRel);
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
                    ControlMsg::RemoteWindowInput {
                        kind,
                        x,
                        y,
                        param1,
                        param2,
                    } if cfg.device_role() == DeviceRole::Server => {
                        let target = hosted_window.lock().unwrap().as_ref().and_then(|h| {
                            is_valid_app_window(h.hwnd).then(|| {
                                let (ox, oy) = get_window_bounds_raw(h.hwnd)
                                    .map(|r| (r.left, r.top))
                                    .unwrap_or(h.crop_origin);
                                (h.hwnd, ox, oy)
                            })
                        });
                        if let Some((hwnd, ox, oy)) = target {
                            let sx = ox + x;
                            let sy = oy + y;
                            match kind {
                                RWIN_INPUT_MOVE => {
                                    remote_win_injector
                                        .execute_batch(&[InjectCommand::MoveAbs { x: sx, y: sy }]);
                                }
                                RWIN_INPUT_BTN_DOWN => {
                                    bring_window_to_foreground(hwnd);
                                    remote_win_injector.execute_batch(&[
                                        InjectCommand::MoveAbs { x: sx, y: sy },
                                        InjectCommand::MouseButton {
                                            button: param1 as u8,
                                            down: true,
                                            x: sx,
                                            y: sy,
                                            abs: true,
                                        },
                                    ]);
                                }
                                RWIN_INPUT_BTN_UP => {
                                    remote_win_injector.execute_batch(&[
                                        InjectCommand::MoveAbs { x: sx, y: sy },
                                        InjectCommand::MouseButton {
                                            button: param1 as u8,
                                            down: false,
                                            x: sx,
                                            y: sy,
                                            abs: true,
                                        },
                                    ]);
                                }
                                RWIN_INPUT_WHEEL => {
                                    remote_win_injector.execute_batch(&[
                                        InjectCommand::MoveAbs { x: sx, y: sy },
                                        InjectCommand::Wheel {
                                            delta: param1 as i16,
                                            horizontal: false,
                                        },
                                    ]);
                                }
                                RWIN_INPUT_HWHEEL => {
                                    remote_win_injector.execute_batch(&[
                                        InjectCommand::MoveAbs { x: sx, y: sy },
                                        InjectCommand::Wheel {
                                            delta: param1 as i16,
                                            horizontal: true,
                                        },
                                    ]);
                                }
                                RWIN_INPUT_KEY_DOWN => {
                                    bring_window_to_foreground(hwnd);
                                    remote_win_injector.execute_batch(&[InjectCommand::Key {
                                        scan: param1,
                                        flags: param2,
                                        down: true,
                                    }]);
                                }
                                RWIN_INPUT_KEY_UP => {
                                    remote_win_injector.execute_batch(&[InjectCommand::Key {
                                        scan: param1,
                                        flags: param2,
                                        down: false,
                                    }]);
                                }
                                RWIN_INPUT_FOCUS_LOST => {
                                    remote_win_injector.release_all();
                                }
                                _ => {}
                            }
                        }
                    }
                    ControlMsg::RemoteWindowResize { width, height }
                        if cfg.device_role() == DeviceRole::Server =>
                    {
                        let info = hosted_window
                            .lock()
                            .unwrap()
                            .as_ref()
                            .map(|h| (h.hwnd, h.vdd_rect));
                        if let Some((hwnd, vr)) = info
                            && resize_window_to_size(hwnd, i32::from(width), i32::from(height), vr)
                        {
                            state.request_keyframe_flag.store(true, Ordering::Release);
                        }
                    }
                    ControlMsg::RemoteWindowClose if cfg.device_role() == DeviceRole::Server => {
                        remote_win_injector.release_all();
                        state.return_window_flag.store(true, Ordering::Release);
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
    remote_win_injector.release_all();
    if let Some(h) = hosted_window.lock().unwrap().take() {
        let _ = restore_window_to_rect(h.hwnd, h.orig_rect);
    }
    *state.hosted_window_title.lock().unwrap() = String::new();
    state.linked.store(false, Ordering::Release);
    state.video_awake.store(false, Ordering::Release);
    state.fps.store(0, Ordering::Relaxed);
    *state.connected_peer_id.lock().unwrap() = None;
    *state.active_codec.lock().unwrap() = "Idle".into();
}

#[derive(Clone, Debug)]
struct HostedWindow {
    hwnd: isize,
    title: String,
    orig_rect: RECT,
    crop_origin: (i32, i32),
    vdd_rect: Option<RECT>,
}

fn clamp_rect_to_primary(r: RECT, primary: RECT) -> RECT {
    let pw = (primary.right - primary.left).max(320);
    let ph = (primary.bottom - primary.top).max(240);
    let w = (r.right - r.left).clamp(240, pw);
    let h = (r.bottom - r.top).clamp(180, ph);
    let max_x = (primary.right - w).max(primary.left);
    let max_y = (primary.bottom - h).max(primary.top);
    let left = r.left.clamp(primary.left, max_x);
    let top = r.top.clamp(primary.top, max_y);
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

struct CropFrameMeta {
    w: u16,
    h: u16,
    origin: (i32, i32),
    rel: (usize, usize),
}

fn crop_bgra_frame(
    src: &[u8],
    src_w: u16,
    src_h: u16,
    win_rect: RECT,
    vdd_rect: RECT,
    dst: &mut Vec<u8>,
) -> Option<CropFrameMeta> {
    let sw = i32::from(src_w);
    let sh = i32::from(src_h);
    if sw < 2 || sh < 2 || src.len() < (sw as usize) * (sh as usize) * 4 {
        return None;
    }
    let rx0 = (win_rect.left - vdd_rect.left).clamp(0, sw - 2);
    let ry0 = (win_rect.top - vdd_rect.top).clamp(0, sh - 2);
    let rx1 = (win_rect.right - vdd_rect.left).clamp(rx0 + 2, sw);
    let ry1 = (win_rect.bottom - vdd_rect.top).clamp(ry0 + 2, sh);
    let cw = (rx1 - rx0) as u16;
    let ch = (ry1 - ry0) as u16;
    let ux0 = rx0 as usize;
    let uy0 = ry0 as usize;
    let src_stride = usize::from(src_w) * 4;
    let row_bytes = usize::from(cw) * 4;
    dst.resize(row_bytes * usize::from(ch), 0);
    for row in 0..usize::from(ch) {
        let s_off = (uy0 + row) * src_stride + ux0 * 4;
        let d_off = row * row_bytes;
        dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
    }
    Some(CropFrameMeta {
        w: cw,
        h: ch,
        origin: (vdd_rect.left + rx0, vdd_rect.top + ry0),
        rel: (ux0, uy0),
    })
}

fn translate_dirty_rects(
    dirty: &[TileRect],
    rel_x: usize,
    rel_y: usize,
    crop_w: u16,
    crop_h: u16,
) -> Vec<TileRect> {
    let cx0 = rel_x as i32;
    let cy0 = rel_y as i32;
    let cx1 = cx0 + i32::from(crop_w);
    let cy1 = cy0 + i32::from(crop_h);
    let mut out = Vec::with_capacity(dirty.len());
    for r in dirty {
        let x0 = i32::from(r.x).max(cx0);
        let y0 = i32::from(r.y).max(cy0);
        let x1 = (i32::from(r.x) + i32::from(r.w)).min(cx1);
        let y1 = (i32::from(r.y) + i32::from(r.h)).min(cy1);
        if x1 > x0 && y1 > y0 {
            out.push(TileRect {
                x: (x0 - cx0) as u16,
                y: (y0 - cy0) as u16,
                w: (x1 - x0) as u16,
                h: (y1 - y0) as u16,
            });
        }
    }
    out
}

fn encode_tile_capped(
    enc: &mut DuckTileEncoder,
    bgra: &[u8],
    w: u16,
    dirty: &[TileRect],
    force_kf: bool,
) -> Option<(VideoCodec, u8, Vec<u8>)> {
    let (mut codec, mut payload) =
        enc.encode_frame(bgra, usize::from(w) * 4, &[], dirty, force_kf, false);
    if force_kf && payload.len() > 200 * 1126 {
        enc.invalidate();
        let (mc, mp) = enc.encode_frame(bgra, usize::from(w) * 4, &[], dirty, true, true);
        if !mp.is_empty() && mp.len() < payload.len() {
            codec = mc;
            payload = mp;
        }
    }
    if payload.is_empty() {
        return None;
    }
    let flags = if force_kf { VIDEO_FLAG_KEYFRAME } else { 0 };
    Some((codec, flags, payload))
}

fn send_ctrl_msg(ctrl_tx: &Mutex<(TcpStream, SessionCipher)>, msg: &ControlMsg) {
    if let Ok(mut g) = ctrl_tx.lock() {
        let (ref mut s, ref mut c) = *g;
        let _ = send_encrypted(s, c, msg);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_host_video_loop(
    state: Arc<SharedTelemetry>,
    stop: Arc<AtomicBool>,
    ctrl_tx: Arc<Mutex<(TcpStream, SessionCipher)>>,
    shared_cap: Arc<ducktape_input::capture::SharedCaptureState>,
    hosted_window: Arc<Mutex<Option<HostedWindow>>>,
    video_cipher: SessionCipher,
    peer_vid_addr: SocketAddr,
    server_rect: RECT,
    mut virtual_rect: Option<RECT>,
    client_h264_hw: bool,
) {
    let Ok(mut sender) = VideoSender::connect(0, peer_vid_addr, video_cipher) else {
        return;
    };
    let mut watcher = SmartSleepWatcher::new(virtual_rect);
    let mut dda: Option<DdaCapturer> = None;
    let mut hybrid: Option<HybridVideoEncoder> = None;
    let mut win_tile_enc: Option<DuckTileEncoder> = None;
    let mut crop_buf: Vec<u8> = Vec::new();
    let mut win_gen: u32 = 1;
    let mut last_win_dims: (u16, u16) = (0, 0);
    let mut last_vdd_probe = Instant::now();

    // Zero-driver fallback window stream state
    let mut fallback_win: Option<WindowFallbackCapturer> = None;
    let mut was_awake = false;
    let mut pending_kf = false;
    let mut fps_count = 0u32;
    let mut fps_timer = Instant::now();

    let return_hosted = |hosted_arc: &Mutex<Option<HostedWindow>>,
                         win_state: &SharedTelemetry,
                         ctrl: &Mutex<(TcpStream, SessionCipher)>,
                         fallback: &mut Option<WindowFallbackCapturer>,
                         awake_flag: &mut bool,
                         last_dims: &mut (u16, u16)| {
        if let Some(h) = hosted_arc.lock().unwrap().take() {
            let _ = restore_window_to_rect(h.hwnd, h.orig_rect);
            log_event(&format!("Returned window to PC: {}", h.title));
        }
        *win_state.hosted_window_title.lock().unwrap() = String::new();
        *fallback = None;
        *last_dims = (0, 0);
        if *awake_flag {
            *awake_flag = false;
            win_state.video_awake.store(false, Ordering::Release);
            win_state.fps.store(0, Ordering::Relaxed);
            *win_state.active_codec.lock().unwrap() = "Idle".into();
            send_ctrl_msg(ctrl, &ControlMsg::DisplaySleep);
        }
    };

    while !stop.load(Ordering::Acquire) {
        let cfg_snap = state.config.lock().unwrap().clone();
        let force_kf = state.request_keyframe_flag.swap(false, Ordering::AcqRel);
        if force_kf {
            pending_kf = true;
        }
        let is_seamless = cfg_snap.display_mode == DisplayMode::SeamlessWindow;
        shared_cap
            .seamless_window_mode
            .store(is_seamless, Ordering::Release);

        if virtual_rect.is_none() && last_vdd_probe.elapsed() >= Duration::from_secs(3) {
            last_vdd_probe = Instant::now();
            let (_, vmon) =
                pick_primary_and_virtual(Some(cfg_snap.preferred_virtual_monitor.as_str()));
            if let Some(m) = vmon {
                log_event(&format!(
                    "Detected newly attached virtual display: {} ({}x{})",
                    m.device_string, m.width, m.height
                ));
                virtual_rect = Some(m.rect);
                watcher.set_virtual_rect(m.rect);
                shared_cap.vdd_left.store(m.rect.left, Ordering::Release);
                shared_cap.vdd_top.store(m.rect.top, Ordering::Release);
                shared_cap.vdd_right.store(m.rect.right, Ordering::Release);
                shared_cap.vdd_bottom.store(m.rect.bottom, Ordering::Release);
                shared_cap.vdd_present.store(true, Ordering::Release);
            }
        }

        let pres = watcher.poll();
        shared_cap
            .dragging_window
            .store(pres.is_dragging, Ordering::Release);

        if is_seamless {
            if state.return_window_flag.swap(false, Ordering::AcqRel) {
                return_hosted(
                    &hosted_window,
                    &state,
                    &ctrl_tx,
                    &mut fallback_win,
                    &mut was_awake,
                    &mut last_win_dims,
                );
                continue;
            }

            if state.teleport_flag.swap(false, Ordering::AcqRel) {
                let fg = find_foreground_app_window();
                let prev = hosted_window.lock().unwrap().take();
                if let Some(p) = prev {
                    let _ = restore_window_to_rect(p.hwnd, p.orig_rect);
                    log_event(&format!("Returned window to PC: {}", p.title));
                    if fg.as_ref().is_none_or(|(h, _, _)| *h == p.hwnd) {
                        *state.hosted_window_title.lock().unwrap() = String::new();
                        fallback_win = None;
                        last_win_dims = (0, 0);
                        if was_awake {
                            was_awake = false;
                            state.video_awake.store(false, Ordering::Release);
                            state.fps.store(0, Ordering::Relaxed);
                            *state.active_codec.lock().unwrap() = "Idle".into();
                            send_ctrl_msg(&ctrl_tx, &ControlMsg::DisplaySleep);
                        }
                        continue;
                    }
                }

                if let Some((hwnd, title, orig_rect)) = fg {
                    let clean_title = if title.is_empty() {
                        "App Window".into()
                    } else {
                        title
                    };
                    if let Some(vr) = virtual_rect {
                        if dda.is_none() {
                            match DdaCapturer::for_monitor_rect(vr) {
                                Ok(cap) => dda = Some(cap),
                                Err(e) => {
                                    log_event(&format!(
                                        "DdaCapturer init failed for seamless window: {e}"
                                    ));
                                }
                            }
                        }
                        if dda.is_some()
                            && let Some(staged) = stage_window_on_virtual(hwnd, vr)
                        {
                            let cw = (staged.right - staged.left)
                                .clamp(240, (vr.right - vr.left).max(240))
                                as u16;
                            let ch = (staged.bottom - staged.top)
                                .clamp(180, (vr.bottom - vr.top).max(180))
                                as u16;
                            *hosted_window.lock().unwrap() = Some(HostedWindow {
                                hwnd,
                                title: clean_title.clone(),
                                orig_rect: clamp_rect_to_primary(orig_rect, server_rect),
                                crop_origin: (staged.left, staged.top),
                                vdd_rect: Some(vr),
                            });
                            *state.hosted_window_title.lock().unwrap() = clean_title.clone();
                            fallback_win = None;
                            win_tile_enc = Some(DuckTileEncoder::new(cw, ch));
                            last_win_dims = (cw, ch);
                            pending_kf = true;
                            was_awake = true;
                            state.video_awake.store(true, Ordering::Release);
                            send_ctrl_msg(
                                &ctrl_tx,
                                &ControlMsg::DisplayWake {
                                    width: cw,
                                    height: ch,
                                    seamless_window: true,
                                    title: clean_title.clone(),
                                },
                            );
                            log_event(&format!(
                                "Hosting seamless window: {clean_title} ({cw}x{ch})"
                            ));
                        }
                    }
                    if hosted_window.lock().unwrap().is_none()
                        && let Ok(cap) = WindowFallbackCapturer::new(hwnd)
                    {
                        let cw = (orig_rect.right - orig_rect.left).clamp(320, 1920) as u16;
                        let ch = (orig_rect.bottom - orig_rect.top).clamp(240, 1080) as u16;
                        *hosted_window.lock().unwrap() = Some(HostedWindow {
                            hwnd,
                            title: clean_title.clone(),
                            orig_rect: clamp_rect_to_primary(orig_rect, server_rect),
                            crop_origin: (orig_rect.left, orig_rect.top),
                            vdd_rect: None,
                        });
                        *state.hosted_window_title.lock().unwrap() = clean_title.clone();
                        fallback_win = Some(cap);
                        win_tile_enc = Some(DuckTileEncoder::new(cw, ch));
                        last_win_dims = (cw, ch);
                        pending_kf = true;
                        was_awake = true;
                        state.video_awake.store(true, Ordering::Release);
                        send_ctrl_msg(
                            &ctrl_tx,
                            &ControlMsg::DisplayWake {
                                width: cw,
                                height: ch,
                                seamless_window: true,
                                title: clean_title.clone(),
                            },
                        );
                        log_event(&format!("Hosting fallback window: {clean_title}"));
                    }
                }
            }

            let active_hwnd = hosted_window
                .lock()
                .unwrap()
                .as_ref()
                .map(|h| (h.hwnd, h.title.clone()));
            let Some((hwnd, h_title)) = active_hwnd else {
                std::thread::sleep(Duration::from_millis(40));
                if fps_timer.elapsed() >= Duration::from_secs(1) {
                    state.fps.store(0, Ordering::Relaxed);
                    fps_count = 0;
                    fps_timer = Instant::now();
                }
                continue;
            };

            if !is_valid_app_window(hwnd) {
                if let Some(h) = hosted_window.lock().unwrap().take() {
                    if restore_hidden_or_minimized_placement(h.hwnd, h.orig_rect) {
                        log_event(&format!(
                            "Hosted window minimized/hidden on PC (placement restored): {}",
                            h.title
                        ));
                    } else {
                        log_event(&format!("Hosted window closed on PC: {}", h.title));
                    }
                }
                *state.hosted_window_title.lock().unwrap() = String::new();
                fallback_win = None;
                last_win_dims = (0, 0);
                was_awake = false;
                state.video_awake.store(false, Ordering::Release);
                state.fps.store(0, Ordering::Relaxed);
                *state.active_codec.lock().unwrap() = "Idle".into();
                send_ctrl_msg(&ctrl_tx, &ControlMsg::DisplaySleep);
                continue;
            }

            if let Some(wcap) = fallback_win.as_mut() {
                if let Ok((w, h, bgra)) = wcap.capture() {
                    let enc = win_tile_enc.get_or_insert_with(|| DuckTileEncoder::new(w, h));
                    let size_changed = last_win_dims != (w, h);
                    if size_changed {
                        enc.resize(w, h);
                        last_win_dims = (w, h);
                        send_ctrl_msg(
                            &ctrl_tx,
                            &ControlMsg::DisplayWake {
                                width: w,
                                height: h,
                                seamless_window: true,
                                title: h_title,
                            },
                        );
                    }
                    let dirty = [TileRect { x: 0, y: 0, w, h }];
                    if let Some((codec, flags, payload)) =
                        encode_tile_capped(enc, &bgra, w, &dirty, pending_kf || size_changed)
                    {
                        win_gen = win_gen.wrapping_add(1);
                        let _ = sender.send_frame(
                            win_gen,
                            codec,
                            flags,
                            w,
                            h,
                            0,
                            0,
                            &payload,
                            cfg_snap.fec_percent,
                        );
                        *state.active_codec.lock().unwrap() = "DuckTile 4:4:4".into();
                        fps_count += 1;
                        pending_kf = false;
                    }
                }
                std::thread::sleep(Duration::from_millis(16));
            } else if let (Some(cap), Some(vr)) = (dda.as_mut(), virtual_rect) {
                let win_bounds = get_window_bounds_raw(hwnd).unwrap_or(vr);
                let out_res = cap.capture_next(16, true);
                let mut send_crop = |src_bgra: &[u8], raw_dirty: &[TileRect], mut force: bool| -> bool {
                    let Some(CropFrameMeta {
                        w: cw,
                        h: ch,
                        origin: crop_orig,
                        rel: (ux0, uy0),
                    }) = crop_bgra_frame(
                        src_bgra,
                        cap.width,
                        cap.height,
                        win_bounds,
                        vr,
                        &mut crop_buf,
                    ) else {
                        return false;
                    };
                    if let Some(h) = hosted_window.lock().unwrap().as_mut() {
                        h.crop_origin = crop_orig;
                    }
                    let enc = win_tile_enc.get_or_insert_with(|| DuckTileEncoder::new(cw, ch));
                    let size_changed = last_win_dims != (cw, ch);
                    if size_changed {
                        enc.resize(cw, ch);
                        last_win_dims = (cw, ch);
                        force = true;
                        send_ctrl_msg(
                            &ctrl_tx,
                            &ControlMsg::DisplayWake {
                                width: cw,
                                height: ch,
                                seamless_window: true,
                                title: h_title.clone(),
                            },
                        );
                    }
                    let local_dirty = if force || raw_dirty.is_empty() {
                        vec![TileRect {
                            x: 0,
                            y: 0,
                            w: cw,
                            h: ch,
                        }]
                    } else {
                        translate_dirty_rects(raw_dirty, ux0, uy0, cw, ch)
                    };
                    if local_dirty.is_empty() && !force {
                        return false;
                    }
                    if let Some((codec, flags, payload)) =
                        encode_tile_capped(enc, &crop_buf, cw, &local_dirty, force)
                    {
                        win_gen = win_gen.wrapping_add(1);
                        let _ = sender.send_frame(
                            win_gen,
                            codec,
                            flags,
                            cw,
                            ch,
                            0,
                            0,
                            &payload,
                            cfg_snap.fec_percent,
                        );
                        *state.active_codec.lock().unwrap() = match codec {
                            VideoCodec::DuckTileLossless => "DuckTile 4:4:4".into(),
                            VideoCodec::DuckTileMotion => "DuckTile Motion".into(),
                            VideoCodec::H264AnnexB => "H.264".into(),
                        };
                        fps_count += 1;
                        return true;
                    }
                    false
                };
                match out_res {
                    Ok(CapturedOutput::Timeout) | Ok(CapturedOutput::CursorOnly { .. }) => {
                        if pending_kf
                            && let Some(bgra) = cap.last_frame_bgra()
                            && send_crop(bgra, &[], true)
                        {
                            pending_kf = false;
                        }
                    }
                    Ok(CapturedOutput::Frame { bgra, dirty, .. }) => {
                        if send_crop(&bgra, &dirty, pending_kf) {
                            pending_kf = false;
                        }
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }

            if fps_timer.elapsed() >= Duration::from_secs(1) {
                state.fps.store(fps_count, Ordering::Relaxed);
                fps_count = 0;
                fps_timer = Instant::now();
            }
            continue;
        }

        // Extended Monitor mode
        if state.teleport_flag.swap(false, Ordering::AcqRel)
            && let Some(vr) = virtual_rect
            && let Some((hwnd, _, _)) = find_foreground_app_window()
        {
            let _ = teleport_window_to_rect(hwnd, vr);
        }

        let mut awake_now = false;
        let mut wake_title = String::new();
        if virtual_rect.is_some() {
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
                            send_ctrl_msg(
                                &ctrl_tx,
                                &ControlMsg::DisplayWake {
                                    width: w,
                                    height: h,
                                    seamless_window: false,
                                    title: wake_title,
                                },
                            );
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
                send_ctrl_msg(&ctrl_tx, &ControlMsg::DisplaySleep);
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
    let Ok((mut viewer, viewer_rx)) = ProjectionViewer::create(mon_rect, flip_safe) else {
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
    let mut was_gen = 0u64;

    while !stop.load(Ordering::Acquire) {
        if state.toggle_display_flag.swap(false, Ordering::AcqRel) {
            peek_native = !peek_native;
        }
        let should_show = wake_flag.load(Ordering::Acquire) && !peek_native;
        let cur_gen = state.display_wake_gen.load(Ordering::Acquire);
        if should_show != was_showing || (should_show && cur_gen != was_gen) {
            was_showing = should_show;
            was_gen = cur_gen;
            if should_show {
                let (w, h, seamless, title) = state.display_wake_meta.lock().unwrap().clone();
                viewer.configure_window(!seamless, w, h, &title);
                viewer.set_visible(true, Some(&title));
                last_frame_at = Instant::now();
            } else {
                viewer.set_visible(false, None);
            }
        }
        viewer.pump_messages();

        while let Ok(ev) = viewer_rx.try_recv() {
            match ev {
                ViewerEvent::Input {
                    kind,
                    x,
                    y,
                    param1,
                    param2,
                } => {
                    send_ctrl_msg(
                        &ctrl_tx,
                        &ControlMsg::RemoteWindowInput {
                            kind,
                            x,
                            y,
                            param1,
                            param2,
                        },
                    );
                }
                ViewerEvent::Resized { width, height } => {
                    send_ctrl_msg(
                        &ctrl_tx,
                        &ControlMsg::RemoteWindowResize { width, height },
                    );
                }
                ViewerEvent::Closed => {
                    wake_flag.store(false, Ordering::Release);
                    state.video_awake.store(false, Ordering::Release);
                    was_showing = false;
                    was_gen = state.display_wake_gen.load(Ordering::Acquire);
                    send_ctrl_msg(&ctrl_tx, &ControlMsg::RemoteWindowClose);
                }
            }
        }

        let frame_opt = {
            let (lock, cv) = &*latest_slot;
            let mut g = lock.lock().unwrap();
            if g.is_none() {
                let (ng, _) = cv.wait_timeout(g, Duration::from_millis(25)).unwrap();
                g = ng;
            }
            g.take()
        };

        if let Some(frame) = frame_opt {
            let draw_cursor = !state.display_wake_meta.lock().unwrap().2;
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
                            draw_cursor,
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
                            draw_cursor,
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
            send_ctrl_msg(&ctrl_tx, &ControlMsg::RequestKeyframe);
        }

        if fps_timer.elapsed() >= Duration::from_secs(1) {
            state.fps.store(fps_count, Ordering::Relaxed);
            fps_count = 0;
            fps_timer = Instant::now();
        }
    }
    viewer.set_visible(false, None);
}
