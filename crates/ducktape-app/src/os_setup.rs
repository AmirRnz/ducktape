use crate::config::AppConfig;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY,
    TokenElevation,
};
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
    CreateMutexW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::PCWSTR;

pub const PIPE_NAME: &str = r"\\.\pipe\DuckTapeIPC";
const TASK_NAME: &str = "DuckTapeAutoStart";
const SINGLE_INSTANCE_MUTEX: &str = "Local\\DuckTapeDaemonSingleInstance";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_LOG_BYTES: u64 = 256 * 1024;

static LOG_LOCK: Mutex<()> = Mutex::new(());

fn current_exe_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ducktape.exe"))
}

pub fn default_vdd_dir() -> PathBuf {
    current_exe_path()
        .parent()
        .map(|p| p.join("vdd"))
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\DuckTape\vdd"))
}

fn format_utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;
    // Civil date conversion from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = y + i64::from(mo <= 2);
    format!("{yr:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

pub fn log_event(msg: &str) {
    let Ok(_guard) = LOG_LOCK.lock() else {
        return;
    };
    let dir = AppConfig::config_dir();
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("ducktape.log");
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() >= MAX_LOG_BYTES
    {
        let backup = dir.join("ducktape.log.1");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(&path, &backup);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} | {msg}", format_utc_now());
    }
}

pub struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    let wname: Vec<u16> = SINGLE_INSTANCE_MUTEX
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let Ok(h) = CreateMutexW(None, false, PCWSTR(wname.as_ptr())) else {
            return None;
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            return None;
        }
        Some(SingleInstanceGuard(h))
    }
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

    let domain = std::env::var("USERDOMAIN")
        .ok()
        .filter(|d| !d.is_empty() && !d.eq_ignore_ascii_case("WORKGROUP"))
        .or_else(|| std::env::var("COMPUTERNAME").ok().filter(|c| !c.is_empty()));
    let user = match (domain, std::env::var("USERNAME").ok()) {
        (Some(d), Some(u)) => format!("{d}\\{u}"),
        (None, Some(u)) => u,
        _ => "Users".into(),
    };

    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>DuckTape — Software KVM and Virtual Display</Description>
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
    let _ = fs::create_dir_all(AppConfig::config_dir());
    let utf16: Vec<u16> = std::iter::once(0xFEFFu16)
        .chain(xml.encode_utf16())
        .collect();
    let bytes: Vec<u8> = utf16.iter().flat_map(|w| w.to_le_bytes()).collect();
    fs::write(&xml_path, bytes).map_err(|e| format!("write task xml: {e}"))?;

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

    set_hkcu_run_entry(Some(&format!("\"{exe_str}\" --silent")))?;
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
                let bytes = std::slice::from_raw_parts(w.as_ptr().cast::<u8>(), w.len() * 2);
                RegSetValueExW(hk, PCWSTR(val_name.as_ptr()), Some(0), REG_SZ, Some(bytes))
            }
            None => RegDeleteValueW(hk, PCWSTR(val_name.as_ptr())),
        };
        let _ = RegCloseKey(hk);
        res.ok().map_err(|e| format!("Registry update: {e}"))
    }
}

/// Configure Windows Firewall inbound rules scoped to LocalSubnet
/// across both Private and Public network profiles.
pub fn setup_firewall_rules() -> Result<String, String> {
    let exe = current_exe_path();
    let exe_str = exe.to_string_lossy().to_string();

    for rule in ["DuckTape-UDP", "DuckTape-TCP"] {
        let _ = Command::new("netsh.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "advfirewall",
                "firewall",
                "delete",
                "rule",
                &format!("name={rule}"),
            ])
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
    let file: Vec<u16> = exe
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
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
            let _ = WaitForSingleObject(sei.hProcess, 45_000);
            let mut code = 1u32;
            let _ = GetExitCodeProcess(sei.hProcess, &mut code);
            let _ = CloseHandle(sei.hProcess);
            if code != 0 {
                return Err(format!("Elevated setup action '{args}' failed (exit {code})"));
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
            "Auto-start enabled with elevated Task Scheduler privileges.",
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
            "Added LocalSubnet UDP/TCP firewall rules for Private & Public profiles.",
        )
    }
}

pub fn install_vdd_easy() -> Result<String, String> {
    let dir = default_vdd_dir();
    if is_running_elevated() {
        ducktape_video::vdd::install_mtt_vdd(&dir)
    } else {
        run_self_elevated(
            "--install-vdd",
            "Virtual Display Driver installed and active!",
        )
    }
}

pub fn uninstall_vdd_easy() -> Result<String, String> {
    if is_running_elevated() {
        ducktape_video::vdd::uninstall_mtt_vdd()
    } else {
        run_self_elevated("--uninstall-vdd", "Virtual Display Driver removed.")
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

        let mut buf = [0u8; 8192];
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
    // Allow Authenticated Users (AU) to talk to an elevated daemon pipe without Access Denied.
    let sddl: Vec<u16> = "D:(A;;GRGW;;;AU)(A;;GA;;;BA)(A;;GA;;;SY)\0"
        .encode_utf16()
        .collect();
    std::thread::Builder::new()
        .name("ducktape-ipc".into())
        .spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Acquire) {
                let mut sd = PSECURITY_DESCRIPTOR::default();
                let has_sd = unsafe {
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        PCWSTR(sddl.as_ptr()),
                        SDDL_REVISION_1,
                        &mut sd,
                        None,
                    )
                    .is_ok()
                };
                let sa = SECURITY_ATTRIBUTES {
                    nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: sd.0,
                    bInheritHandle: false.into(),
                };

                let h: HANDLE = unsafe {
                    CreateNamedPipeW(
                        PCWSTR(wname.as_ptr()),
                        PIPE_ACCESS_DUPLEX,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        8,
                        8192,
                        8192,
                        200,
                        if has_sd { Some(&sa) } else { None },
                    )
                };
                if has_sd && !sd.is_invalid() {
                    unsafe {
                        let _ = LocalFree(Some(HLOCAL(sd.0)));
                    }
                }
                if h == INVALID_HANDLE_VALUE || h.is_invalid() {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    continue;
                }
                let connected = unsafe {
                    ConnectNamedPipe(h, None).is_ok() || GetLastError() == ERROR_PIPE_CONNECTED
                };
                if connected {
                    let mut buf = [0u8; 2048];
                    let mut read_n = 0u32;
                    if unsafe { ReadFile(h, Some(&mut buf), Some(&mut read_n), None) }.is_ok() {
                        let req = String::from_utf8_lossy(&buf[..read_n as usize]);
                        let resp = handler(req.trim());
                        let mut wr = 0u32;
                        let mut out = resp.into_bytes();
                        out.push(b'\n');
                        let _ = unsafe { WriteFile(h, Some(&out), Some(&mut wr), None) };
                        let _ = unsafe {
                            windows::Win32::Storage::FileSystem::FlushFileBuffers(h)
                        };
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
