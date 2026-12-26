pub mod control;
pub mod discovery;
pub mod input_transport;
pub mod socket_opts;
pub mod video_transport;

#[cfg(test)]
mod tests {
    use super::*;
    use ducktape_crypto::{EphemeralKeypair, IdentityKeypair, SessionCipher};
    use ducktape_protocol::{VideoCodec, VIDEO_FLAG_KEYFRAME};
    use input_transport::{
        CapturedInputEvent, InjectCommand, InputReceiverEngine, InputSenderConfig, InputSenderEngine,
    };
    use video_transport::{VideoAssembler, packetize_with_fec};

    fn make_ciphers() -> (SessionCipher, SessionCipher) {
        let a_id = IdentityKeypair::generate();
        let b_id = IdentityKeypair::generate();
        let a_eph = EphemeralKeypair::generate();
        let b_eph = EphemeralKeypair::generate();
        let tx = SessionCipher::from_shared_secrets(
            &a_id,
            &b_id.public_bytes(),
            &a_eph,
            &b_eph.public,
            true,
        );
        let rx = SessionCipher::from_shared_secrets(
            &b_id,
            &a_id.public_bytes(),
            &b_eph,
            &a_eph.public,
            false,
        );
        (tx, rx)
    }

    #[test]
    fn input_tail_recovers_dropped_wifi_packet() {
        let (mut tx_cipher, mut rx_cipher) = make_ciphers();
        let mut sender = InputSenderEngine::new(InputSenderConfig::default());
        let mut receiver = InputReceiverEngine::new();
        let mut buf = [0u8; 512];

        sender.push_event(CapturedInputEvent::SwitchActive {
            active: true,
            entry_x: 100,
            entry_y: 200,
        });
        let _ = sender
            .build_packet_if_due(&mut tx_cipher, true, &mut buf)
            .unwrap(); // DROPPED packet #1!

        sender.push_event(CapturedInputEvent::Key {
            scan: 0x1E,
            flags: 0,
            down: true,
        });
        let n2 = sender
            .build_packet_if_due(&mut tx_cipher, true, &mut buf)
            .unwrap(); // Packet #2 arrives with BOTH SwitchActive & KeyDown in tail!

        let mut cmds = Vec::new();
        let ack = receiver
            .process_packet(&mut rx_cipher, &buf[..n2], &mut cmds)
            .unwrap();
        assert_eq!(ack.ack_ev, 2);
        assert!(cmds.iter().any(|c| matches!(c, InjectCommand::ActiveChanged(true))));
        assert!(cmds.iter().any(|c| matches!(c, InjectCommand::Key { scan: 0x1E, down: true, .. })));
    }

    #[test]
    fn video_fec_recovers_lost_shards_zero_rtt() {
        let payload: Vec<u8> = (0..18_000).map(|i| (i * 31 % 251) as u8).collect();
        let packets = packetize_with_fec(
            42,
            9,
            VideoCodec::DuckTileLossless,
            VIDEO_FLAG_KEYFRAME,
            1366,
            768,
            500,
            300,
            &payload,
            25,
        );
        assert!(packets.len() > 16);

        let mut asm = VideoAssembler::new();
        let mut decoded = None;
        // Simulate losing shards 1, 5, and 9 on Wi-Fi!
        for (idx, pkt) in packets.iter().enumerate() {
            if idx == 1 || idx == 5 || idx == 9 {
                continue;
            }
            if let Some(frame) = asm.push_chunk(pkt) {
                decoded = Some(frame);
                break;
            }
        }
        let frame = decoded.expect("RS FEC should reconstruct frame despite 3 lost packets");
        assert_eq!(frame.frame_id, 42);
        assert_eq!(frame.payload, payload);
        assert!(frame.fec_recovered >= 3);
    }

    #[test]
    fn keepalive_ack_does_not_poison_srtt() {
        let (mut tx_cipher, mut rx_cipher) = make_ciphers();
        let mut sender = InputSenderEngine::new(InputSenderConfig::default());
        let mut receiver = InputReceiverEngine::new();
        let mut buf = [0u8; 512];
        let mut cmds = Vec::new();

        sender.push_event(CapturedInputEvent::SwitchActive {
            active: true,
            entry_x: 100,
            entry_y: 200,
        });
        let n1 = sender
            .build_packet_if_due(&mut tx_cipher, true, &mut buf)
            .unwrap();
        let ack1 = receiver
            .process_packet(&mut rx_cipher, &buf[..n1], &mut cmds)
            .expect("SwitchActive should produce immediate ACK");
        assert_eq!(ack1.echo_seq, 1);

        sender.handle_ack(ack1);
        let srtt_after_real = sender.srtt_us();
        assert!(srtt_after_real < 20_000, "unexpected initial srtt: {srtt_after_real}");

        std::thread::sleep(std::time::Duration::from_millis(40));

        let keepalive_ack = receiver
            .ack_if_due()
            .expect("active receiver should emit keepalive ACK after 35ms");
        assert_eq!(keepalive_ack.echo_seq, 0);
        sender.handle_ack(keepalive_ack);
        assert_eq!(sender.srtt_us(), srtt_after_real);

        // Replaying the same echo_seq after sitting idle must also be ignored
        sender.handle_ack(ack1);
        assert_eq!(sender.srtt_us(), srtt_after_real);
    }
}
