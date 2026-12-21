use crate::config::AppConfig;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_WAIT,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::PCWSTR;

pub const PIPE_NAME: &str = r"\\.\pipe\DuckTapeIPC";
const TASK_NAME: &str = "DuckTapeAutoStart";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn current_exe_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ducktape.exe"))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Register Task Scheduler logon task (`RunLevel=Highest`, battery-safe, infinite duration)
/// falling back to HKCU Run key if running non-elevated.
pub fn install_autostart() -> Result<String, String> {
    let exe = current_exe_path();
    let exe_str = exe.to_string_lossy().to_string();
    let work_dir = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".into());

    let user = std::env::var("USERDOMAIN")
        .ok()
        .zip(std::env::var("USERNAME").ok())
        .map(|(d, u)| format!("{d}\\{u}"))
        .unwrap_or_else(|| std::env::var("USERNAME").unwrap_or_else(|_| "Users".into()));

    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>DuckTape Ultra-Low-Latency KVM and Virtual Second Monitor</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{cmd}</Command>
      <Arguments>--silent</Arguments>
      <WorkingDirectory>{wd}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>"#,
        user = xml_escape(&user),
        cmd = xml_escape(&exe_str),
        wd = xml_escape(&work_dir),
    );

    let xml_path = AppConfig::config_dir().join("autostart_task.xml");
    let _ = std::fs::create_dir_all(AppConfig::config_dir());
    let utf16: Vec<u16> = std::iter::once(0xFEFFu16)
        .chain(xml.encode_utf16())
        .collect();
    let bytes: Vec<u8> = utf16.iter().flat_map(|w| w.to_le_bytes()).collect();
    std::fs::write(&xml_path, bytes).map_err(|e| format!("write task xml: {e}"))?;

    let out = Command::new("schtasks.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "/Create",
            "/TN",
            TASK_NAME,
            "/XML",
            &xml_path.to_string_lossy(),
            "/F",
        ])
        .output();

    if let Ok(o) = out
        && o.status.success()
    {
        return Ok("Registered Task Scheduler logon task (battery-safe, infinite runtime)".into());
    }

    // Fallback to HKCU Run key if schtasks lacked HighestAvailable permission
    set_hkcu_run_entry(Some(&format!("\"{exe_str}\"")))?;
    Ok("Registered HKCU\\...\\Run auto-start entry".into())
}

pub fn uninstall_autostart() -> Result<String, String> {
    let _ = Command::new("schtasks.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/Delete", "/TN", TASK_NAME, "/F"])
        .output();
    let _ = set_hkcu_run_entry(None);
    Ok("Removed DuckTape auto-start".into())
}

pub fn is_autostart_enabled() -> bool {
    if let Ok(o) = Command::new("schtasks.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/Query", "/TN", TASK_NAME])
        .output()
        && o.status.success()
    {
        return true;
    }
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0"
        .encode_utf16()
        .collect();
    let val_name: Vec<u16> = "DuckTape\0".encode_utf16().collect();
    unsafe {
        let mut hk = Default::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hk,
        )
        .is_ok()
        {
            let exists = windows::Win32::System::Registry::RegQueryValueExW(
                hk,
                PCWSTR(val_name.as_ptr()),
                None,
                None,
                None,
                None,
            )
            .is_ok();
            let _ = RegCloseKey(hk);
            return exists;
        }
    }
    false
}

fn set_hkcu_run_entry(val: Option<&str>) -> Result<(), String> {
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0"
        .encode_utf16()
        .collect();
    let val_name: Vec<u16> = "DuckTape\0".encode_utf16().collect();
    unsafe {
        let mut hk = Default::default();
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_WRITE,
            &mut hk,
        )
        .ok()
        .map_err(|e| format!("RegOpenKeyExW: {e}"))?;
        let res = match val {
            Some(v) => {
                let w: Vec<u16> = v.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes =
                    std::slice::from_raw_parts(w.as_ptr().cast::<u8>(), w.len() * 2);
                RegSetValueExW(hk, PCWSTR(val_name.as_ptr()), Some(0), REG_SZ, Some(bytes))
            }
            None => RegDeleteValueW(hk, PCWSTR(val_name.as_ptr())),
        };
        let _ = RegCloseKey(hk);
        res.ok().map_err(|e| format!("Registry update: {e}"))
    }
}

