use std::ffi::c_void;
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
use windows::Win32::NetworkManagement::WiFi::{
    WLAN_INTERFACE_INFO_LIST, WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory,
    WlanOpenHandle, WlanSetInterface, wlan_intf_opcode_background_scan_enabled,
    wlan_intf_opcode_media_streaming_mode,
};
use windows::core::GUID;

/// Suppresses Windows 10/11 periodic Wi-Fi background roaming scans (100-400ms spikes)
/// while DuckTape is actively linked, restoring the interface state on Drop.
pub struct WifiLatencyGuard {
    client: HANDLE,
    interfaces: Vec<GUID>,
    bg_scan_disabled: bool,
    media_mode_set: bool,
}

unsafe impl Send for WifiLatencyGuard {}

impl WifiLatencyGuard {
    pub fn acquire() -> Option<Self> {
        let mut negotiated_version = 0u32;
        let mut client = HANDLE::default();
        let res = unsafe { WlanOpenHandle(2, None, &mut negotiated_version, &mut client) };
        if res != ERROR_SUCCESS.0 || client.is_invalid() {
            return None;
        }

        let mut list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        let enum_res = unsafe { WlanEnumInterfaces(client, None, &mut list_ptr) };
        if enum_res != ERROR_SUCCESS.0 || list_ptr.is_null() {
            unsafe {
                let _ = WlanCloseHandle(client, None);
            }
            return None;
        }

        let mut interfaces = Vec::new();
        unsafe {
            let count = (*list_ptr).dwNumberOfItems as usize;
            let items = std::slice::from_raw_parts((*list_ptr).InterfaceInfo.as_ptr(), count);
            for info in items {
                // Only apply to connected interfaces (wlan_interface_state_connected == 1)
                if info.isState.0 == 1 {
                    interfaces.push(info.InterfaceGuid);
                }
            }
            WlanFreeMemory(list_ptr.cast::<c_void>());
        }

        if interfaces.is_empty() {
            unsafe {
                let _ = WlanCloseHandle(client, None);
            }
            return None;
        }

        let mut bg_scan_disabled = false;
        let mut media_mode_set = false;
        let false_val: u32 = 0;
        let true_val: u32 = 1;

        for guid in &interfaces {
            unsafe {
                if WlanSetInterface(
                    client,
                    guid,
                    wlan_intf_opcode_background_scan_enabled,
                    std::mem::size_of::<u32>() as u32,
                    (&false_val as *const u32).cast(),
                    None,
                ) == ERROR_SUCCESS.0
                {
                    bg_scan_disabled = true;
                }
                if WlanSetInterface(
                    client,
                    guid,
                    wlan_intf_opcode_media_streaming_mode,
                    std::mem::size_of::<u32>() as u32,
                    (&true_val as *const u32).cast(),
                    None,
                ) == ERROR_SUCCESS.0
                {
                    media_mode_set = true;
                }
            }
        }

        Some(Self {
            client,
            interfaces,
            bg_scan_disabled,
            media_mode_set,
        })
    }

    pub fn active_summary(&self) -> String {
        format!(
            "ifaces={}, bg_scan_off={}, media_mode={}",
            self.interfaces.len(),
            self.bg_scan_disabled,
            self.media_mode_set
        )
    }
}

impl Drop for WifiLatencyGuard {
    fn drop(&mut self) {
        let true_val: u32 = 1;
        let false_val: u32 = 0;
        for guid in &self.interfaces {
            unsafe {
                if self.bg_scan_disabled {
                    let _ = WlanSetInterface(
                        self.client,
                        guid,
                        wlan_intf_opcode_background_scan_enabled,
                        std::mem::size_of::<u32>() as u32,
                        (&true_val as *const u32).cast(),
                        None,
                    );
                }
                if self.media_mode_set {
                    let _ = WlanSetInterface(
                        self.client,
                        guid,
                        wlan_intf_opcode_media_streaming_mode,
                        std::mem::size_of::<u32>() as u32,
                        (&false_val as *const u32).cast(),
                        None,
                    );
                }
            }
        }
        unsafe {
            let _ = WlanCloseHandle(self.client, None);
        }
    }
}
