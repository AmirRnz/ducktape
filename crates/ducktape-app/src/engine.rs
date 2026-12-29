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
use ducktape_net::socket_opts::{
    BoostThreadGuard, boost_process_priority, opt_out_win11_timer_throttling, tune_tcp_stream,
};
use ducktape_net::video_transport::{
    DecodedVideoFrame, VideoSender, run_video_receiver_with_drops,
};
use ducktape_protocol::{
    ControlMsg, DeviceRole, RWIN_INPUT_BTN_DOWN, RWIN_INPUT_BTN_UP, RWIN_INPUT_FOCUS_LOST,
    RWIN_INPUT_HWHEEL, RWIN_INPUT_KEY_DOWN, RWIN_INPUT_KEY_UP, RWIN_INPUT_MOVE, RWIN_INPUT_WHEEL,
    VIDEO_FLAG_KEYFRAME, VideoCodec,
};
use ducktape_video::CodecPreference;
use ducktape_video::display::{
    VirtualDisplayStatus, attach_virtual_display, detach_virtual_display, primary_monitor,
    secondary_parking_monitor, virtual_display_status,
};
use ducktape_video::ducktile::{DuckTileDecoder, DuckTileEncoder, TileRect};
use ducktape_video::mf_h264::{MfH264Decoder, probe_gpu_capabilities};
use ducktape_video::renderer::{ProjectionViewer, ViewerEvent};
use ducktape_video::watcher::{
    SavedWindowPlacement, WindowDragWatcher, activate_window_for_input,
    evacuate_unshared_windows_from_monitor, find_foreground_app_window, get_foreground_app_hwnd,
    get_window_bounds_raw, get_window_text_raw, is_rect_mostly_in, is_window_alive_and_visible,
    is_window_foreground_or_owned, is_window_minimized, park_window_on_monitor,
    resize_window_to_size, restore_cursor_pos, restore_parked_window, save_cursor_pos,
};
use ducktape_video::window_capture::{WindowCaptureTick, WindowCapturer};
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::core::PCWSTR;

#[derive(Clone)]
struct SignalEvent(Arc<SignalEventInner>);

struct SignalEventInner(HANDLE);

unsafe impl Send for SignalEventInner {}
unsafe impl Sync for SignalEventInner {}

impl Drop for SignalEventInner {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

impl SignalEvent {
    fn new() -> Option<Self> {
        let h = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.ok()?;
        if h.is_invalid() {
            return None;
        }
        Some(Self(Arc::new(SignalEventInner(h))))
    }

    fn handle(&self) -> HANDLE {
        self.0.0
    }

    fn notify(&self) {
        unsafe {
            let _ = SetEvent(self.0.0);
        }
    }
}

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
    pub park_on_secondary_display: AtomicBool,
    pub fence_parking_cursor: AtomicBool,
    pub keep_window_in_background: AtomicBool,
    pub shared_window_parked: AtomicBool,
    pub returned_to_local_flag: AtomicBool,
    pub rescue_vdd_flag: AtomicBool,
    pub vdd_attached_by_ducktape: AtomicBool,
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
    pub display_wake_meta: Mutex<(u16, u16, String)>,
    pub display_wake_gen: AtomicU64,
    pub discovered_peers: Mutex<Vec<OnlinePeerInfo>>,
    pub reload_flag: AtomicBool,
    pub wake_discovery_flag: AtomicBool,
    pub share_active_flag: AtomicBool,
    pub share_target_hwnd: Mutex<Option<isize>>,
    pub stop_share_flag: AtomicBool,
    pub shared_window_title: Mutex<String>,
    pub force_release_flag: AtomicBool,
    pub stop_flag: AtomicBool,
    pub config: Mutex<AppConfig>,
}

