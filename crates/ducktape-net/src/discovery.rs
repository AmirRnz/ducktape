use ducktape_protocol::{
    DEFAULT_DISCOVERY_PORT, DeviceRole, DiscoveryBeacon, MULTICAST_ADDR_V4, PROTO_VERSION,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::ffi::c_void;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, HANDLE, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, GAA_FLAG_INCLUDE_PREFIX, GetAdaptersAddresses,
    IP_ADAPTER_ADDRESSES_LH, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, NotifyIpInterfaceChange,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
const IF_TYPE_IEEE80211: u32 = 71;

#[derive(Clone, Debug)]
pub struct PhysicalAdapter {
    pub name: String,
    pub ip: Ipv4Addr,
    pub mask: Ipv4Addr,
    pub broadcast: Ipv4Addr,
    pub is_wifi: bool,
}

fn wide_ptr_to_string(ptr: windows::core::PWSTR) -> String {
    if ptr.0.is_null() {
        return String::new();
    }
    unsafe {
        let mut len = 0usize;
        while *ptr.0.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr.0, len))
    }
}

fn is_virtual_adapter_desc(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("hyper-v")
        || lower.contains("vethernet")
        || lower.contains("virtual")
        || lower.contains("vmware")
        || lower.contains("vbox")
        || lower.contains("wsl")
        || lower.contains("tailscale")
        || lower.contains("wireguard")
        || lower.contains("zerotier")
        || lower.contains("loopback")
        || lower.contains("tap-windows")
        || lower.contains("wintun")
        || lower.contains("radmin")
        || lower.contains("hamachi")
}

pub fn enumerate_physical_ipv4_adapters() -> Vec<PhysicalAdapter> {
    let mut result = Vec::new();
    let mut size: u32 = 16 * 1024;
    let mut buf = vec![0u8; size as usize];

    for _ in 0..3 {
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                GAA_FLAG_INCLUDE_PREFIX,
                None,
                Some(buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()),
                &mut size,
            )
        };
        if ret == ERROR_BUFFER_OVERFLOW.0 {
            buf.resize(size as usize, 0);
            continue;
        }
        if ret != NO_ERROR.0 {
            return result;
        }
        break;
    }

    let mut cur = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !cur.is_null() {
        unsafe {
            let addr = &*cur;
            let is_eth = addr.IfType == IF_TYPE_ETHERNET_CSMACD;
            let is_wifi = addr.IfType == IF_TYPE_IEEE80211;
            if (is_eth || is_wifi) && addr.OperStatus == IfOperStatusUp {
                let friendly = wide_ptr_to_string(addr.FriendlyName);
                let desc = wide_ptr_to_string(addr.Description);
                if !is_virtual_adapter_desc(&friendly) && !is_virtual_adapter_desc(&desc) {
                    let mut ua = addr.FirstUnicastAddress;
                    while !ua.is_null() {
                        let u = &*ua;
                        if !u.Address.lpSockaddr.is_null()
                            && (*u.Address.lpSockaddr).sa_family == AF_INET
                        {
                            let sin = &*(u.Address.lpSockaddr.cast::<SOCKADDR_IN>());
                            let octets = sin.sin_addr.S_un.S_addr.to_ne_bytes();
                            let ip = Ipv4Addr::from(octets);
                            // Ignore link-local APIPA 169.254.0.0/16 and loopback
                            if !ip.is_loopback() && !(octets[0] == 169 && octets[1] == 254) {
                                let prefix = u.OnLinkPrefixLength.min(32);
                                let mask_u32 = if prefix == 0 {
                                    0u32
                                } else {
                                    (!0u32).checked_shl(32 - u32::from(prefix)).unwrap_or(0)
                                };
                                let ip_u32 = u32::from(ip);
                                let bcast_u32 = ip_u32 | !mask_u32;
                                result.push(PhysicalAdapter {
                                    name: if friendly.is_empty() {
                                        desc.clone()
                                    } else {
                                        friendly.clone()
                                    },
                                    ip,
                                    mask: Ipv4Addr::from(mask_u32),
                                    broadcast: Ipv4Addr::from(bcast_u32),
                                    is_wifi,
                                });
                            }
                        }
                        ua = u.Next;
                    }
                }
            }
            cur = addr.Next;
        }
    }
    result
}

pub struct IpChangeNotifier {
    handle: HANDLE,
    flag: Arc<AtomicBool>,
}

impl IpChangeNotifier {
    pub fn register() -> Option<Self> {
        let flag = Arc::new(AtomicBool::new(false));
        let ctx = Arc::into_raw(Arc::clone(&flag)) as *const c_void;
        let mut handle = HANDLE::default();
        let status = unsafe {
            NotifyIpInterfaceChange(
                AF_INET,
                Some(ip_change_callback),
                Some(ctx),
                false,
                &mut handle,
            )
        };
        if status.0 == 0 {
            Some(Self { handle, flag })
        } else {
            unsafe {
                drop(Arc::from_raw(ctx.cast::<AtomicBool>()));
            }
            None
        }
    }

    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }
}

impl Drop for IpChangeNotifier {
    fn drop(&mut self) {
        unsafe {
            let _ = CancelMibChangeNotify2(self.handle);
        }
    }
}

unsafe extern "system" fn ip_change_callback(
    caller_context: *const c_void,
    _row: *const MIB_IPINTERFACE_ROW,
    _notification_type: MIB_NOTIFICATION_TYPE,
) {
    if !caller_context.is_null() {
        let flag = unsafe { &*(caller_context.cast::<AtomicBool>()) };
        flag.store(true, Ordering::Release);
    }
}

