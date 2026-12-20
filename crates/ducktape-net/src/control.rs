use ducktape_crypto::{
    EphemeralKeypair, IdentityKeypair, SessionCipher, compute_pairing_mac, ct_eq_32,
    derive_pairing_key, random_bytes,
};
use ducktape_protocol::{ControlMsg, DeviceRole, MAX_CONTROL_FRAME, PROTO_VERSION};
use std::io::{self, Read, Write};
use std::net::TcpStream;

#[derive(Clone, Debug)]
pub struct PeerHandshakeInfo {
    pub role: DeviceRole,
    pub device_id: [u8; 16],
    pub static_pub: [u8; 32],
    pub hostname: String,
    pub screen_w: u16,
    pub screen_h: u16,
    pub dpi_pct: u16,
    pub h264_hw: bool,
    pub input_port: u16,
    pub video_port: u16,
}

#[derive(Clone, Debug)]
pub struct LocalCaps {
    pub role: DeviceRole,
    pub hostname: String,
    pub screen_w: u16,
    pub screen_h: u16,
    pub dpi_pct: u16,
    pub h264_hw: bool,
    pub input_port: u16,
    pub video_port: u16,
}

pub fn write_frame(stream: &mut TcpStream, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_CONTROL_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "control frame exceeds maximum size",
        ));
    }
    let len_bytes = (payload.len() as u32).to_le_bytes();
    stream.write_all(&len_bytes)?;
    stream.write_all(payload)?;
    Ok(())
}

pub fn read_frame(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_CONTROL_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid control frame length: {len}"),
        ));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn send_plain(stream: &mut TcpStream, msg: &ControlMsg) -> io::Result<()> {
    let bytes = msg.encode();
    write_frame(stream, &bytes)
}

pub fn recv_plain(stream: &mut TcpStream) -> io::Result<ControlMsg> {
    let buf = read_frame(stream)?;
    ControlMsg::decode(&buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

pub fn send_encrypted(
    stream: &mut TcpStream,
    cipher: &mut SessionCipher,
    msg: &ControlMsg,
) -> io::Result<()> {
    let plain = msg.encode();
    let sealed = cipher.seal_vec(b"dt-ctrl", &plain);
    write_frame(stream, &sealed)
}

pub fn recv_encrypted(
    stream: &mut TcpStream,
    cipher: &mut SessionCipher,
) -> io::Result<ControlMsg> {
    let sealed = read_frame(stream)?;
    let plain = cipher
        .open_vec(b"dt-ctrl", &sealed)
        .map_err(|e| io::Error::new(io::ErrorKind::PermissionDenied, e.to_string()))?;
    ControlMsg::decode(&plain).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

pub fn exchange_hello(
    stream: &mut TcpStream,
    identity: &IdentityKeypair,
    local: &LocalCaps,
    initiator: bool,
) -> io::Result<PeerHandshakeInfo> {
    let hello = ControlMsg::Hello {
        version: PROTO_VERSION,
        role: local.role,
        device_id: identity.device_id(),
        static_pub: identity.public_bytes(),
        hostname: local.hostname.clone(),
        screen_w: local.screen_w,
        screen_h: local.screen_h,
        dpi_pct: local.dpi_pct,
        h264_hw: local.h264_hw,
        input_port: local.input_port,
        video_port: local.video_port,
    };
    if initiator {
        send_plain(stream, &hello)?;
    }
    let peer = match recv_plain(stream)? {
        ControlMsg::Hello {
            version,
            role,
            device_id,
            static_pub,
            hostname,
            screen_w,
            screen_h,
            dpi_pct,
            h264_hw,
            input_port,
            video_port,
        } => {
            if version != PROTO_VERSION {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("protocol mismatch: peer v{version}"),
                ));
            }
            PeerHandshakeInfo {
                role,
                device_id,
                static_pub,
                hostname,
                screen_w,
                screen_h,
                dpi_pct,
                h264_hw,
                input_port,
                video_port,
            }
        }
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected Hello, got {other:?}"),
            ));
        }
    };
    if !initiator {
        send_plain(stream, &hello)?;
    }
    Ok(peer)
}

