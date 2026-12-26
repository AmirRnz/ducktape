use ducktape_crypto::IdentityKeypair;
use ducktape_protocol::{
    DEFAULT_CONTROL_PORT, DEFAULT_DISCOVERY_PORT, DEFAULT_INPUT_PORT, DEFAULT_VIDEO_PORT,
    DeviceRole, MonitorEdge,
};
use ducktape_video::CodecPreference;
use serde::{Deserialize, Serialize};
use std::fs;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayMode {
    SeamlessWindow,
    ExtendedMonitor,
}

fn default_display_mode() -> DisplayMode {
    DisplayMode::SeamlessWindow
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairedPeer {
    pub device_id_hex: String,
    pub hostname: String,
    pub static_pub_hex: String,
    pub last_ip: Option<String>,
    #[serde(default = "default_true")]
    pub auto_connect: bool,
    #[serde(default)]
    pub last_connected_ts: u64,
}

impl PairedPeer {
    pub fn device_id(&self) -> Option<[u8; 16]> {
        let bytes = decode_hex(&self.device_id_hex)?;
        bytes.try_into().ok()
    }

    pub fn static_pub(&self) -> Option<[u8; 32]> {
        let bytes = decode_hex(&self.static_pub_hex)?;
        bytes.try_into().ok()
    }

    pub fn last_ipv4(&self) -> Option<Ipv4Addr> {
        self.last_ip.as_deref()?.parse().ok()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppConfig {
    pub role: String, // "server" or "client" (legacy aliases: "pc_host", "laptop_client")
    pub hostname: String,
    pub secret_key_hex: String,
    pub discovery_port: u16,
    pub control_port: u16,
    pub input_port: u16,
    pub video_port: u16,
    #[serde(alias = "laptop_edge")]
    pub client_edge: MonitorEdge,
    pub vertical_offset_px: i32,
    pub edge_resistance_px: i32,
    pub corner_deadzone_px: i32,
    pub input_rate_hz: u32,
    pub game_mode_rel: bool,
    pub wifi_shield: bool,
    pub clipboard_sync: bool,
    pub smart_sleep_vdd: bool,
    pub codec_mode: CodecPreference,
    pub fec_percent: u8,
    pub target_bitrate_mbps: u32,
    pub preferred_virtual_monitor: String,
    pub peer_ip_override: String,
    pub auto_start: bool,
    #[serde(default = "default_true")]
    pub auto_connect: bool,
    #[serde(default = "default_display_mode")]
    pub display_mode: DisplayMode,
    pub paired_peers: Vec<PairedPeer>,
}

impl AppConfig {
    pub fn config_dir() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("DuckTape")
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.toml")
    }

    pub fn default_hostname() -> String {
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "DuckTape-PC".into())
    }

    pub fn load_or_create() -> Self {
        let path = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(cfg) = toml::from_str::<Self>(&raw)
        {
            return cfg;
        }
        let id = IdentityKeypair::generate();
        let cfg = Self {
            role: "server".into(),
            hostname: Self::default_hostname(),
            secret_key_hex: encode_hex(&id.secret_bytes()),
            discovery_port: DEFAULT_DISCOVERY_PORT,
            control_port: DEFAULT_CONTROL_PORT,
            input_port: DEFAULT_INPUT_PORT,
            video_port: DEFAULT_VIDEO_PORT,
            client_edge: MonitorEdge::Right,
            vertical_offset_px: 0,
            edge_resistance_px: 8,
            corner_deadzone_px: 48,
            input_rate_hz: 250,
            game_mode_rel: false,
            wifi_shield: true,
            clipboard_sync: true,
            smart_sleep_vdd: true,
            codec_mode: CodecPreference::AutoHybrid,
            fec_percent: 15,
            target_bitrate_mbps: 10,
            preferred_virtual_monitor: String::new(),
            peer_ip_override: String::new(),
            auto_start: false,
            auto_connect: true,
            display_mode: DisplayMode::SeamlessWindow,
            paired_peers: Vec::new(),
        };
        let _ = cfg.save();
        cfg
    }

    pub fn save(&self) -> Result<(), String> {
        let dir = Self::config_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("create config dir: {e}"))?;
        let data = toml::to_string_pretty(self).map_err(|e| format!("serialize config: {e}"))?;
        let path = Self::config_path();
        let tmp = dir.join("config.toml.tmp");
        fs::write(&tmp, data).map_err(|e| format!("write tmp config: {e}"))?;
        fs::rename(&tmp, &path).map_err(|e| format!("rename config: {e}"))?;
        Ok(())
    }

    /// Save settings while preserving any peers newly persisted on disk by the daemon.
    pub fn save_preserving_peers(&self) -> Result<(), String> {
        let mut merged = self.clone();
        if let Ok(raw) = fs::read_to_string(Self::config_path())
            && let Ok(disk) = toml::from_str::<Self>(&raw)
            && !disk.paired_peers.is_empty()
        {
            merged.paired_peers = disk.paired_peers;
        }
        merged.save()
    }

    pub fn identity(&self) -> IdentityKeypair {
        if let Some(bytes) = decode_hex(&self.secret_key_hex)
            && bytes.len() == 32
        {
            let arr: [u8; 32] = bytes.try_into().unwrap();
            return IdentityKeypair::from_secret_bytes(arr);
        }
        IdentityKeypair::generate()
    }

    pub fn device_role(&self) -> DeviceRole {
        if self.role.eq_ignore_ascii_case("client")
            || self.role.eq_ignore_ascii_case("laptop_client")
        {
            DeviceRole::Client
        } else {
            DeviceRole::Server
        }
    }

    pub fn is_client(&self) -> bool {
        self.device_role() == DeviceRole::Client
    }

    pub fn upsert_peer(
        &mut self,
        device_id: [u8; 16],
        static_pub: [u8; 32],
        hostname: String,
        ip: Option<Ipv4Addr>,
    ) {
        let did_hex = encode_hex(&device_id);
        let pub_hex = encode_hex(&static_pub);
        let ip_str = ip.map(|i| i.to_string());
        let now = unix_now_secs();
        if let Some(existing) = self
            .paired_peers
            .iter_mut()
            .find(|p| p.device_id_hex == did_hex)
        {
            existing.hostname = hostname;
            existing.static_pub_hex = pub_hex;
            existing.last_connected_ts = now;
            if ip_str.is_some() {
                existing.last_ip = ip_str;
            }
        } else {
            self.paired_peers.push(PairedPeer {
                device_id_hex: did_hex,
                hostname,
                static_pub_hex: pub_hex,
                last_ip: ip_str,
                auto_connect: true,
                last_connected_ts: now,
            });
        }
    }

    pub fn remove_peer(&mut self, device_id_hex: &str) -> bool {
        let before = self.paired_peers.len();
        self.paired_peers
            .retain(|p| !p.device_id_hex.eq_ignore_ascii_case(device_id_hex));
        self.paired_peers.len() != before
    }

    pub fn primary_peer(&self) -> Option<&PairedPeer> {
        self.paired_peers.first()
    }
}

pub fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let t = s.trim();
    if !t.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(t.len() / 2);
    for i in (0..t.len()).step_by(2) {
        out.push(u8::from_str_radix(&t[i..i + 2], 16).ok()?);
    }
    Some(out)
}