#[derive(Clone, Debug)]
pub struct DiscoveredPeer {
    pub ip: Ipv4Addr,
    pub beacon: DiscoveryBeacon,
    pub last_seen: Instant,
    pub confirm_hits: u8,
}

pub fn bind_discovery_socket(port: u16) -> io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    sock.set_broadcast(true)?;
    let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port);
    sock.bind(&addr.into())?;

    let mcast = Ipv4Addr::from(MULTICAST_ADDR_V4);
    let adapters = enumerate_physical_ipv4_adapters();
    if adapters.is_empty() {
        let _ = sock.join_multicast_v4(&mcast, &Ipv4Addr::UNSPECIFIED);
    } else {
        for a in &adapters {
            let _ = sock.join_multicast_v4(&mcast, &a.ip);
        }
    }

    let std_sock: UdpSocket = sock.into();
    let _ = crate::socket_opts::disable_udp_connreset(&std_sock);
    std_sock.set_read_timeout(Some(Duration::from_millis(150)))?;
    Ok(std_sock)
}

pub struct DiscoveryEngine {
    sock: UdpSocket,
    port: u16,
    local_beacon: DiscoveryBeacon,
    beacon_bytes: Vec<u8>,
    cached_peer_ips: Vec<Ipv4Addr>,
    adapters: Vec<PhysicalAdapter>,
    last_adapter_scan: Instant,
    seen: HashMap<[u8; 16], DiscoveredPeer>,
}

impl DiscoveryEngine {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        port: u16,
        role: DeviceRole,
        device_id: [u8; 16],
        pubkey: [u8; 32],
        control_port: u16,
        input_port: u16,
        video_port: u16,
        hostname: String,
        cached_peer_ips: Vec<Ipv4Addr>,
    ) -> io::Result<Self> {
        let p = if port == 0 { DEFAULT_DISCOVERY_PORT } else { port };
        let sock = bind_discovery_socket(p)?;
        let local_beacon = DiscoveryBeacon {
            version: PROTO_VERSION,
            role,
            device_id,
            pubkey,
            control_port,
            input_port,
            video_port,
            hostname,
        };
        let beacon_bytes = local_beacon.encode().unwrap_or_default();
        let adapters = enumerate_physical_ipv4_adapters();
        Ok(Self {
            sock,
            port: p,
            local_beacon,
            beacon_bytes,
            cached_peer_ips,
            adapters,
            last_adapter_scan: Instant::now(),
            seen: HashMap::new(),
        })
    }

    pub fn refresh_adapters(&mut self) {
        self.adapters = enumerate_physical_ipv4_adapters();
        self.last_adapter_scan = Instant::now();
        let mcast = Ipv4Addr::from(MULTICAST_ADDR_V4);
        let s2 = socket2::SockRef::from(&self.sock);
        for a in &self.adapters {
            let _ = s2.join_multicast_v4(&mcast, &a.ip);
        }
    }

    pub fn set_cached_peer_ips(&mut self, ips: Vec<Ipv4Addr>) {
        self.cached_peer_ips = ips;
    }

    /// Broadcast and unicast-probe across physical interfaces and all known peer IPs.
    pub fn send_probes(&mut self) {
        if self.last_adapter_scan.elapsed() > Duration::from_secs(10) {
            self.refresh_adapters();
        }
        // Layer 1: Cached peer unicast probes for all saved peers
        for ip in &self.cached_peer_ips {
            let _ = self
                .sock
                .send_to(&self.beacon_bytes, SocketAddrV4::new(*ip, self.port));
        }
        // Layer 2: Per-physical-adapter directed subnet broadcast
        for a in &self.adapters {
            let _ = self
                .sock
                .send_to(&self.beacon_bytes, SocketAddrV4::new(a.broadcast, self.port));
        }
        // Layer 3: Global broadcast + administrative multicast
        let _ = self.sock.send_to(
            &self.beacon_bytes,
            SocketAddrV4::new(Ipv4Addr::BROADCAST, self.port),
        );
        let _ = self.sock.send_to(
            &self.beacon_bytes,
            SocketAddrV4::new(Ipv4Addr::from(MULTICAST_ADDR_V4), self.port),
        );
    }

    /// Poll incoming beacons until timeout (~150ms) and return any discovered/updated peers.
    pub fn poll_once(&mut self) -> Vec<DiscoveredPeer> {
        let mut buf = [0u8; 512];
        for _ in 0..8 {
            match self.sock.recv_from(&mut buf) {
                Ok((n, SocketAddr::V4(src))) => {
                    let ip = *src.ip();
                    let octets = ip.octets();
                    if ip.is_loopback() || (octets[0] == 169 && octets[1] == 254) {
                        continue;
                    }
                    if let Ok(beacon) = DiscoveryBeacon::decode(&buf[..n]) {
                        if beacon.device_id == self.local_beacon.device_id {
                            continue;
                        }
                        let entry = self
                            .seen
                            .entry(beacon.device_id)
                            .or_insert_with(|| DiscoveredPeer {
                                ip,
                                beacon: beacon.clone(),
                                last_seen: Instant::now(),
                                confirm_hits: 0,
                            });
                        if entry.ip == ip {
                            entry.confirm_hits = entry.confirm_hits.saturating_add(1);
                        } else {
                            // Require 2 probes before switching IP if peer multi-homed
                            if entry.last_seen.elapsed() > Duration::from_secs(2)
                                || entry.confirm_hits == 0
                            {
                                entry.ip = ip;
                                entry.confirm_hits = 1;
                            }
                        }
                        entry.beacon = beacon;
                        entry.last_seen = Instant::now();
                    }
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        self.seen.retain(|_, v| v.last_seen.elapsed() < Duration::from_secs(15));
        self.seen.values().cloned().collect()
    }
}