/// Initiator performs PIN-authenticated pairing and returns `(peer_info, SessionCipher)`.
pub fn pair_as_initiator(
    stream: &mut TcpStream,
    identity: &IdentityKeypair,
    local: &LocalCaps,
    pin: &str,
) -> io::Result<(PeerHandshakeInfo, SessionCipher)> {
    let peer = exchange_hello(stream, identity, local, true)?;
    let init_eph = EphemeralKeypair::generate();
    let salt: [u8; 16] = random_bytes();

    send_plain(
        stream,
        &ControlMsg::PairInit {
            eph_pub: init_eph.public,
            salt,
            device_id: identity.device_id(),
            static_pub: identity.public_bytes(),
            hostname: local.hostname.clone(),
        },
    )?;

    let (resp_eph_pub, resp_mac, resp_id, resp_static) = match recv_plain(stream)? {
        ControlMsg::PairChallenge {
            eph_pub,
            mac,
            device_id,
            static_pub,
            ..
        } => (eph_pub, mac, device_id, static_pub),
        ControlMsg::PairReject { reason } => {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected message during PairChallenge",
            ));
        }
    };

    let dh_eph = init_eph.diffie_hellman(&resp_eph_pub);
    let pair_key = derive_pairing_key(&dh_eph, &salt, pin);
    let expected_resp_mac = compute_pairing_mac(
        &pair_key,
        b"resp",
        &identity.device_id(),
        &identity.public_bytes(),
        &init_eph.public,
        &resp_id,
        &resp_static,
        &resp_eph_pub,
    );
    if !ct_eq_32(&resp_mac, &expected_resp_mac) {
        let _ = send_plain(
            stream,
            &ControlMsg::PairReject {
                reason: "PIN mismatch".into(),
            },
        );
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "pairing PIN verification failed",
        ));
    }

    let init_mac = compute_pairing_mac(
        &pair_key,
        b"init",
        &identity.device_id(),
        &identity.public_bytes(),
        &init_eph.public,
        &resp_id,
        &resp_static,
        &resp_eph_pub,
    );
    send_plain(stream, &ControlMsg::PairConfirm { mac: init_mac })?;

    let cipher = SessionCipher::from_shared_secrets(
        identity,
        &resp_static,
        &init_eph,
        &resp_eph_pub,
        true,
    );
    Ok((peer, cipher))
}

/// Responder verifies PIN pairing and returns `(peer_info, SessionCipher)`.
pub fn pair_as_responder(
    stream: &mut TcpStream,
    identity: &IdentityKeypair,
    local: &LocalCaps,
    pin: &str,
) -> io::Result<(PeerHandshakeInfo, SessionCipher)> {
    let peer = exchange_hello(stream, identity, local, false)?;
    let (init_eph_pub, salt, init_id, init_static) = match recv_plain(stream)? {
        ControlMsg::PairInit {
            eph_pub,
            salt,
            device_id,
            static_pub,
            ..
        } => (eph_pub, salt, device_id, static_pub),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected PairInit",
            ));
        }
    };

    let resp_eph = EphemeralKeypair::generate();
    let dh_eph = resp_eph.diffie_hellman(&init_eph_pub);
    let pair_key = derive_pairing_key(&dh_eph, &salt, pin);
    let resp_mac = compute_pairing_mac(
        &pair_key,
        b"resp",
        &init_id,
        &init_static,
        &init_eph_pub,
        &identity.device_id(),
        &identity.public_bytes(),
        &resp_eph.public,
    );
    send_plain(
        stream,
        &ControlMsg::PairChallenge {
            eph_pub: resp_eph.public,
            mac: resp_mac,
            device_id: identity.device_id(),
            static_pub: identity.public_bytes(),
            hostname: local.hostname.clone(),
        },
    )?;

    match recv_plain(stream)? {
        ControlMsg::PairConfirm { mac } => {
            let expected = compute_pairing_mac(
                &pair_key,
                b"init",
                &init_id,
                &init_static,
                &init_eph_pub,
                &identity.device_id(),
                &identity.public_bytes(),
                &resp_eph.public,
            );
            if !ct_eq_32(&mac, &expected) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "initiator pairing MAC mismatch",
                ));
            }
        }
        ControlMsg::PairReject { reason } => {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected PairConfirm",
            ));
        }
    }

    let cipher = SessionCipher::from_shared_secrets(
        identity,
        &init_static,
        &resp_eph,
        &init_eph_pub,
        false,
    );
    Ok((peer, cipher))
}

