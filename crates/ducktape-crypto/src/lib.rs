use chacha20poly1305::{
    ChaCha20Poly1305, Key, Nonce,
    aead::{AeadInPlace, KeyInit},
};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand::RngCore;
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use std::fmt;
use x25519_dalek::{PublicKey, StaticSecret};

type HmacSha256 = Hmac<Sha256>;

pub const AEAD_TAG_LEN: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    BufferTooSmall,
    AuthFailed,
    ReplayDetected,
    InvalidMac,
    InvalidInput,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooSmall => write!(f, "output buffer too small"),
            Self::AuthFailed => write!(f, "AEAD authentication failed"),
            Self::ReplayDetected => write!(f, "packet sequence replay or too old"),
            Self::InvalidMac => write!(f, "handshake MAC mismatch"),
            Self::InvalidInput => write!(f, "invalid cryptographic input"),
        }
    }
}

impl std::error::Error for CryptoError {}

#[derive(Clone)]
pub struct IdentityKeypair {
    secret: [u8; 32],
    public: [u8; 32],
    device_id: [u8; 16],
}

impl IdentityKeypair {
    pub fn generate() -> Self {
        let mut secret = [0u8; 32];
        OsRng.fill_bytes(&mut secret);
        Self::from_secret_bytes(secret)
    }

    pub fn from_secret_bytes(secret: [u8; 32]) -> Self {
        let sk = StaticSecret::from(secret);
        let pk = PublicKey::from(&sk);
        let public = pk.to_bytes();
        let mut h = Sha256::new();
        h.update(b"ducktape-device-id-v1");
        h.update(public);
        let digest = h.finalize();
        let mut device_id = [0u8; 16];
        device_id.copy_from_slice(&digest[..16]);
        Self {
            secret,
            public,
            device_id,
        }
    }

    pub fn secret_bytes(&self) -> [u8; 32] {
        self.secret
    }

    pub fn public_bytes(&self) -> [u8; 32] {
        self.public
    }

    pub fn device_id(&self) -> [u8; 16] {
        self.device_id
    }

    pub fn fingerprint(&self) -> String {
        format!(
            "{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}",
            self.device_id[0],
            self.device_id[1],
            self.device_id[2],
            self.device_id[3],
            self.device_id[4],
            self.device_id[5],
        )
    }

    pub fn sign_session_mac(
        &self,
        peer_static: &[u8; 32],
        eph_pub: &[u8; 32],
        nonce: &[u8; 16],
        label: &[u8],
    ) -> [u8; 32] {
        let sk = StaticSecret::from(self.secret);
        let pk = PublicKey::from(*peer_static);
        let shared = sk.diffie_hellman(&pk);
        let mut mac = <HmacSha256 as Mac>::new_from_slice(shared.as_bytes()).unwrap();
        mac.update(label);
        mac.update(eph_pub);
        mac.update(nonce);
        mac.finalize().into_bytes().into()
    }
}

pub fn generate_pairing_pin() -> String {
    let mut bytes = [0u8; 4];
    OsRng.fill_bytes(&mut bytes);
    let num = u32::from_le_bytes(bytes) % 1_000_000;
    format!("{num:06}")
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    OsRng.fill_bytes(&mut out);
    out
}

pub struct EphemeralKeypair {
    secret: StaticSecret,
    pub public: [u8; 32],
}

impl EphemeralKeypair {
    pub fn generate() -> Self {
        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        let secret = StaticSecret::from(raw);
        let public = PublicKey::from(&secret).to_bytes();
        Self { secret, public }
    }

    pub fn diffie_hellman(&self, peer_pub: &[u8; 32]) -> [u8; 32] {
        let pk = PublicKey::from(*peer_pub);
        *self.secret.diffie_hellman(&pk).as_bytes()
    }
}

/// Derive pairing verification key bound to both ephemeral DH + PIN + salt.
pub fn derive_pairing_key(
    dh_shared: &[u8; 32],
    salt: &[u8; 16],
    pin: &str,
) -> [u8; 32] {
    let mut full_salt = Vec::with_capacity(16 + pin.len());
    full_salt.extend_from_slice(salt);
    full_salt.extend_from_slice(pin.trim().as_bytes());
    let hk = Hkdf::<Sha256>::new(Some(&full_salt), dh_shared);
    let mut okm = [0u8; 32];
    hk.expand(b"ducktape-pair-mac-v1", &mut okm).unwrap();
    okm
}

