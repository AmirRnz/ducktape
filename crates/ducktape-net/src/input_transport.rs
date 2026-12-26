use crate::socket_opts::{
    BoostThreadGuard, HighResTimer, QosClass, QosFlowGuard, sleep_precise_us, tune_udp_socket,
};
use ducktape_crypto::SessionCipher;
use ducktape_protocol::{
    DiscreteEvent, DiscreteEventKind, INPUT_FLAG_ACTIVE, INPUT_FLAG_GAME_MODE_REL,
    INPUT_FLAG_HEARTBEAT, InputAckPacket, InputPacket, MAX_INPUT_TAIL_EVENTS, MouseMode,
};
use rtrb::Consumer;
use std::collections::VecDeque;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub enum CapturedInputEvent {
    Motion { dx: i32, dy: i32 },
    Key { scan: u16, flags: u8, down: bool },
    MouseButton { button: u8, down: bool },
    Wheel { delta: i16, horizontal: bool },
    ReleaseAll,
    SwitchActive { active: bool, entry_x: i32, entry_y: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InjectCommand {
    MoveAbs { x: i32, y: i32 },
    MoveRel { dx: i32, dy: i32 },
    Key { scan: u16, flags: u8, down: bool },
    MouseButton { button: u8, down: bool, x: i32, y: i32, abs: bool },
    Wheel { delta: i16, horizontal: bool },
    ReleaseAll,
    ActiveChanged(bool),
}

#[derive(Clone, Copy, Debug)]
struct PendingDiscrete {
    ev: DiscreteEvent,
    last_sent: Instant,
}

pub struct InputSenderConfig {
    pub remote_w: i32,
    pub remote_h: i32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub game_mode_rel: bool,
    pub rate_hz: u32,
}

impl Default for InputSenderConfig {
    fn default() -> Self {
        Self {
            remote_w: 1920,
            remote_h: 1080,
            scale_x: 1.0,
            scale_y: 1.0,
            game_mode_rel: false,
            rate_hz: 250,
        }
    }
}

pub struct InputSenderEngine {
    cfg: InputSenderConfig,
    active: bool,
    cur_x: i32,
    cur_y: i32,
    rem_x: f32,
    rem_y: f32,
    pending_dx: i32,
    pending_dy: i32,
    mod_mask: u8,
    btn_mask: u8,
    next_ev_id: u32,
    next_seq: u32,
    ack_ev: u32,
    unacked: VecDeque<PendingDiscrete>,
    srtt_us: u32,
    last_packet_sent: Instant,
    last_motion_sent: Instant,
    sent_times: VecDeque<(u32, Instant)>,
}

impl InputSenderEngine {
    pub fn new(cfg: InputSenderConfig) -> Self {
        let now = Instant::now();
        Self {
            cur_x: cfg.remote_w / 2,
            cur_y: cfg.remote_h / 2,
            cfg,
            active: false,
            rem_x: 0.0,
            rem_y: 0.0,
            pending_dx: 0,
            pending_dy: 0,
            mod_mask: 0,
            btn_mask: 0,
            next_ev_id: 1,
            next_seq: 1,
            ack_ev: 0,
            unacked: VecDeque::with_capacity(16),
            srtt_us: 2000,
            last_packet_sent: now,
            last_motion_sent: now - Duration::from_secs(1),
            sent_times: VecDeque::with_capacity(32),
        }
    }

    pub fn set_remote_size(&mut self, w: i32, h: i32) {
        self.cfg.remote_w = w.max(1);
        self.cfg.remote_h = h.max(1);
        self.cur_x = self.cur_x.clamp(0, self.cfg.remote_w - 1);
        self.cur_y = self.cur_y.clamp(0, self.cfg.remote_h - 1);
    }

    pub fn set_scale(&mut self, sx: f32, sy: f32) {
        self.cfg.scale_x = sx.clamp(0.1, 10.0);
        self.cfg.scale_y = sy.clamp(0.1, 10.0);
    }

    pub fn set_game_mode(&mut self, enabled: bool) {
        self.cfg.game_mode_rel = enabled;
    }

    pub fn set_rate_hz(&mut self, hz: u32) {
        self.cfg.rate_hz = hz.clamp(60, 1000);
    }

    pub fn srtt_us(&self) -> u32 {
        self.srtt_us
    }

    pub fn cursor_pos(&self) -> (i32, i32) {
        (self.cur_x, self.cur_y)
    }

    fn apply_motion(&mut self, dx: i32, dy: i32) {
        if self.cfg.game_mode_rel {
            self.pending_dx = self.pending_dx.saturating_add(dx);
            self.pending_dy = self.pending_dy.saturating_add(dy);
            return;
        }
        let fx = (dx as f32) * self.cfg.scale_x + self.rem_x;
        let fy = (dy as f32) * self.cfg.scale_y + self.rem_y;
        let ix = fx.trunc() as i32;
        let iy = fy.trunc() as i32;
        self.rem_x = fx - (ix as f32);
        self.rem_y = fy - (iy as f32);
        self.cur_x = (self.cur_x + ix).clamp(0, self.cfg.remote_w - 1);
        self.cur_y = (self.cur_y + iy).clamp(0, self.cfg.remote_h - 1);
        if ix != 0 || iy != 0 {
            self.pending_dx = self.pending_dx.saturating_add(ix);
            self.pending_dy = self.pending_dy.saturating_add(iy);
        }
    }

    fn update_mod_mask(&mut self, scan: u16, flags: u8, down: bool) {
        let ext = (flags & ducktape_protocol::KEY_FLAG_EXTENDED) != 0;
        let bit = match (scan & 0xFF, ext) {
            (0x2A, false) => Some(1 << 0), // LShift
            (0x36, _) => Some(1 << 1),     // RShift
            (0x1D, false) => Some(1 << 2), // LCtrl
            (0x1D, true) => Some(1 << 3),  // RCtrl
            (0x38, false) => Some(1 << 4), // LAlt
            (0x38, true) => Some(1 << 5),  // RAlt
            (0x5B, true) => Some(1 << 6),  // LWin
            (0x5C, true) => Some(1 << 7),  // RWin
            _ => None,
        };
        if let Some(b) = bit {
            if down {
                self.mod_mask |= b;
            } else {
                self.mod_mask &= !b;
            }
        }
    }

    fn update_btn_mask(&mut self, button: u8, down: bool) {
        let bit = match button {
            1..=5 => 1u8 << (button - 1),
            _ => return,
        };
        if down {
            self.btn_mask |= bit;
        } else {
            self.btn_mask &= !bit;
        }
    }

    fn push_discrete(&mut self, kind: DiscreteEventKind, param1: u16, param2: u8) {
        let ev_id = self.next_ev_id;
        self.next_ev_id = self.next_ev_id.wrapping_add(1).max(1);
        let ev = DiscreteEvent {
            ev_id,
            kind,
            param1,
            param2,
            x: self.cur_x,
            y: self.cur_y,
        };
        if self.unacked.len() >= 16 {
            self.unacked.pop_front();
        }
        self.unacked.push_back(PendingDiscrete {
            ev,
            last_sent: Instant::now() - Duration::from_secs(1),
        });
    }

    /// Feed a captured event. Returns `true` if packet should flush IMMEDIATELY (0ms discrete event).
    pub fn push_event(&mut self, ev: CapturedInputEvent) -> bool {
        match ev {
            CapturedInputEvent::Motion { dx, dy } => {
                self.apply_motion(dx, dy);
                false
            }
            CapturedInputEvent::Key { scan, flags, down } => {
                self.update_mod_mask(scan, flags, down);
                self.push_discrete(
                    if down {
                        DiscreteEventKind::KeyDown
                    } else {
                        DiscreteEventKind::KeyUp
                    },
                    scan,
                    flags,
                );
                true
            }
            CapturedInputEvent::MouseButton { button, down } => {
                self.update_btn_mask(button, down);
                self.push_discrete(
                    if down {
                        DiscreteEventKind::MouseButtonDown
                    } else {
                        DiscreteEventKind::MouseButtonUp
                    },
                    u16::from(button),
                    0,
                );
                true
            }
            CapturedInputEvent::Wheel { delta, horizontal } => {
                self.push_discrete(
                    if horizontal {
                        DiscreteEventKind::MouseHWheel
                    } else {
                        DiscreteEventKind::MouseWheel
                    },
                    delta as u16,
                    0,
                );
                true
            }
            CapturedInputEvent::ReleaseAll => {
                self.mod_mask = 0;
                self.btn_mask = 0;
                self.pending_dx = 0;
                self.pending_dy = 0;
                self.push_discrete(DiscreteEventKind::ReleaseAll, 0, 0);
                true
            }
            CapturedInputEvent::SwitchActive {
                active,
                entry_x,
                entry_y,
            } => {
                self.active = active;
                self.cur_x = entry_x.clamp(0, self.cfg.remote_w - 1);
                self.cur_y = entry_y.clamp(0, self.cfg.remote_h - 1);
                self.rem_x = 0.0;
                self.rem_y = 0.0;
                self.pending_dx = 0;
                self.pending_dy = 0;
                if !active {
                    self.mod_mask = 0;
                    self.btn_mask = 0;
                }
                self.push_discrete(
                    DiscreteEventKind::SwitchActive,
                    u16::from(u8::from(active)),
                    0,
                );
                true
            }
        }
    }

    pub fn handle_ack(&mut self, ack: InputAckPacket) {
        self.ack_ev = self.ack_ev.max(ack.ack_ev);
        while let Some(front) = self.unacked.front() {
            if front.ev.ev_id <= self.ack_ev {
                self.unacked.pop_front();
            } else {
                break;
            }
        }
        if ack.echo_seq != 0
            && let Some(pos) = self.sent_times.iter().position(|(s, _)| *s == ack.echo_seq)
        {
            let sent_at = self.sent_times[pos].1;
            self.sent_times.drain(..=pos);
            let sample = sent_at.elapsed().as_micros().min(500_000) as u32;
            self.srtt_us = if sample < self.srtt_us {
                ((self.srtt_us as u64 * 3 + sample as u64) / 4) as u32
            } else {
                ((self.srtt_us as u64 * 7 + sample as u64) / 8) as u32
            };
        }
    }

    pub fn tick_interval_us(&self) -> u64 {
        // Adaptive Wi-Fi pacing: absorb minor Wi-Fi jitter without throttling 250-500Hz motion.
        let eff_hz = if self.srtt_us > 35_000 {
            self.cfg.rate_hz.min(166)
        } else if self.srtt_us > 15_000 {
            self.cfg.rate_hz.min(250)
        } else {
            self.cfg.rate_hz.min(500)
        };
        (1_000_000u64 / u64::from(eff_hz.max(60))).max(2000)
    }

    /// Build next encrypted UDP datagram if motion pending, unacked ARQ due, force=true, or heartbeat due.
    pub fn build_packet_if_due(
        &mut self,
        cipher: &mut SessionCipher,
        force: bool,
        out_buf: &mut [u8],
    ) -> Option<usize> {
        let now = Instant::now();
        let has_motion = self.pending_dx != 0 || self.pending_dy != 0;
        let interval_us = self.tick_interval_us();
        let motion_due = has_motion
            && (force || now.duration_since(self.last_motion_sent).as_micros() as u64 >= interval_us);
        let arq_due_ms = ((self.srtt_us as u64 * 2) / 1000).clamp(4, 25);
        let has_arq = self
            .unacked
            .back()
            .is_some_and(|e| now.duration_since(e.last_sent).as_millis() as u64 >= arq_due_ms);
        let hb_ms = if self.active { 25 } else { 60 };
        let hb_due = now.duration_since(self.last_packet_sent) >= Duration::from_millis(hb_ms);

        if !force && !motion_due && !has_arq && !hb_due {
            return None;
        }
        if has_motion {
            self.last_motion_sent = now;
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);

        let mut events = [DiscreteEvent::default(); MAX_INPUT_TAIL_EVENTS];
        let total_unacked = self.unacked.len();
        let start = total_unacked.saturating_sub(MAX_INPUT_TAIL_EVENTS);
        let mut count = 0usize;
        for item in self.unacked.iter_mut().skip(start) {
            events[count] = item.ev;
            item.last_sent = now;
            count += 1;
        }

        let mut flags = 0u8;
        if self.active {
            flags |= INPUT_FLAG_ACTIVE;
        }
        if !force && !has_motion && !has_arq {
            flags |= INPUT_FLAG_HEARTBEAT;
        }
        if self.cfg.game_mode_rel {
            flags |= INPUT_FLAG_GAME_MODE_REL;
        }

        let (mouse_mode, mouse_x, mouse_y) = if self.cfg.game_mode_rel {
            (MouseMode::Relative, self.pending_dx, self.pending_dy)
        } else {
            (MouseMode::Absolute, self.cur_x, self.cur_y)
        };
        self.pending_dx = 0;
        self.pending_dy = 0;

        let pkt = InputPacket {
            seq,
            ack_ev: self.ack_ev,
            flags,
            mod_mask: self.mod_mask,
            btn_mask: self.btn_mask,
            mouse_mode,
            mouse_x,
            mouse_y,
            event_count: count as u8,
            events,
        };

        let mut plain = [0u8; InputPacket::MAX_WIRE_LEN];
        let plen = pkt.encode_into(&mut plain).ok()?;
        let sealed_len = cipher.seal_next(b"dt-in", &plain[..plen], out_buf).ok()?;

        self.last_packet_sent = now;
        if self.sent_times.len() >= 32 {
            self.sent_times.pop_front();
        }
        self.sent_times.push_back((seq, now));
        Some(sealed_len)
    }
}

pub struct InputReceiverEngine {
    last_ev_id: u32,
    active: bool,
    held_btn_mask: u8,
    btn_mismatch_since: [Option<Instant>; 5],
    last_rx_at: Instant,
    last_ack_sent: Instant,
    rx_packets: u64,
}

impl Default for InputReceiverEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl InputReceiverEngine {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            last_ev_id: 0,
            active: false,
            held_btn_mask: 0,
            btn_mismatch_since: [None; 5],
            last_rx_at: now,
            last_ack_sent: now - Duration::from_secs(1),
            rx_packets: 0,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn ack_if_due(&mut self) -> Option<InputAckPacket> {
        if self.active && self.last_ack_sent.elapsed() >= Duration::from_millis(35) {
            self.last_ack_sent = Instant::now();
            Some(InputAckPacket {
                ack_ev: self.last_ev_id,
                echo_seq: 0,
                rx_ts_us: 0,
                loss_hint_bps: 0,
            })
        } else {
            None
        }
    }

    pub fn process_packet(
        &mut self,
        cipher: &mut SessionCipher,
        datagram: &[u8],
        out_cmds: &mut Vec<InjectCommand>,
    ) -> Option<InputAckPacket> {
        let mut plain = [0u8; InputPacket::MAX_WIRE_LEN];
        let plen = cipher.open_packet(b"dt-in", datagram, &mut plain).ok()?;
        let pkt = InputPacket::decode_from(&plain[..plen]).ok()?;
        self.last_rx_at = Instant::now();
        self.rx_packets += 1;

        let pkt_active = (pkt.flags & INPUT_FLAG_ACTIVE) != 0;
        let is_hb = (pkt.flags & INPUT_FLAG_HEARTBEAT) != 0;
        let abs = pkt.mouse_mode == MouseMode::Absolute;

        // 1. Apply any newly received discrete events in exact monotonic order
        let mut discrete_applied = false;
        for ev in &pkt.events[..pkt.event_count as usize] {
            if ev.ev_id > self.last_ev_id {
                self.last_ev_id = ev.ev_id;
                discrete_applied = true;
                match ev.kind {
                    DiscreteEventKind::KeyDown => out_cmds.push(InjectCommand::Key {
                        scan: ev.param1,
                        flags: ev.param2,
                        down: true,
                    }),
                    DiscreteEventKind::KeyUp => out_cmds.push(InjectCommand::Key {
                        scan: ev.param1,
                        flags: ev.param2,
                        down: false,
                    }),
                    DiscreteEventKind::MouseButtonDown => {
                        let btn = ev.param1 as u8;
                        if (1..=5).contains(&btn) {
                            self.held_btn_mask |= 1 << (btn - 1);
                            self.btn_mismatch_since[(btn - 1) as usize] = None;
                        }
                        out_cmds.push(InjectCommand::MouseButton {
                            button: btn,
                            down: true,
                            x: ev.x,
                            y: ev.y,
                            abs,
                        });
                    }
                    DiscreteEventKind::MouseButtonUp => {
                        let btn = ev.param1 as u8;
                        if (1..=5).contains(&btn) {
                            self.held_btn_mask &= !(1 << (btn - 1));
                            self.btn_mismatch_since[(btn - 1) as usize] = None;
                        }
                        out_cmds.push(InjectCommand::MouseButton {
                            button: btn,
                            down: false,
                            x: ev.x,
                            y: ev.y,
                            abs,
                        });
                    }
                    DiscreteEventKind::MouseWheel => out_cmds.push(InjectCommand::Wheel {
                        delta: ev.param1 as i16,
                        horizontal: false,
                    }),
                    DiscreteEventKind::MouseHWheel => out_cmds.push(InjectCommand::Wheel {
                        delta: ev.param1 as i16,
                        horizontal: true,
                    }),
                    DiscreteEventKind::ReleaseAll => {
                        self.held_btn_mask = 0;
                        self.btn_mismatch_since = [None; 5];
                        out_cmds.push(InjectCommand::ReleaseAll);
                    }
                    DiscreteEventKind::SwitchActive => {
                        let now_active = ev.param1 != 0;
                        if now_active != self.active {
                            self.active = now_active;
                            out_cmds.push(InjectCommand::ActiveChanged(now_active));
                        }
                        if now_active && abs {
                            out_cmds.push(InjectCommand::MoveAbs { x: ev.x, y: ev.y });
                        }
                    }
                }
            }
        }

        // 2. Apply motion if active and not a pure heartbeat
        if pkt_active && !is_hb {
            match pkt.mouse_mode {
                MouseMode::Absolute => out_cmds.push(InjectCommand::MoveAbs {
                    x: pkt.mouse_x,
                    y: pkt.mouse_y,
                }),
                MouseMode::Relative => {
                    if pkt.mouse_x != 0 || pkt.mouse_y != 0 {
                        out_cmds.push(InjectCommand::MoveRel {
                            dx: pkt.mouse_x,
                            dy: pkt.mouse_y,
                        });
                    }
                }
            }
        }

        // 3. Release-only button reconciliation with 250ms grace
        let now = Instant::now();
        for i in 0..5usize {
            let bit = 1u8 << i;
            let locally_down = (self.held_btn_mask & bit) != 0;
            let remote_down = (pkt.btn_mask & bit) != 0;
            if locally_down && !remote_down {
                let since = self.btn_mismatch_since[i].get_or_insert(now);
                if now.duration_since(*since) >= Duration::from_millis(250) {
                    self.held_btn_mask &= !bit;
                    self.btn_mismatch_since[i] = None;
                    out_cmds.push(InjectCommand::MouseButton {
                        button: (i + 1) as u8,
                        down: false,
                        x: pkt.mouse_x,
                        y: pkt.mouse_y,
                        abs,
                    });
                }
            } else {
                self.btn_mismatch_since[i] = None;
            }
        }

        if discrete_applied
            || is_hb
            || (pkt.seq & 0x0F) == 0
            || self.last_ack_sent.elapsed() >= Duration::from_millis(25)
        {
            self.last_ack_sent = Instant::now();
            Some(InputAckPacket {
                ack_ev: self.last_ev_id,
                echo_seq: pkt.seq,
                rx_ts_us: 0,
                loss_hint_bps: 0,
            })
        } else {
            None
        }
    }

    pub fn check_idle_release(&mut self, out_cmds: &mut Vec<InjectCommand>) {
        if self.active && self.last_rx_at.elapsed() >= Duration::from_millis(1200) {
            self.active = false;
            self.held_btn_mask = 0;
            out_cmds.push(InjectCommand::ReleaseAll);
            out_cmds.push(InjectCommand::ActiveChanged(false));
        }
    }
}

pub fn run_input_sender(
    bind_port: u16,
    peer_addr: SocketAddr,
    mut cipher: SessionCipher,
    mut rx_events: Consumer<CapturedInputEvent>,
    cfg: InputSenderConfig,
    stop: Arc<AtomicBool>,
    srtt_out: Arc<AtomicU32>,
) -> io::Result<()> {
    let _boost = BoostThreadGuard::new("Games", true);
    let sock = UdpSocket::bind(("0.0.0.0", bind_port))?;
    tune_udp_socket(&sock, 256 * 1024, 256 * 1024, Some(100), Some(1))?;
    let _ = sock.set_nonblocking(true);
    let _qos = QosFlowGuard::attach(&sock, peer_addr, QosClass::Voice);
    let timer = HighResTimer::new();

    let mut engine = InputSenderEngine::new(cfg);
    let mut ack_buf = [0u8; 128];
    let mut ack_plain = [0u8; InputAckPacket::WIRE_LEN];
    let mut tx_buf = [0u8; 512];

    while !stop.load(Ordering::Acquire) {
        // Drain incoming UDP ACKs non-blockingly
        while let Ok((n, _)) = sock.recv_from(&mut ack_buf) {
            if let Ok(pn) = cipher.open_packet(b"dt-ack", &ack_buf[..n], &mut ack_plain)
                && let Ok(ack) = InputAckPacket::decode_from(&ack_plain[..pn])
            {
                engine.handle_ack(ack);
                srtt_out.store(engine.srtt_us(), Ordering::Relaxed);
            }
        }

        // Drain SPSC ring without allocating
        let mut flush_now = false;
        let slots = rx_events.slots();
        if slots > 0
            && let Ok(chunk) = rx_events.read_chunk(slots)
        {
            for ev in chunk {
                if engine.push_event(ev) {
                    flush_now = true;
                }
            }
        }

        if let Some(n) = engine.build_packet_if_due(&mut cipher, flush_now, &mut tx_buf) {
            let _ = sock.send_to(&tx_buf[..n], peer_addr);
        }

        sleep_precise_us(timer.as_ref(), 500);
    }
    Ok(())
}

pub fn run_input_receiver<F>(
    bind_port: u16,
    mut cipher: SessionCipher,
    stop: Arc<AtomicBool>,
    mut on_commands: F,
) -> io::Result<()>
where
    F: FnMut(&[InjectCommand]),
{
    let _boost = BoostThreadGuard::new("Games", true);
    let sock = UdpSocket::bind(("0.0.0.0", bind_port))?;
    tune_udp_socket(&sock, 256 * 1024, 512 * 1024, Some(50), Some(35))?;

    let mut engine = InputReceiverEngine::new();
    let mut rx_buf = [0u8; 512];
    let mut ack_plain = [0u8; InputAckPacket::WIRE_LEN];
    let mut ack_sealed = [0u8; 64];
    let mut cmds = Vec::with_capacity(16);
    let mut last_src: Option<SocketAddr> = None;
    let mut _qos: Option<QosFlowGuard> = None;

    while !stop.load(Ordering::Acquire) {
        match sock.recv_from(&mut rx_buf) {
            Ok((n, src)) => {
                if last_src != Some(src) {
                    last_src = Some(src);
                    _qos = QosFlowGuard::attach(&sock, src, QosClass::Voice);
                }
                cmds.clear();
                if let Some(ack) = engine.process_packet(&mut cipher, &rx_buf[..n], &mut cmds)
                    && let Ok(an) = ack.encode_into(&mut ack_plain)
                    && let Ok(sn) =
                        cipher.seal_next(b"dt-ack", &ack_plain[..an], &mut ack_sealed)
                {
                    let _ = sock.send_to(&ack_sealed[..sn], src);
                }
                if !cmds.is_empty() {
                    on_commands(&cmds);
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut =>
            {
                cmds.clear();
                engine.check_idle_release(&mut cmds);
                if !cmds.is_empty() {
                    on_commands(&cmds);
                }
                // Keep Wi-Fi radio in CAM while KVM is active with 40ms lightweight keepalive ACKs.
                if let Some(src) = last_src
                    && let Some(ack) = engine.ack_if_due()
                    && let Ok(an) = ack.encode_into(&mut ack_plain)
                    && let Ok(sn) =
                        cipher.seal_next(b"dt-ack", &ack_plain[..an], &mut ack_sealed)
                {
                    let _ = sock.send_to(&ack_sealed[..sn], src);
                }
            }
            Err(_) => {}
        }
    }
    Ok(())
}
