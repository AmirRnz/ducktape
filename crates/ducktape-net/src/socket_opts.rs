use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::NetworkManagement::QoS::{
    QOS_NON_ADAPTIVE_FLOW, QOSAddSocketToFlow, QOSCloseHandle, QOSCreateHandle,
    QOSRemoveSocketFromFlow, QOSTrafficTypeAudioVideo, QOSTrafficTypeVoice, QOS_VERSION,
};
use windows::Win32::Networking::WinSock::{
    AF_INET, IN_ADDR, SIO_UDP_CONNRESET, SOCKADDR, SOCKADDR_IN, SOCKET, WSAIoctl,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW,
    GetCurrentProcess, GetCurrentThread, HIGH_PRIORITY_CLASS, INFINITE,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetPriorityClass,
    SetProcessInformation, SetThreadPriority, SetWaitableTimerEx, THREAD_PRIORITY_HIGHEST,
    THREAD_PRIORITY_TIME_CRITICAL, TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows::core::PCWSTR;

/// Prevent Windows from killing blocking UDP recv_from with WSAECONNRESET (10054)
/// when an ICMP Port Unreachable arrives from a restarting peer.
pub fn disable_udp_connreset(sock: &UdpSocket) -> io::Result<()> {
    let raw = SOCKET(sock.as_raw_socket() as usize);
    let mut enable: u32 = 0; // FALSE
    let mut bytes_returned: u32 = 0;
    let res = unsafe {
        WSAIoctl(
            raw,
            SIO_UDP_CONNRESET,
            Some((&mut enable as *mut u32).cast()),
            std::mem::size_of::<u32>() as u32,
            None,
            0,
            &mut bytes_returned,
            None,
            None,
        )
    };
    if res == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn tune_udp_socket(
    sock: &UdpSocket,
    send_buf: usize,
    recv_buf: usize,
    snd_timeout_ms: Option<u64>,
    rcv_timeout_ms: Option<u64>,
) -> io::Result<()> {
    let _ = disable_udp_connreset(sock);
    let s2 = socket2::SockRef::from(sock);
    let _ = s2.set_send_buffer_size(send_buf);
    let _ = s2.set_recv_buffer_size(recv_buf);
    if let Some(ms) = snd_timeout_ms {
        sock.set_write_timeout(Some(Duration::from_millis(ms)))?;
    }
    if let Some(ms) = rcv_timeout_ms {
        sock.set_read_timeout(Some(Duration::from_millis(ms)))?;
    }
    Ok(())
}

pub fn tune_tcp_stream(stream: &TcpStream) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    Ok(())
}

/// Opt out of Windows 11 background timer resolution throttling so 1ms timers
/// continue firing accurately even when DuckTape has no foreground window.
pub fn opt_out_win11_timer_throttling() {
    unsafe {
        let mut state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&mut state as *mut PROCESS_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

/// Raise DuckTape process priority so background AV/OS tasks do not preempt real-time input.
pub fn boost_process_priority() {
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
    }
}

pub struct HighResTimer {
    handle: HANDLE,
}

unsafe impl Send for HighResTimer {}

impl HighResTimer {
    pub fn new() -> Option<Self> {
        unsafe {
            let handle = CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .ok()?;
            if handle.is_invalid() {
                return None;
            }
            Some(Self { handle })
        }
    }

    pub fn sleep_us(&self, us: u64) {
        if us == 0 {
            return;
        }
        // Negative relative due time in 100ns units
        let due_time: i64 = -((us as i64) * 10);
        unsafe {
            if SetWaitableTimerEx(self.handle, &due_time, 0, None, None, None, 0).is_ok() {
                let _ = WaitForSingleObject(self.handle, INFINITE);
            } else {
                std::thread::sleep(Duration::from_micros(us));
            }
        }
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

pub fn sleep_precise_us(timer: Option<&HighResTimer>, us: u64) {
    if let Some(t) = timer {
        t.sleep_us(us);
    } else {
        std::thread::sleep(Duration::from_micros(us));
    }
}

pub struct BoostThreadGuard {
    mmcss_handle: Option<HANDLE>,
}

impl BoostThreadGuard {
    pub fn new(task_name: &str, time_critical: bool) -> Self {
        let wide: Vec<u16> = task_name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut task_idx = 0u32;
        let mmcss_handle = unsafe {
            AvSetMmThreadCharacteristicsW(PCWSTR(wide.as_ptr()), &mut task_idx).ok()
        };
        unsafe {
            let prio = if time_critical {
                THREAD_PRIORITY_TIME_CRITICAL
            } else {
                THREAD_PRIORITY_HIGHEST
            };
            let _ = SetThreadPriority(GetCurrentThread(), prio);
        }
        Self { mmcss_handle }
    }
}

impl Drop for BoostThreadGuard {
    fn drop(&mut self) {
        if let Some(h) = self.mmcss_handle.take() {
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum QosClass {
    Voice,
    AudioVideo,
}

pub struct QosFlowGuard {
    qos_handle: HANDLE,
    flow_id: u32,
    socket: SOCKET,
}

unsafe impl Send for QosFlowGuard {}

impl QosFlowGuard {
    /// Attach Windows qWAVE WMM flow (best-effort; silently skips if qWAVE disabled).
    pub fn attach(sock: &UdpSocket, dest: SocketAddr, class: QosClass) -> Option<Self> {
        let IpAddr::V4(v4) = dest.ip() else {
            return None;
        };
        let version = QOS_VERSION {
            MajorVersion: 1,
            MinorVersion: 0,
        };
        let mut qos_handle = HANDLE::default();
        unsafe {
            if !QOSCreateHandle(&version, &mut qos_handle).as_bool() {
                return None;
            }
            let mut sin = SOCKADDR_IN {
                sin_family: AF_INET,
                sin_port: dest.port().to_be(),
                sin_addr: IN_ADDR {
                    S_un: windows::Win32::Networking::WinSock::IN_ADDR_0 {
                        S_addr: u32::from_ne_bytes(v4.octets()),
                    },
                },
                ..Default::default()
            };
            let traffic = match class {
                QosClass::Voice => QOSTrafficTypeVoice,
                QosClass::AudioVideo => QOSTrafficTypeAudioVideo,
            };
            let socket = SOCKET(sock.as_raw_socket() as usize);
            let mut flow_id = 0u32;
            if !QOSAddSocketToFlow(
                qos_handle,
                socket,
                Some((&mut sin as *mut SOCKADDR_IN).cast::<SOCKADDR>()),
                traffic,
                Some(QOS_NON_ADAPTIVE_FLOW),
                &mut flow_id,
            )
            .as_bool()
            {
                let _ = QOSCloseHandle(qos_handle);
                return None;
            }
            Some(Self {
                qos_handle,
                flow_id,
                socket,
            })
        }
    }
}

impl Drop for QosFlowGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = QOSRemoveSocketFromFlow(
                self.qos_handle,
                Some(self.socket),
                self.flow_id,
                Some(0),
            );
            let _ = QOSCloseHandle(self.qos_handle);
        }
    }
}