/// Configure Windows Firewall inbound/outbound rules scoped strictly to LocalSubnet
/// across BOTH Private and Public Wi-Fi profiles (critical for old Win10 laptops on Public Wi-Fi!).
pub fn setup_firewall_rules() -> Result<String, String> {
    let exe = current_exe_path();
    let exe_str = exe.to_string_lossy().to_string();

    let cmds = [
        vec![
            "advfirewall",
            "firewall",
            "delete",
            "rule",
            "name=DuckTape-UDP",
        ],
        vec![
            "advfirewall",
            "firewall",
            "delete",
            "rule",
            "name=DuckTape-TCP",
        ],
    ];
    for args in cmds {
        let _ = Command::new("netsh.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(args)
            .output();
    }

    let add_udp = Command::new("netsh.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "name=DuckTape-UDP",
            "dir=in",
            "action=allow",
            &format!("program={exe_str}"),
            "protocol=UDP",
            "profile=private,public",
            "remoteip=localsubnet",
        ])
        .output()
        .map_err(|e| format!("netsh udp: {e}"))?;

    let add_tcp = Command::new("netsh.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "name=DuckTape-TCP",
            "dir=in",
            "action=allow",
            &format!("program={exe_str}"),
            "protocol=TCP",
            "profile=private,public",
            "remoteip=localsubnet",
        ])
        .output()
        .map_err(|e| format!("netsh tcp: {e}"))?;

    if add_udp.status.success() && add_tcp.status.success() {
        Ok("Added LocalSubnet UDP/TCP firewall rules for Private & Public profiles".into())
    } else {
        let err = String::from_utf8_lossy(&add_udp.stderr).to_string();
        Err(format!(
            "Firewall rule needs Administrator rights (run elevated once): {err}"
        ))
    }
}

pub fn is_running_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

pub fn run_self_elevated(args: &str, ok_msg: &str) -> Result<String, String> {
    let exe = current_exe_path();
    let verb: Vec<u16> = "runas\0".encode_utf16().collect();
    let file: Vec<u16> = exe.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let params: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    unsafe {
        ShellExecuteExW(&mut sei)
            .map_err(|_| "UAC permission was cancelled or denied".to_string())?;
        if !sei.hProcess.is_invalid() {
            let _ = WaitForSingleObject(sei.hProcess, 15_000);
            let mut code = 1u32;
            let _ = GetExitCodeProcess(sei.hProcess, &mut code);
            let _ = CloseHandle(sei.hProcess);
            if code != 0 {
                return Err("Elevated setup action failed".into());
            }
        }
    }
    Ok(ok_msg.to_string())
}

pub fn install_autostart_easy() -> Result<String, String> {
    if is_running_elevated() {
        install_autostart()
    } else {
        run_self_elevated(
            "--install-autostart",
            "Auto-start enabled with elevated Task Scheduler privileges!",
        )
        .or_else(|_| install_autostart())
    }
}

pub fn uninstall_autostart_easy() -> Result<String, String> {
    if is_running_elevated() {
        uninstall_autostart()
    } else {
        run_self_elevated("--uninstall-autostart", "Removed DuckTape auto-start")
            .or_else(|_| uninstall_autostart())
    }
}

pub fn setup_firewall_easy() -> Result<String, String> {
    if is_running_elevated() {
        setup_firewall_rules()
    } else {
        run_self_elevated(
            "--setup-firewall",
            "Added LocalSubnet UDP/TCP firewall rules for Private & Public profiles!",
        )
    }
}

pub fn send_ipc_command(cmd: &str) -> Result<String, String> {
    let wname: Vec<u16> = PIPE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let h = CreateFileW(
            PCWSTR(wname.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            Default::default(),
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
        .map_err(|e| format!("DuckTape daemon not running ({e})"))?;

        let mut written = 0u32;
        let line = format!("{cmd}\n");
        let _ = WriteFile(h, Some(line.as_bytes()), Some(&mut written), None);

        let mut buf = [0u8; 2048];
        let mut read_n = 0u32;
        let _ = ReadFile(h, Some(&mut buf), Some(&mut read_n), None);
        let _ = CloseHandle(h);
        Ok(String::from_utf8_lossy(&buf[..read_n as usize])
            .trim()
            .to_string())
    }
}

pub fn spawn_ipc_server<F>(stop: std::sync::Arc<std::sync::atomic::AtomicBool>, handler: F)
where
    F: Fn(&str) -> String + Send + Sync + 'static,
{
    let wname: Vec<u16> = PIPE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
    std::thread::Builder::new()
        .name("ducktape-ipc".into())
        .spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Acquire) {
                let h: HANDLE = unsafe {
                    CreateNamedPipeW(
                        PCWSTR(wname.as_ptr()),
                        PIPE_ACCESS_DUPLEX,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        4,
                        2048,
                        2048,
                        200,
                        None,
                    )
                };
                if h == INVALID_HANDLE_VALUE || h.is_invalid() {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    continue;
                }
                let connected = unsafe { ConnectNamedPipe(h, None).is_ok() };
                if connected {
                    let mut buf = [0u8; 1024];
                    let mut read_n = 0u32;
                    if unsafe { ReadFile(h, Some(&mut buf), Some(&mut read_n), None) }.is_ok() {
                        let req = String::from_utf8_lossy(&buf[..read_n as usize]);
                        let resp = handler(req.trim());
                        let mut wr = 0u32;
                        let mut out = resp.into_bytes();
                        out.push(b'\n');
                        let _ = unsafe { WriteFile(h, Some(&out), Some(&mut wr), None) };
                    }
                    unsafe {
                        let _ = DisconnectNamedPipe(h);
                    }
                }
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        })
        .expect("spawn ipc thread");
}