/// Fast 1-RTT reconnect for already-paired peers.
pub fn auth_session_initiator(
    stream: &mut TcpStream,
    identity: &IdentityKeypair,
    local: &LocalCaps,
    trusted_peer_static: &[u8; 32],
) -> io::Result<(PeerHandshakeInfo, SessionCipher)> {
    let peer = exchange_hello(stream, identity, local, true)?;
    if peer.static_pub != *trusted_peer_static {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "untrusted peer static key",
        ));
    }
    let eph = EphemeralKeypair::generate();
    let nonce: [u8; 16] = random_bytes();
    let mac = identity.sign_session_mac(&peer.static_pub, &eph.public, &nonce, b"dt-auth-init");
    send_plain(
        stream,
        &ControlMsg::AuthSessionInit {
            eph_pub: eph.public,
            nonce,
            mac,
        },
    )?;

    let (peer_eph, peer_nonce, peer_mac) = match recv_plain(stream)? {
        ControlMsg::AuthSessionAck {
            eph_pub,
            nonce,
            mac,
        } => (eph_pub, nonce, mac),
        ControlMsg::PairReject { reason } => {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected AuthSessionAck",
            ));
        }
    };
    let expected =
        identity.sign_session_mac(&peer.static_pub, &peer_eph, &peer_nonce, b"dt-auth-ack");
    if !ct_eq_32(&peer_mac, &expected) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "peer auth MAC failed",
        ));
    }
    let cipher = SessionCipher::from_shared_secrets(identity, &peer.static_pub, &eph, &peer_eph, true);
    Ok((peer, cipher))
}

pub fn auth_session_responder<F>(
    stream: &mut TcpStream,
    identity: &IdentityKeypair,
    local: &LocalCaps,
    is_trusted: F,
) -> io::Result<(PeerHandshakeInfo, SessionCipher)>
where
    F: FnOnce(&[u8; 16], &[u8; 32]) -> bool,
{
    let peer = exchange_hello(stream, identity, local, false)?;
    if !is_trusted(&peer.device_id, &peer.static_pub) {
        let _ = send_plain(
            stream,
            &ControlMsg::PairReject {
                reason: "device not paired".into(),
            },
        );
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unpaired peer attempted session",
        ));
    }

    let (peer_eph, peer_nonce, peer_mac) = match recv_plain(stream)? {
        ControlMsg::AuthSessionInit {
            eph_pub,
            nonce,
            mac,
        } => (eph_pub, nonce, mac),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected AuthSessionInit",
            ));
        }
    };

    let expected =
        identity.sign_session_mac(&peer.static_pub, &peer_eph, &peer_nonce, b"dt-auth-init");
    if !ct_eq_32(&peer_mac, &expected) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "initiator auth MAC failed",
        ));
    }

    let eph = EphemeralKeypair::generate();
    let nonce: [u8; 16] = random_bytes();
    let mac = identity.sign_session_mac(&peer.static_pub, &eph.public, &nonce, b"dt-auth-ack");
    send_plain(
        stream,
        &ControlMsg::AuthSessionAck {
            eph_pub: eph.public,
            nonce,
            mac,
        },
    )?;

    let cipher =
        SessionCipher::from_shared_secrets(identity, &peer.static_pub, &eph, &peer_eph, false);
    Ok((peer, cipher))
}