#[allow(clippy::too_many_arguments)]
pub fn compute_pairing_mac(
    pair_key: &[u8; 32],
    role_tag: &[u8],
    init_id: &[u8; 16],
    init_static: &[u8; 32],
    init_eph: &[u8; 32],
    resp_id: &[u8; 16],
    resp_static: &[u8; 32],
    resp_eph: &[u8; 32],
) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(pair_key).unwrap();
    mac.update(role_tag);
    mac.update(init_id);
    mac.update(init_static);
    mac.update(init_eph);
    mac.update(resp_id);
    mac.update(resp_static);
    mac.update(resp_eph);
    mac.finalize().into_bytes().into()
}

pub fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// 64-bit sliding window replay guard (RFC 6479 style).
#[derive(Clone, Debug)]
pub struct ReplayWindow {
    initialized: bool,
    highest: u64,
    bitmap: u64,
}

impl Default for ReplayWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self {
            initialized: false,
            highest: 0,
            bitmap: 0,
        }
    }

    /// Read-only check so unauthenticated forged packets never advance `highest`.
    pub fn check_candidate(&self, seq: u64) -> bool {
        if !self.initialized {
            return true;
        }
        if seq > self.highest {
            return true;
        }
        let diff = self.highest - seq;
        if diff >= 64 {
            return false;
        }
        (self.bitmap & (1u64 << diff)) == 0
    }

    /// Commit sequence number strictly AFTER AEAD authentication succeeds.
    pub fn accept(&mut self, seq: u64) {
        if !self.initialized {
            self.initialized = true;
            self.highest = seq;
            self.bitmap = 1;
            return;
        }
        if seq > self.highest {
            let shift = seq - self.highest;
            self.bitmap = if shift >= 64 {
                1
            } else {
                (self.bitmap << shift) | 1
            };
            self.highest = seq;
        } else {
            let diff = self.highest - seq;
            if diff < 64 {
                self.bitmap |= 1u64 << diff;
            }
        }
    }
}

pub struct SessionCipher {
    tx_key: [u8; 32],
    rx_key: [u8; 32],
    tx: ChaCha20Poly1305,
    rx: ChaCha20Poly1305,
    replay: ReplayWindow,
    tx_seq: u64,
}

impl Clone for SessionCipher {
    fn clone(&self) -> Self {
        Self {
            tx_key: self.tx_key,
            rx_key: self.rx_key,
            tx: self.tx.clone(),
            rx: self.rx.clone(),
            replay: ReplayWindow::new(),
            tx_seq: 1,
        }
    }
}

impl SessionCipher {
    /// Derive directional ChaCha20-Poly1305 keys from ephemeral + static shared secrets.
    pub fn from_shared_secrets(
        local_static: &IdentityKeypair,
        peer_static: &[u8; 32],
        local_eph: &EphemeralKeypair,
        peer_eph: &[u8; 32],
        is_initiator: bool,
    ) -> Self {
        let sk = StaticSecret::from(local_static.secret);
        let static_dh = sk.diffie_hellman(&PublicKey::from(*peer_static));
        let eph_dh = local_eph.diffie_hellman(peer_eph);

        let mut ikm = [0u8; 64];
        ikm[..32].copy_from_slice(static_dh.as_bytes());
        ikm[32..].copy_from_slice(&eph_dh);

        let hk = Hkdf::<Sha256>::new(Some(b"ducktape-session-salt-v1"), &ikm);
        let mut init_to_resp = [0u8; 32];
        let mut resp_to_init = [0u8; 32];
        hk.expand(b"ducktape-c2s-key", &mut init_to_resp).unwrap();
        hk.expand(b"ducktape-s2c-key", &mut resp_to_init).unwrap();

        let (tx_raw, rx_raw) = if is_initiator {
            (init_to_resp, resp_to_init)
        } else {
            (resp_to_init, init_to_resp)
        };

        Self {
            tx_key: tx_raw,
            rx_key: rx_raw,
            tx: ChaCha20Poly1305::new(Key::from_slice(&tx_raw)),
            rx: ChaCha20Poly1305::new(Key::from_slice(&rx_raw)),
            replay: ReplayWindow::new(),
            tx_seq: 1,
        }
    }

