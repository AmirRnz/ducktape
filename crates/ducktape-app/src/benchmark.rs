use ducktape_crypto::{EphemeralKeypair, IdentityKeypair, SessionCipher};
use ducktape_net::input_transport::{
    CapturedInputEvent, InputReceiverEngine, InputSenderConfig, InputSenderEngine,
};
use ducktape_net::socket_opts::tune_udp_socket;
use ducktape_protocol::VideoCodec;
use ducktape_video::amf::AmfH264Encoder;
use ducktape_video::capture::{CapturedOutput, DdaCapturer};
use ducktape_video::ducktile::{DuckTileDecoder, DuckTileEncoder, TileRect};
use ducktape_video::mf_h264::probe_gpu_capabilities;
use ducktape_video::vdd::pick_primary_and_virtual;
use std::net::UdpSocket;
use std::time::Instant;

fn percentile(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (sorted.len() * pct / 100).min(sorted.len() - 1);
    sorted[idx]
}

pub fn run_benchmarks() {
    println!("=== DuckTape Performance & Hardware Benchmark ===");

    // 1. Encrypted UDP Input Loopback Benchmark (2,000 packets)
    let a_id = IdentityKeypair::generate();
    let b_id = IdentityKeypair::generate();
    let a_eph = EphemeralKeypair::generate();
    let b_eph = EphemeralKeypair::generate();
    let mut tx_cipher =
        SessionCipher::from_shared_secrets(&a_id, &b_id.public_bytes(), &a_eph, &b_eph.public, true);
    let mut rx_cipher =
        SessionCipher::from_shared_secrets(&b_id, &a_id.public_bytes(), &b_eph, &a_eph.public, false);

    let sock_tx = UdpSocket::bind("127.0.0.1:0").expect("bind tx");
    let sock_rx = UdpSocket::bind("127.0.0.1:0").expect("bind rx");
    let _ = tune_udp_socket(&sock_tx, 256 * 1024, 256 * 1024, Some(100), Some(100));
    let _ = tune_udp_socket(&sock_rx, 256 * 1024, 256 * 1024, Some(100), Some(100));
    let rx_addr = sock_rx.local_addr().unwrap();

    let mut sender = InputSenderEngine::new(InputSenderConfig::default());
    let mut receiver = InputReceiverEngine::new();
    let mut tx_buf = [0u8; 512];
    let mut rx_buf = [0u8; 512];
    let mut cmds = Vec::with_capacity(8);
    let mut lats_ns = Vec::with_capacity(2000);

    for i in 0..2000u32 {
        let t0 = Instant::now();
        sender.push_event(CapturedInputEvent::Motion { dx: 3, dy: -2 });
        if i % 10 == 0 {
            sender.push_event(CapturedInputEvent::Key {
                scan: 0x1E,
                flags: 0,
                down: (i % 20) == 0,
            });
        }
        let n = sender
            .build_packet_if_due(&mut tx_cipher, true, &mut tx_buf)
            .unwrap();
        sock_tx.send_to(&tx_buf[..n], rx_addr).unwrap();
        let (rn, _) = sock_rx.recv_from(&mut rx_buf).unwrap();
        cmds.clear();
        let _ = receiver.process_packet(&mut rx_cipher, &rx_buf[..rn], &mut cmds);
        lats_ns.push(t0.elapsed().as_nanos() as u64);
    }
    lats_ns.sort_unstable();
    println!(
        "\n[1] KVM ChaCha20-Poly1305 + UDP Loopback (2000 pkts):"
    );
    println!(
        "    p50 = {:.2} us | p95 = {:.2} us | p99 = {:.2} us",
        percentile(&lats_ns, 50) as f64 / 1000.0,
        percentile(&lats_ns, 95) as f64 / 1000.0,
        percentile(&lats_ns, 99) as f64 / 1000.0
    );

    // 2. GPU Probe
    let caps = probe_gpu_capabilities();
    println!("\n[2] GPU & Decoder Capability Probe:");
    println!(
        "    Adapter: {} (FL=0x{:x}, NV12_Dec={}, NV12_SRV={}, FLIP_DISCARD_Safe={}, H264_HW_Dec={}, MFT_Enc={})",
        caps.adapter_name,
        caps.feature_level,
        caps.nv12_decoder_output,
        caps.nv12_shader_srv,
        caps.flip_discard_safe,
        caps.h264_hw_decode_safe,
        caps.h264_hw_encode_mft
    );

    // 3. Live DXGI DDA + DuckTile + AMF H.264 Probe
    let (primary, virtual_mon) = pick_primary_and_virtual(None);
    println!("\n[3] Displays Detected:");
    if let Some(p) = &primary {
        println!(
            "    Primary: {} ({}) {}x{} @ {}Hz",
            p.device_name, p.device_string, p.width, p.height, p.refresh_hz
        );
    }
    if let Some(v) = &virtual_mon {
        println!(
            "    Virtual Candidate: {} ({}) {}x{} @ {}Hz",
            v.device_name, v.device_string, v.width, v.height, v.refresh_hz
        );
    } else {
        println!("    Virtual Candidate: None (run scripts\\install-vdd.ps1 to add one)");
    }

    if let Some(mon) = primary {
        match DdaCapturer::for_monitor_rect(mon.rect) {
            Ok(mut cap) => {
                println!(
                    "\n[4] Live DXGI DDA + DuckTile + AMD AMF Benchmark ({}x{}):",
                    cap.width, cap.height
                );
                // Capture first frame
                let mut captured = None;
                for _ in 0..10 {
                    if let Ok(CapturedOutput::Frame { bgra, gpu_texture, .. }) =
                        cap.capture_next(50, true)
                    {
                        captured = Some((bgra, gpu_texture));
                        break;
                    }
                }
                if let Some((bgra, gpu_tex)) = captured {
                    let mut enc = DuckTileEncoder::new(cap.width, cap.height);
                    let mut dec = DuckTileDecoder::new(cap.width, cap.height);

                    let t_ke = Instant::now();
                    let (_c, key_bytes) = enc.encode_frame(
                        &bgra,
                        usize::from(cap.width) * 4,
                        &[],
                        &[],
                        true,
                        false,
                    );
                    let ke_ms = t_ke.elapsed().as_secs_f64() * 1000.0;

                    let t_kd = Instant::now();
                    dec.decode_into_canvas(&key_bytes).unwrap();
                    let kd_ms = t_kd.elapsed().as_secs_f64() * 1000.0;

                    // Simulated 10% typing/UI dirty rect
                    let mut modified = bgra.clone();
                    let dw = (cap.width / 3).max(64);
                    let dh = (cap.height / 3).max(64);
                    for y in 40..40 + usize::from(dh) {
                        for x in 40..40 + usize::from(dw) {
                            let off = (y * usize::from(cap.width) + x) * 4;
                            if x % 8 < 3 && y % 14 < 9 {
                                modified[off] ^= 0x5A;
                                modified[off + 1] ^= 0x3C;
                            }
                        }
                    }
                    let dirty = [TileRect {
                        x: 40,
                        y: 40,
                        w: dw,
                        h: dh,
                    }];
                    let t_de = Instant::now();
                    let (dcodec, delta_bytes) = enc.encode_frame(
                        &modified,
                        usize::from(cap.width) * 4,
                        &[],
                        &dirty,
                        false,
                        false,
                    );
                    let de_ms = t_de.elapsed().as_secs_f64() * 1000.0;

                    let t_dd = Instant::now();
                    dec.decode_into_canvas(&delta_bytes).unwrap();
                    let dd_ms = t_dd.elapsed().as_secs_f64() * 1000.0;

                    let raw_kb = (bgra.len() as f64) / 1024.0;
                    println!(
                        "    DuckTile Keyframe: enc={ke_ms:.2}ms | dec={kd_ms:.2}ms | {:.1} KB / {:.1} KB ({:.1}x)",
                        key_bytes.len() as f64 / 1024.0,
                        raw_kb,
                        bgra.len() as f64 / key_bytes.len().max(1) as f64
                    );
                    println!(
                        "    DuckTile 11% UI Dirty ({dcodec:?}): enc={de_ms:.2}ms | dec={dd_ms:.2}ms | {:.1} KB (exact={})",
                        delta_bytes.len() as f64 / 1024.0,
                        dec.canvas_bgra == modified
                    );

                    // Probe AMD AMF direct hardware H.264 encode
                    if AmfH264Encoder::is_runtime_present() {
                        match AmfH264Encoder::new(
                            &cap.device,
                            &cap.context,
                            cap.width,
                            cap.height,
                            10_000_000,
                            60,
                        ) {
                            Ok(mut amf) => {
                                if let Some(tex) = gpu_tex.as_ref() {
                                    let mut times = Vec::new();
                                    let mut last_sz = 0usize;
                                    for i in 0..10 {
                                        let ta = Instant::now();
                                        if let Ok(Some(bytes)) =
                                            amf.encode_d3d11_texture(tex, i == 0)
                                        {
                                            times.push(ta.elapsed().as_secs_f64() * 1000.0);
                                            last_sz = bytes.len();
                                        }
                                    }
                                    let avg = if times.is_empty() {
                                        0.0
                                    } else {
                                        times.iter().sum::<f64>() / times.len() as f64
                                    };
                                    println!(
                                        "    AMD AMF H.264 HW (amfrt64 v0x{:x}): encoded {}/10 frames, avg={avg:.2}ms, frame={} B",
                                        amf.amf_version,
                                        times.len(),
                                        last_sz
                                    );
                                }
                            }
                            Err(e) => println!("    AMD AMF probe error: {e}"),
                        }
                    } else {
                        println!("    AMD AMF runtime: not present on this host");
                    }
                    let _ = VideoCodec::DuckTileLossless;
                } else {
                    println!("    DDA note: no desktop frame changed during quick 500ms wait");
                }
            }
            Err(e) => println!("    DDA skipped: {e}"),
        }
    }
}