impl SharedTelemetry {
    pub fn new(cfg: AppConfig) -> Arc<Self> {
        let game = cfg.game_mode_rel;
        let park_sec = cfg.park_on_secondary_display;
        let fence_cur = cfg.fence_parking_cursor;
        let bg_win = cfg.keep_window_in_background;
        Arc::new(Self {
            linked: AtomicBool::new(false),
            video_awake: AtomicBool::new(false),
            game_mode: AtomicBool::new(game),
            park_on_secondary_display: AtomicBool::new(park_sec),
            fence_parking_cursor: AtomicBool::new(fence_cur),
            keep_window_in_background: AtomicBool::new(bg_win),
            shared_window_parked: AtomicBool::new(false),
            returned_to_local_flag: AtomicBool::new(false),
            rescue_vdd_flag: AtomicBool::new(false),
            vdd_attached_by_ducktape: AtomicBool::new(false),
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
            display_wake_meta: Mutex::new((800, 600, "Shared Window".into())),
            display_wake_gen: AtomicU64::new(0),
            discovered_peers: Mutex::new(Vec::new()),
            reload_flag: AtomicBool::new(false),
            wake_discovery_flag: AtomicBool::new(false),
            share_active_flag: AtomicBool::new(false),
            share_target_hwnd: Mutex::new(None),
            stop_share_flag: AtomicBool::new(false),
            shared_window_title: Mutex::new(String::new()),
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
    let primary = primary_monitor();
    let (w, h) = primary
        .map(|m| (m.width.max(640), m.height.max(480)))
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

/// Evacuate any stranded windows from an active virtual display back to the primary monitor
/// and detach the virtual display so Windows stays in clean single-monitor mode when idle.
pub fn cleanup_idle_virtual_display(state: &SharedTelemetry, reason: &str) {
    let is_server = state
        .config
        .lock()
        .map(|c| c.device_role() == DeviceRole::Server)
        .unwrap_or(false);
    if !is_server {
        return;
    }
    if let Some(sec) = secondary_parking_monitor()
        && sec.is_virtual
    {
        if let Some(pm) = primary_monitor() {
            let rescued = evacuate_unshared_windows_from_monitor(None, sec.rect, pm.work_rect);
            if rescued > 0 {
                log_event(&format!(
                    "Virtual Display Guardian rescued {rescued} window(s) to primary monitor ({reason})"
                ));
            }
        }
        match detach_virtual_display() {
            Ok(true) => {
                log_event(&format!("Detached on-demand virtual display ({reason})"));
            }
            Ok(false) => {}
            Err(e) => {
                log_event(&format!("Virtual display detach skipped ({reason}): {e}"));
            }
        }
    }
    state
        .vdd_attached_by_ducktape
        .store(false, Ordering::Release);
}

pub fn run_daemon_engine(state: Arc<SharedTelemetry>) {
    opt_out_win11_timer_throttling();
    boost_process_priority();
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
    cleanup_idle_virtual_display(&state, "startup");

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
            if state.rescue_vdd_flag.swap(false, Ordering::AcqRel) {
                cleanup_idle_virtual_display(&state, "display event while idle");
            }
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
    cleanup_idle_virtual_display(&state, "shutdown");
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
    state.rtt_us.store(0, Ordering::Relaxed);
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
    let mut shared_cap_opt: Option<Arc<ducktape_input::capture::SharedCaptureState>> = None;
    let mut _wifi_guard = None;
    let mut viewer_wake_flag: Option<Arc<AtomicBool>> = None;
    let mut viewer_wake_event: Option<SignalEvent> = None;
    let shared_window: Arc<Mutex<Option<SharedWindow>>> = Arc::new(Mutex::new(None));
    let primary_mon = primary_monitor();

    if cfg.device_role() == DeviceRole::Server {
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
        };

        let (prod, cons) = rtrb::RingBuffer::<CapturedInputEvent>::new(4096);
        let state_sig = Arc::clone(&state);
        let (cap_handle, cap_thread) = spawn_capture_thread(layout, prod, move |sig| match sig {
            CaptureActionSignal::ShareActiveWindow => {
                state_sig.share_active_flag.store(true, Ordering::Release);
            }
            CaptureActionSignal::ReturnedToLocal => {
                state_sig
                    .returned_to_local_flag
                    .store(true, Ordering::Release);
            }
        });
        let shared_cap = Arc::clone(&cap_handle.shared);
        if state.fence_parking_cursor.load(Ordering::Relaxed)
            && let Some(sec) = secondary_parking_monitor()
        {
            shared_cap.set_parking_fence(Some(sec.rect));
        }
        shared_cap_opt = Some(Arc::clone(&shared_cap));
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
        let vid_shared = Arc::clone(&shared_window);
        let peer_vid_addr = SocketAddr::new(IpAddr::V4(peer_ip), peer.video_port);
        let vid_thread = std::thread::Builder::new()
            .name("ducktape-vid-tx".into())
            .spawn(move || {
                run_host_video_loop(
                    vid_state,
                    vid_stop,
                    vid_ctrl,
                    shared_cap,
                    vid_shared,
                    video_cipher,
                    peer_vid_addr,
                );
            })
            .unwrap();
        worker_threads.push(vid_thread);
    } else {
        // Client role
        if cfg.wifi_shield {
            _wifi_guard = WifiLatencyGuard::acquire();
            if let Some(ref wg) = _wifi_guard {
                log_event(&format!("Wi-Fi Latency Guard active: {}", wg.active_summary()));
            } else {
                log_event("Wi-Fi Latency Guard unavailable or no Wi-Fi interface active");
            }
        }
        let (tx_inj, rx_inj) = std::sync::mpsc::channel::<Vec<InjectCommand>>();
        let inj_stop = Arc::clone(&session_stop);
        let inj_thread = std::thread::Builder::new()
            .name("ducktape-inject".into())
            .spawn(move || {
                let _boost = BoostThreadGuard::new("Games", true);
                let mut injector = InputInjector::new();
                let mut coalesced = Vec::with_capacity(32);
                while !inj_stop.load(Ordering::Acquire) {
                    match rx_inj.recv_timeout(Duration::from_millis(200)) {
                        Ok(first) => {
                            coalesced.clear();
                            let mut push_coalesced = |cmd: InjectCommand| {
                                if matches!(cmd, InjectCommand::MoveAbs { .. })
                                    && matches!(
                                        coalesced.last(),
                                        Some(InjectCommand::MoveAbs { .. })
                                    )
                                {
                                    *coalesced.last_mut().unwrap() = cmd;
                                } else {
                                    coalesced.push(cmd);
                                }
                            };
                            for cmd in first {
                                push_coalesced(cmd);
                            }
                            while let Ok(more) = rx_inj.try_recv() {
                                for cmd in more {
                                    push_coalesced(cmd);
                                }
                            }
                            let _ = injector.execute_batch(&coalesced);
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

        let latest_slot: Arc<Mutex<Option<DecodedVideoFrame>>> = Arc::new(Mutex::new(None));
        let wake_event = SignalEvent::new();
        viewer_wake_event = wake_event.clone();
        let slot_rx = Arc::clone(&latest_slot);
        let slot_ev = wake_event.clone();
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
                        if let Ok(mut g) = slot_rx.lock() {
                            *g = Some(frame);
                        }
                        if let Some(ev) = &slot_ev {
                            ev.notify();
                        }
                    },
                );
            })
            .unwrap();
        worker_threads.push(v_rx_thread);

        let wake_flag = Arc::new(AtomicBool::new(false));
        viewer_wake_flag = Some(Arc::clone(&wake_flag));
        let mon_rect = primary_mon
            .as_ref()
            .map(|m| m.rect)
            .unwrap_or(RECT {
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
                    wake_event,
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
    let mut saved_pc_fg_hwnd: Option<isize> = None;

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
        if state.returned_to_local_flag.swap(false, Ordering::AcqRel)
            && let Some(prev_fg) = saved_pc_fg_hwnd.take()
        {
            let parked_hwnd = shared_window
                .lock()
                .unwrap()
                .as_ref()
                .filter(|s| s.parked)
                .map(|s| s.hwnd);
            if let Some(sh) = parked_hwnd
                && prev_fg != sh
                && is_window_foreground_or_owned(sh)
                && is_window_alive_and_visible(prev_fg)
                && !is_window_minimized(prev_fg)
            {
                let _ = activate_window_for_input(prev_fg, None);
            }
        }
        if last_ping.elapsed() >= Duration::from_secs(1) {
            last_ping = Instant::now();
            if let Ok(mut g) = ctrl_tx.lock() {
                let (ref mut s, ref mut c) = *g;
                if send_encrypted(s, c, &ControlMsg::Ping { ts_us: now_us() }).is_err() {
                    end_reason = "control ping write error";
                    break;
                }
                if cfg.device_role() == DeviceRole::Server {
                    let _ = send_encrypted(
                        s,
                        c,
                        &ControlMsg::StatsFeedback {
                            rtt_us: state.rtt_us.load(Ordering::Relaxed),
                            loss_ppm: 0,
                            fec_recovered: 0,
                            decode_us: 0,
                            fps: state.fps.load(Ordering::Relaxed) as u16,
                            prefer_codec: 0,
                        },
                    );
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
                        if state.rtt_us.load(Ordering::Relaxed) == 0 && rtt < 2_000_000 {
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
                        title,
                        ..
                    } => {
                        *state.display_wake_meta.lock().unwrap() = (width, height, title);
                        state.display_wake_gen.fetch_add(1, Ordering::AcqRel);
                        state.video_awake.store(true, Ordering::Release);
                        if let Some(wf) = &viewer_wake_flag {
                            wf.store(true, Ordering::Release);
                        }
                        if let Some(ev) = &viewer_wake_event {
                            ev.notify();
                        }
                    }
                    ControlMsg::DisplaySleep => {
                        state.video_awake.store(false, Ordering::Release);
                        if let Some(wf) = &viewer_wake_flag {
                            wf.store(false, Ordering::Release);
                        }
                        if let Some(ev) = &viewer_wake_event {
                            ev.notify();
                        }
                    }
                    ControlMsg::RequestKeyframe => {
                        state.request_keyframe_flag.store(true, Ordering::Release);
                    }
                    ControlMsg::StatsFeedback { rtt_us, fps, .. } => {
                        if rtt_us > 0 {
                            state.rtt_us.store(rtt_us, Ordering::Relaxed);
                        }
                        if cfg.device_role() == DeviceRole::Server {
                            state.fps.store(u32::from(fps), Ordering::Relaxed);
                        }
                    }
                    ControlMsg::RemoteWindowInput {
                        kind,
                        x,
                        y,
                        param1,
                        param2,
                    } if cfg.device_role() == DeviceRole::Server => {
                        let target = shared_window.lock().unwrap().as_ref().and_then(|s| {
                            is_window_alive_and_visible(s.hwnd).then(|| {
                                let (ox, oy) = get_window_bounds_raw(s.hwnd)
                                    .map(|r| (r.left, r.top))
                                    .unwrap_or(s.origin);
                                (s.hwnd, ox, oy, s.parked, s.work_rect)
                            })
                        });
                        if let Some((hwnd, ox, oy, parked, park_work)) = target {
                            // Always use native OS SendInput so 100% of apps (Discord, UWP Calculator,
                            // browsers, right-click menus, drag-and-drop) respond reliably. When the
                            // window is parked on the on-demand virtual display, it stays completely
                            // off the primary PC monitor while receiving full native input.
                            let is_remote_captured = shared_cap_opt
                                .as_ref()
                                .is_some_and(|c| c.capturing.load(Ordering::Relaxed));
                            let mut remember_pc_fg = || {
                                if parked
                                    && !is_window_foreground_or_owned(hwnd)
                                    && let Some(fg) = get_foreground_app_hwnd()
                                    && fg != hwnd
                                    && get_window_bounds_raw(fg)
                                        .is_some_and(|r| !is_rect_mostly_in(r, park_work))
                                {
                                    saved_pc_fg_hwnd = Some(fg);
                                }
                            };

                            let sx = ox + x;
                            let sy = oy + y;
                            match kind {
                                RWIN_INPUT_MOVE => {
                                    let allow_move = if parked {
                                        is_remote_captured || remote_win_injector.has_held_buttons()
                                    } else {
                                        remote_win_injector.has_held_buttons()
                                            || is_window_foreground_or_owned(hwnd)
                                    };
                                    if allow_move {
                                        remote_win_injector
                                            .execute_batch(&[InjectCommand::MoveAbs { x: sx, y: sy }]);
                                    }
                                }
                                RWIN_INPUT_BTN_DOWN => {
                                    let saved_cur = if parked && !is_remote_captured {
                                        save_cursor_pos()
                                    } else {
                                        None
                                    };
                                    remember_pc_fg();
                                    let mut inj_x = sx;
                                    let mut inj_y = sy;
                                    if activate_window_for_input(hwnd, Some((sx, sy)))
                                        && let Some(r) = get_window_bounds_raw(hwnd)
                                    {
                                        inj_x = r.left + x;
                                        inj_y = r.top + y;
                                    }
                                    remote_win_injector.execute_batch(&[
                                        InjectCommand::MoveAbs { x: inj_x, y: inj_y },
                                        InjectCommand::MouseButton {
                                            button: param1 as u8,
                                            down: true,
                                            x: inj_x,
                                            y: inj_y,
                                            abs: true,
                                        },
                                    ]);
                                    if let Some(pos) = saved_cur
                                        && !remote_win_injector.has_held_buttons()
                                    {
                                        restore_cursor_pos(pos);
                                    }
                                }
                                RWIN_INPUT_BTN_UP => {
                                    let saved_cur = if parked && !is_remote_captured {
                                        save_cursor_pos()
                                    } else {
                                        None
                                    };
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
                                    if let Some(pos) = saved_cur {
                                        restore_cursor_pos(pos);
                                    }
                                }
                                RWIN_INPUT_WHEEL | RWIN_INPUT_HWHEEL => {
                                    let saved_cur = if parked && !is_remote_captured {
                                        save_cursor_pos()
                                    } else {
                                        None
                                    };
                                    remember_pc_fg();
                                    let mut inj_x = sx;
                                    let mut inj_y = sy;
                                    if !is_window_foreground_or_owned(hwnd)
                                        && activate_window_for_input(hwnd, Some((sx, sy)))
                                        && let Some(r) = get_window_bounds_raw(hwnd)
                                    {
                                        inj_x = r.left + x;
                                        inj_y = r.top + y;
                                    }
                                    remote_win_injector.execute_batch(&[
                                        InjectCommand::MoveAbs { x: inj_x, y: inj_y },
                                        InjectCommand::Wheel {
                                            delta: param1 as i16,
                                            horizontal: kind == RWIN_INPUT_HWHEEL,
                                        },
                                    ]);
                                    if let Some(pos) = saved_cur {
                                        restore_cursor_pos(pos);
                                    }
                                }
                                RWIN_INPUT_KEY_DOWN => {
                                    remember_pc_fg();
                                    if !is_window_foreground_or_owned(hwnd) {
                                        let _ = activate_window_for_input(hwnd, None);
                                    }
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
                        let target_opt = shared_window
                            .lock()
                            .unwrap()
                            .as_ref()
                            .map(|s| (s.hwnd, s.work_rect));
                        if let Some((hwnd, work_rect)) = target_opt
                            && resize_window_to_size(
                                hwnd,
                                i32::from(width),
                                i32::from(height),
                                work_rect,
                            )
                        {
                            state.request_keyframe_flag.store(true, Ordering::Release);
                        }
                    }
                    ControlMsg::RemoteWindowClose if cfg.device_role() == DeviceRole::Server => {
                        remote_win_injector.release_all();
                        state.stop_share_flag.store(true, Ordering::Release);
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
    if let Some(ev) = &viewer_wake_event {
        ev.notify();
    }
    if let Some(sc) = &shared_cap_opt {
        sc.set_parking_fence(None);
    }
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
    if let Some(prev) = shared_window.lock().unwrap().take()
        && let Some(saved) = prev.saved_placement
    {
        restore_parked_window(&saved);
        std::thread::sleep(Duration::from_millis(60));
    }
    cleanup_idle_virtual_display(&state, "session ended");
    state.shared_window_parked.store(false, Ordering::Release);
    *state.shared_window_title.lock().unwrap() = String::new();
    state.linked.store(false, Ordering::Release);
    state.video_awake.store(false, Ordering::Release);
    state.rtt_us.store(0, Ordering::Relaxed);
    state.fps.store(0, Ordering::Relaxed);
    *state.connected_peer_id.lock().unwrap() = None;
    *state.active_codec.lock().unwrap() = "Idle".into();
}

const MAX_SAFE_VIDEO_FRAME_BYTES: usize = 160 * 1126;

#[derive(Clone, Debug)]
struct SharedWindow {
    hwnd: isize,
    title: String,
    origin: (i32, i32),
    work_rect: RECT,
    parked: bool,
    saved_placement: Option<SavedWindowPlacement>,
}

fn encode_window_update(
    enc: &mut DuckTileEncoder,
    bgra: &[u8],
    w: u16,
    dirty: &[TileRect],
    force_kf: bool,
    allow_motion: bool,
) -> Option<(VideoCodec, u8, Vec<u8>)> {
    let stride = usize::from(w) * 4;
    if force_kf || !enc.has_keyframe() {
        let (codec, payload) =
            enc.encode_keyframe_capped(bgra, stride, MAX_SAFE_VIDEO_FRAME_BYTES);
        if payload.is_empty() {
            return None;
        }
        return Some((codec, VIDEO_FLAG_KEYFRAME, payload));
    }
    if allow_motion {
        let (codec, payload) = enc.encode_frame(bgra, stride, &[], dirty, false, true);
        if !payload.is_empty() && payload.len() <= MAX_SAFE_VIDEO_FRAME_BYTES {
            return Some((codec, 0, payload));
        }
        let (kc, kp) = enc.encode_keyframe_capped(bgra, stride, MAX_SAFE_VIDEO_FRAME_BYTES);
        if !kp.is_empty() {
            return Some((kc, VIDEO_FLAG_KEYFRAME, kp));
        }
        return None;
    }
    let (codec, payload) = enc.encode_frame(bgra, stride, &[], dirty, false, false);
    if !payload.is_empty() && payload.len() <= MAX_SAFE_VIDEO_FRAME_BYTES {
        return Some((codec, 0, payload));
    }
    let (kc, kp) = enc.encode_keyframe_capped(bgra, stride, MAX_SAFE_VIDEO_FRAME_BYTES);
    if !kp.is_empty() {
        return Some((kc, VIDEO_FLAG_KEYFRAME, kp));
    }
    None
}

fn send_ctrl_msg(ctrl_tx: &Mutex<(TcpStream, SessionCipher)>, msg: &ControlMsg) {
    if let Ok(mut g) = ctrl_tx.lock() {
        let (ref mut s, ref mut c) = *g;
        let _ = send_encrypted(s, c, msg);
    }
}

fn run_host_video_loop(
    state: Arc<SharedTelemetry>,
    stop: Arc<AtomicBool>,
    ctrl_tx: Arc<Mutex<(TcpStream, SessionCipher)>>,
    shared_cap: Arc<ducktape_input::capture::SharedCaptureState>,
    shared_window: Arc<Mutex<Option<SharedWindow>>>,
    video_cipher: SessionCipher,
    peer_vid_addr: SocketAddr,
) {
    let Ok(mut sender) = VideoSender::connect(0, peer_vid_addr, video_cipher) else {
        return;
    };
    let mut watcher = WindowDragWatcher::new();
    let mut capturer: Option<WindowCapturer> = None;
    let mut tile_enc: Option<DuckTileEncoder> = None;
    let mut last_bgra: Vec<u8> = Vec::new();
    let mut win_gen: u32 = 1;
    let mut last_dims: (u16, u16) = (0, 0);
    let mut was_awake = false;
    let mut pending_kf = false;
    let mut refine_band: Option<(u8, Instant)> = None;
    let mut shared_started_at = Instant::now() - Duration::from_secs(1);
    let mut last_guard_tick = Instant::now() - Duration::from_secs(5);
    let mut fps_count = 0u32;
    let mut fps_timer = Instant::now();

    let stop_sharing = |win_arc: &Mutex<Option<SharedWindow>>,
                        win_state: &SharedTelemetry,
                        cap_state: &ducktape_input::capture::SharedCaptureState,
                        ctrl: &Mutex<(TcpStream, SessionCipher)>,
                        cap: &mut Option<WindowCapturer>,
                        enc: &mut Option<DuckTileEncoder>,
                        prev_buf: &mut Vec<u8>,
                        awake_flag: &mut bool,
                        dims: &mut (u16, u16),
                        ref_band: &mut Option<(u8, Instant)>,
                        reason: Option<&str>| {
        let mut had_parked = false;
        if let Some(s) = win_arc.lock().unwrap().take() {
            had_parked = s.parked;
            if let Some(saved) = s.saved_placement {
                restore_parked_window(&saved);
            }
            if let Some(why) = reason {
                log_event(&format!("{why}: {}", s.title));
            }
        }
        win_state.shared_window_parked.store(false, Ordering::Release);
        *win_state.shared_window_title.lock().unwrap() = String::new();
        *cap = None;
        *enc = None;
        prev_buf.clear();
        *dims = (0, 0);
        *ref_band = None;
        if *awake_flag {
            *awake_flag = false;
            win_state.video_awake.store(false, Ordering::Release);
            win_state.fps.store(0, Ordering::Relaxed);
            *win_state.active_codec.lock().unwrap() = "Idle".into();
            send_ctrl_msg(ctrl, &ControlMsg::DisplaySleep);
        }
        if had_parked || win_state.vdd_attached_by_ducktape.load(Ordering::Acquire) {
            cap_state.set_parking_fence(None);
            std::thread::sleep(Duration::from_millis(60));
            cleanup_idle_virtual_display(win_state, "sharing stopped");
        }
    };

    while !stop.load(Ordering::Acquire) {
        let rescue_now = state.rescue_vdd_flag.swap(false, Ordering::AcqRel);
        if rescue_now || last_guard_tick.elapsed() >= Duration::from_millis(500) {
            last_guard_tick = Instant::now();
            let pm_opt = primary_monitor();
            if let Some(pm) = &pm_opt {
                shared_cap.set_primary_rect(pm.rect);
            }
            if let Some(sec) = secondary_parking_monitor() {
                if state.fence_parking_cursor.load(Ordering::Relaxed) {
                    shared_cap.set_parking_fence(Some(sec.rect));
                } else {
                    shared_cap.set_parking_fence(None);
                }
                if sec.is_virtual {
                    let active_hwnd = shared_window.lock().unwrap().as_ref().map(|s| s.hwnd);
                    if let Some(sh) = active_hwnd {
                        if let Some(pm) = &pm_opt {
                            let rescued = evacuate_unshared_windows_from_monitor(
                                Some(sh),
                                sec.rect,
                                pm.work_rect,
                            );
                            if rescued > 0 {
                                log_event(&format!(
                                    "Virtual Display Guardian rescued {rescued} unshared window(s) back to primary monitor"
                                ));
                            }
                        }
                    } else {
                        shared_cap.set_parking_fence(None);
                        cleanup_idle_virtual_display(
                            &state,
                            if rescue_now {
                                "display wake guardian"
                            } else {
                                "idle guardian"
                            },
                        );
                    }
                }
            } else {
                shared_cap.set_parking_fence(None);
            }
        }
        let cfg_snap = state.config.lock().unwrap().clone();
        if state.request_keyframe_flag.swap(false, Ordering::AcqRel) {
            pending_kf = true;
        }
        shared_cap
            .dragging_window
            .store(watcher.poll_is_dragging(), Ordering::Release);

        if state.stop_share_flag.swap(false, Ordering::AcqRel) {
            stop_sharing(
                &shared_window,
                &state,
                &shared_cap,
                &ctrl_tx,
                &mut capturer,
                &mut tile_enc,
                &mut last_bgra,
                &mut was_awake,
                &mut last_dims,
                &mut refine_band,
                Some("Stopped sharing window"),
            );
            continue;
        }

        let explicit_hwnd = state.share_target_hwnd.lock().unwrap().take();
        let toggle_active = state.share_active_flag.swap(false, Ordering::AcqRel);

        let requested = if let Some(hwnd) = explicit_hwnd {
            if is_window_alive_and_visible(hwnd) {
                Some((hwnd, get_window_text_raw(hwnd), false))
            } else {
                None
            }
        } else if toggle_active {
            find_foreground_app_window().map(|(h, t, _)| (h, t, true))
        } else {
            None
        };

        if let Some((hwnd, raw_title, toggle_if_same)) = requested {
            let cur_hwnd = shared_window.lock().unwrap().as_ref().map(|s| s.hwnd);
            if toggle_if_same && cur_hwnd == Some(hwnd) {
                if shared_started_at.elapsed() >= Duration::from_millis(350) {
                    stop_sharing(
                        &shared_window,
                        &state,
                        &shared_cap,
                        &ctrl_tx,
                        &mut capturer,
                        &mut tile_enc,
                        &mut last_bgra,
                        &mut was_awake,
                        &mut last_dims,
                        &mut refine_band,
                        Some("Stopped sharing window"),
                    );
                }
                continue;
            }

            let clean_title = if raw_title.is_empty() {
                "Shared Window".into()
            } else {
                raw_title
            };

            // Return any previously parked window before switching to a new shared window,
            // while preserving original Monitor-1 placement if re-sharing the same parked window.
            let mut existing_saved: Option<SavedWindowPlacement> = None;
            if let Some(prev) = shared_window.lock().unwrap().take() {
                if prev.hwnd == hwnd {
                    existing_saved = prev.saved_placement;
                } else if let Some(saved) = prev.saved_placement {
                    restore_parked_window(&saved);
                }
            }

            let primary_work = primary_monitor()
                .map(|m| m.work_rect)
                .unwrap_or(RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1040,
                });

            // On-demand virtual display attach: if no secondary display is currently active
            // but an installed virtual display driver is in standby, attach it in ~30 ms!
            let parking_mon = if state.park_on_secondary_display.load(Ordering::Relaxed) {
                if let Some(sec) = secondary_parking_monitor() {
                    Some(sec)
                } else if matches!(
                    virtual_display_status(),
                    VirtualDisplayStatus::StandbyInstalled
                ) {
                    match attach_virtual_display() {
                        Ok(vmon) => {
                            state
                                .vdd_attached_by_ducktape
                                .store(true, Ordering::Release);
                            log_event(&format!(
                                "Attached on-demand virtual display ({}x{})",
                                vmon.width, vmon.height
                            ));
                            Some(vmon)
                        }
                        Err(e) => {
                            log_event(&format!("On-demand virtual display attach failed: {e}"));
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            };

            let (parked, work_rect, saved_placement, mode_tag) = if let Some(sec) = parking_mon {
                if state.fence_parking_cursor.load(Ordering::Relaxed) {
                    shared_cap.set_parking_fence(Some(sec.rect));
                }
                let new_saved = park_window_on_monitor(hwnd, sec.work_rect);
                let saved = existing_saved.filter(|s| s.was_moved).or(new_saved);
                let tag = if sec.is_virtual {
                    "Parked / Virtual Display"
                } else {
                    "Parked / 2nd Display"
                };
                (true, sec.work_rect, saved, tag)
            } else {
                if let Some(saved) = existing_saved {
                    restore_parked_window(&saved);
                }
                (false, primary_work, None, "Primary Display")
            };

            match WindowCapturer::new(hwnd) {
                Ok(cap) => {
                    let backend = cap.backend_name();
                    let bounds = get_window_bounds_raw(hwnd).unwrap_or(RECT {
                        left: work_rect.left,
                        top: work_rect.top,
                        right: work_rect.left + 800,
                        bottom: work_rect.top + 600,
                    });
                    let init_w = (bounds.right - bounds.left).clamp(240, 3840) as u16;
                    let init_h = (bounds.bottom - bounds.top).clamp(180, 2160) as u16;
                    *shared_window.lock().unwrap() = Some(SharedWindow {
                        hwnd,
                        title: clean_title.clone(),
                        origin: (bounds.left, bounds.top),
                        work_rect,
                        parked,
                        saved_placement,
                    });
                    state.shared_window_parked.store(parked, Ordering::Release);
                    *state.shared_window_title.lock().unwrap() = clean_title.clone();
                    capturer = Some(cap);
                    tile_enc = Some(DuckTileEncoder::new(init_w, init_h));
                    last_bgra.clear();
                    last_dims = (init_w, init_h);
                    pending_kf = true;
                    refine_band = None;
                    shared_started_at = Instant::now();
                    was_awake = true;
                    state.video_awake.store(true, Ordering::Release);
                    send_ctrl_msg(
                        &ctrl_tx,
                        &ControlMsg::DisplayWake {
                            width: init_w,
                            height: init_h,
                            seamless_window: true,
                            title: clean_title.clone(),
                        },
                    );
                    log_event(&format!(
                        "Sharing window ({backend} | {mode_tag}): {clean_title} ({init_w}x{init_h})"
                    ));
                }
                Err(e) => {
                    if let Some(saved) = saved_placement {
                        restore_parked_window(&saved);
                    }
                    shared_cap.set_parking_fence(None);
                    cleanup_idle_virtual_display(&state, "capture init failed");
                    state.shared_window_parked.store(false, Ordering::Release);
                    log_event(&format!("Window capture init failed for {clean_title}: {e}"));
                }
            }
        }

        let active_info = shared_window
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| (s.hwnd, s.title.clone()));
        let Some((hwnd, s_title)) = active_info else {
            std::thread::sleep(Duration::from_millis(25));
            if fps_timer.elapsed() >= Duration::from_secs(1) {
                state.fps.store(0, Ordering::Relaxed);
                fps_count = 0;
                fps_timer = Instant::now();
            }
            continue;
        };

        if !is_window_alive_and_visible(hwnd) {
            stop_sharing(
                &shared_window,
                &state,
                &shared_cap,
                &ctrl_tx,
                &mut capturer,
                &mut tile_enc,
                &mut last_bgra,
                &mut was_awake,
                &mut last_dims,
                &mut refine_band,
                Some("Shared window closed on PC"),
            );
            continue;
        }

        let Some(cap) = capturer.as_mut() else {
            std::thread::sleep(Duration::from_millis(16));
            continue;
        };

        match cap.capture_latest() {
            Ok(WindowCaptureTick::Frame(frame)) => {
                if let Some(s) = shared_window.lock().unwrap().as_mut() {
                    s.origin = (frame.origin_x, frame.origin_y);
                }
                let cw = frame.width;
                let ch = frame.height;
                let enc = tile_enc.get_or_insert_with(|| DuckTileEncoder::new(cw, ch));
                let size_changed = last_dims != (cw, ch);
                if size_changed {
                    enc.resize(cw, ch);
                    last_dims = (cw, ch);
                    pending_kf = true;
                    send_ctrl_msg(
                        &ctrl_tx,
                        &ControlMsg::DisplayWake {
                            width: cw,
                            height: ch,
                            seamless_window: true,
                            title: s_title,
                        },
                    );
                }
                let stride = usize::from(cw) * 4;
                let force = pending_kf || size_changed || !enc.has_keyframe();
                let dirty = if force {
                    vec![TileRect {
                        x: 0,
                        y: 0,
                        w: cw,
                        h: ch,
                    }]
                } else {
                    enc.compute_dirty_tiles(&frame.bgra, stride)
                };
                if !dirty.is_empty() {
                    let dirty_px: usize = dirty
                        .iter()
                        .map(|r| usize::from(r.w) * usize::from(r.h))
                        .sum();
                    let full_px = usize::from(cw) * usize::from(ch);
                    let use_motion = !force
                        && cfg_snap.codec_mode != CodecPreference::DuckTileOnly
                        && enc.has_keyframe()
                        && full_px > 0
                        && (dirty_px * 100) / full_px > 40;
                    if let Some((codec, flags, payload)) =
                        encode_window_update(enc, &frame.bgra, cw, &dirty, force, use_motion)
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
                        pending_kf = false;
                        last_bgra = frame.bgra;
                        refine_band = if codec == VideoCodec::DuckTileMotion {
                            Some((0, Instant::now() + Duration::from_millis(80)))
                        } else {
                            None
                        };
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
            Ok(WindowCaptureTick::Unchanged) => {
                let expected_bytes = usize::from(last_dims.0) * usize::from(last_dims.1) * 4;
                if pending_kf
                    && last_dims.0 > 0
                    && last_bgra.len() >= expected_bytes
                    && let Some(enc) = tile_enc.as_mut()
                {
                    let cw = last_dims.0;
                    let ch = last_dims.1;
                    if let Some((codec, flags, payload)) =
                        encode_window_update(enc, &last_bgra, cw, &[], true, false)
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
                        pending_kf = false;
                        refine_band = if codec == VideoCodec::DuckTileMotion {
                            Some((0, Instant::now() + Duration::from_millis(80)))
                        } else {
                            None
                        };
                    }
                } else if let Some((band, due)) = refine_band
                    && Instant::now() >= due
                    && last_dims.0 > 0
                    && last_bgra.len() >= expected_bytes
                    && let Some(enc) = tile_enc.as_mut()
                {
                    let cw = last_dims.0;
                    let ch = last_dims.1;
                    const STRIPS: u32 = 8;
                    let y0 = ((u32::from(ch) * u32::from(band)) / STRIPS) as u16;
                    let y1 = ((u32::from(ch) * u32::from(band + 1)) / STRIPS)
                        .min(u32::from(ch)) as u16;
                    let bh = y1.saturating_sub(y0);
                    if bh > 0 {
                        let strip = TileRect {
                            x: 0,
                            y: y0,
                            w: cw,
                            h: bh,
                        };
                        let payload =
                            enc.encode_lossless_strip(&last_bgra, usize::from(cw) * 4, strip);
                        if !payload.is_empty() && payload.len() <= MAX_SAFE_VIDEO_FRAME_BYTES {
                            win_gen = win_gen.wrapping_add(1);
                            let _ = sender.send_frame(
                                win_gen,
                                VideoCodec::DuckTileLossless,
                                0,
                                cw,
                                ch,
                                0,
                                0,
                                &payload,
                                cfg_snap.fec_percent,
                            );
                            *state.active_codec.lock().unwrap() = "DuckTile 4:4:4".into();
                            fps_count += 1;
                        }
                    }
                    refine_band = if (u32::from(band) + 1) < STRIPS {
                        Some((band + 1, Instant::now() + Duration::from_millis(12)))
                    } else {
                        enc.mark_lossless_synced();
                        None
                    };
                } else {
                    std::thread::sleep(Duration::from_millis(8));
                }
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(40));
            }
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
    wake_event: Option<SignalEvent>,
    vid_drop_flag: Arc<AtomicBool>,
    ctrl_tx: Arc<Mutex<(TcpStream, SessionCipher)>>,
    latest_slot: Arc<Mutex<Option<DecodedVideoFrame>>>,
    mon_rect: RECT,
    flip_safe: bool,
) {
    let Ok((mut viewer, viewer_rx)) = ProjectionViewer::create(mon_rect, flip_safe) else {
        log_event("ProjectionViewer::create failed");
        return;
    };
    let mut tile_dec = DuckTileDecoder::new(800, 600);
    let mut h264_dec: Option<MfH264Decoder> = None;
    let mut h264_bgra = Vec::new();
    let mut fps_count = 0u32;
    let mut fps_timer = Instant::now();
    let mut last_frame_at = Instant::now();
    let mut last_kf_req = Instant::now() - Duration::from_secs(2);
    let mut was_showing = false;
    let mut was_gen = 0u64;

    while !stop.load(Ordering::Acquire) {
        let should_show = wake_flag.load(Ordering::Acquire);
        let cur_gen = state.display_wake_gen.load(Ordering::Acquire);
        if should_show != was_showing || (should_show && cur_gen != was_gen) {
            was_showing = should_show;
            was_gen = cur_gen;
            if should_show {
                let (w, h, title) = state.display_wake_meta.lock().unwrap().clone();
                viewer.configure_window(w, h, &title);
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

        let frame_opt = latest_slot.lock().ok().and_then(|mut g| g.take());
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
                        viewer.present_bgra(tile_dec.width, tile_dec.height, &tile_dec.canvas_bgra);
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
                        viewer.present_bgra(dw, dh, &h264_bgra);
                        fps_count += 1;
                    }
                }
            }
        } else {
            if should_show
                && (vid_drop_flag.swap(false, Ordering::AcqRel)
                    || last_frame_at.elapsed() >= Duration::from_millis(700))
                && last_kf_req.elapsed() >= Duration::from_secs(1)
            {
                last_kf_req = Instant::now();
                send_ctrl_msg(&ctrl_tx, &ControlMsg::RequestKeyframe);
            }
            if let Some(ev) = &wake_event {
                ProjectionViewer::wait_for_event_or_input(ev.handle(), 25);
            } else {
                std::thread::sleep(Duration::from_millis(8));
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