    /// Derive an independent sub-cipher for a dedicated flow (e.g. `b"input"`, `b"video"`, `b"ctrl"`),
    /// ensuring distinct 256-bit keys and zero `(key, nonce)` reuse across concurrent UDP/TCP channels.
    pub fn derive_channel(&self, label: &[u8]) -> Self {
        let mut h_tx = Sha256::new();
        h_tx.update(b"dt-chan");
        h_tx.update(label);
        h_tx.update(self.tx_key);
        let tx_raw: [u8; 32] = h_tx.finalize().into();

        let mut h_rx = Sha256::new();
        h_rx.update(b"dt-chan");
        h_rx.update(label);
        h_rx.update(self.rx_key);
        let rx_raw: [u8; 32] = h_rx.finalize().into();

        Self {
            tx_key: tx_raw,
            rx_key: rx_raw,
            tx: ChaCha20Poly1305::new(Key::from_slice(&tx_raw)),
            rx: ChaCha20Poly1305::new(Key::from_slice(&rx_raw)),
            replay: ReplayWindow::new(),
            tx_seq: 1,
        }
    }

    pub fn next_tx_seq(&mut self) -> u64 {
        let s = self.tx_seq;
        self.tx_seq = self.tx_seq.wrapping_add(1);
        s
    }

    #[inline]
    fn make_nonce(seq: u64) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[4..12].copy_from_slice(&seq.to_le_bytes());
        n
    }

    /// Zero-allocation UDP/packet sealing: writes `[seq_le: 8B][ciphertext][tag: 16B]`.
    pub fn seal_with_seq(
        &self,
        seq: u64,
        aad: &[u8],
        plaintext: &[u8],
        out: &mut [u8],
    ) -> Result<usize, CryptoError> {
        let needed = 8 + plaintext.len() + AEAD_TAG_LEN;
        if out.len() < needed {
            return Err(CryptoError::BufferTooSmall);
        }
        out[0..8].copy_from_slice(&seq.to_le_bytes());
        let body = &mut out[8..8 + plaintext.len()];
        body.copy_from_slice(plaintext);

        let nonce = Self::make_nonce(seq);
        let tag = self
            .tx
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), aad, body)
            .map_err(|_| CryptoError::AuthFailed)?;
        out[8 + plaintext.len()..needed].copy_from_slice(tag.as_slice());
        Ok(needed)
    }

    pub fn seal_next(&mut self, aad: &[u8], plaintext: &[u8], out: &mut [u8]) -> Result<usize, CryptoError> {
        let seq = self.next_tx_seq();
        self.seal_with_seq(seq, aad, plaintext, out)
    }

    /// Zero-allocation UDP/packet opening with replay check committed strictly after AEAD tag passes.
    pub fn open_packet(
        &mut self,
        aad: &[u8],
        packet: &[u8],
        out: &mut [u8],
    ) -> Result<usize, CryptoError> {
        if packet.len() < 8 + AEAD_TAG_LEN {
            return Err(CryptoError::BufferTooSmall);
        }
        let seq = u64::from_le_bytes(packet[0..8].try_into().unwrap());
        if !self.replay.check_candidate(seq) {
            return Err(CryptoError::ReplayDetected);
        }
        let ct_len = packet.len() - 8 - AEAD_TAG_LEN;
        if out.len() < ct_len {
            return Err(CryptoError::BufferTooSmall);
        }
        let body = &mut out[..ct_len];
        body.copy_from_slice(&packet[8..8 + ct_len]);
        let tag = &packet[8 + ct_len..];
        let nonce = Self::make_nonce(seq);

        self.rx
            .decrypt_in_place_detached(Nonce::from_slice(&nonce), aad, body, tag.into())
            .map_err(|_| CryptoError::AuthFailed)?;

        self.replay.accept(seq);
        Ok(ct_len)
    }

    /// Open ordered stream frame (TCP) where sequence is implicit or monotonic without sliding window drops.
    pub fn seal_vec(&mut self, aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 8 + plaintext.len() + AEAD_TAG_LEN];
        let n = self.seal_next(aad, plaintext, &mut out).unwrap();
        out.truncate(n);
        out
    }

    pub fn open_vec(&mut self, aad: &[u8], packet: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if packet.len() < 8 + AEAD_TAG_LEN {
            return Err(CryptoError::BufferTooSmall);
        }
        let mut out = vec![0u8; packet.len() - 8 - AEAD_TAG_LEN];
        let n = self.open_packet(aad, packet, &mut out)?;
        out.truncate(n);
        Ok(out)
    }
}

pub fn sha256_hash(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_key_matches_and_rejects_wrong_pin() {
        let init_id = IdentityKeypair::generate();
        let resp_id = IdentityKeypair::generate();
        let init_eph = EphemeralKeypair::generate();
        let resp_eph = EphemeralKeypair::generate();
        let salt = [7u8; 16];

        let k1 = derive_pairing_key(&init_eph.diffie_hellman(&resp_eph.public), &salt, "482910");
        let k2 = derive_pairing_key(&resp_eph.diffie_hellman(&init_eph.public), &salt, "482910");
        let k_bad = derive_pairing_key(&resp_eph.diffie_hellman(&init_eph.public), &salt, "482911");

        let mac1 = compute_pairing_mac(
            &k1,
            b"resp",
            &init_id.device_id(),
            &init_id.public_bytes(),
            &init_eph.public,
            &resp_id.device_id(),
            &resp_id.public_bytes(),
            &resp_eph.public,
        );
        let mac2 = compute_pairing_mac(
            &k2,
            b"resp",
            &init_id.device_id(),
            &init_id.public_bytes(),
            &init_eph.public,
            &resp_id.device_id(),
            &resp_id.public_bytes(),
            &resp_eph.public,
        );
        let mac_bad = compute_pairing_mac(
            &k_bad,
            b"resp",
            &init_id.device_id(),
            &init_id.public_bytes(),
            &init_eph.public,
            &resp_id.device_id(),
            &resp_id.public_bytes(),
            &resp_eph.public,
        );

        assert!(ct_eq_32(&mac1, &mac2));
        assert!(!ct_eq_32(&mac1, &mac_bad));
    }

    #[test]
    fn cipher_encrypt_decrypt_and_replay_window() {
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
        let mut rx = SessionCipher::from_shared_secrets(
            &b_id,
            &a_id.public_bytes(),
            &b_eph,
            &a_eph.public,
            false,
        );

        let mut pkt1 = [0u8; 128];
        let n1 = tx.seal_with_seq(10, b"hdr", b"hello-10", &mut pkt1).unwrap();
        let mut pkt2 = [0u8; 128];
        let n2 = tx.seal_with_seq(12, b"hdr", b"hello-12", &mut pkt2).unwrap();
        let mut pkt3 = [0u8; 128];
        let n3 = tx.seal_with_seq(11, b"hdr", b"hello-11", &mut pkt3).unwrap();

        let mut out = [0u8; 128];
        // Out of order arrival: 12 then 11 then 10
        assert_eq!(rx.open_packet(b"hdr", &pkt2[..n2], &mut out).unwrap(), 8);
        assert_eq!(&out[..8], b"hello-12");
        assert_eq!(rx.open_packet(b"hdr", &pkt3[..n3], &mut out).unwrap(), 8);
        assert_eq!(&out[..8], b"hello-11");
        assert_eq!(rx.open_packet(b"hdr", &pkt1[..n1], &mut out).unwrap(), 8);
        assert_eq!(&out[..8], b"hello-10");

        // Duplicate replay rejected
        assert_eq!(
            rx.open_packet(b"hdr", &pkt3[..n3], &mut out),
            Err(CryptoError::ReplayDetected)
        );

        // Forged high-seq packet must fail AuthFailed and NOT advance window
        let mut forged = [0u8; 128];
        let nf = tx.seal_with_seq(9999, b"hdr", b"forged", &mut forged).unwrap();
        forged[nf - 1] ^= 0xFF;
        assert_eq!(
            rx.open_packet(b"hdr", &forged[..nf], &mut out),
            Err(CryptoError::AuthFailed)
        );

        // Legitimate packet seq 13 still accepted!
        let mut pkt4 = [0u8; 128];
        let n4 = tx.seal_with_seq(13, b"hdr", b"hello-13", &mut pkt4).unwrap();
        assert_eq!(rx.open_packet(b"hdr", &pkt4[..n4], &mut out).unwrap(), 8);

        // Derived channel keys are independent across flows
        let mut ch_in_tx = tx.derive_channel(b"input");
        let mut ch_in_rx = rx.derive_channel(b"input");
        let mut ch_vid_rx = rx.derive_channel(b"video");
        let mut sealed = [0u8; 64];
        let sn = ch_in_tx.seal_next(b"dt-in", b"click", &mut sealed).unwrap();
        assert_eq!(ch_in_rx.open_packet(b"dt-in", &sealed[..sn], &mut out).unwrap(), 5);
        assert_eq!(
            ch_vid_rx.open_packet(b"dt-in", &sealed[..sn], &mut out),
            Err(CryptoError::AuthFailed)
        );
    }
}
