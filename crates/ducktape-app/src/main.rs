#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod benchmark;
mod config;
mod engine;
mod os_setup;
mod settings_ui;
mod tray;

use config::AppConfig;
use engine::SharedTelemetry;
use os_setup::{install_autostart, send_ipc_command, setup_firewall_rules, uninstall_autostart};
use std::env;
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

fn attach_cli_console() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "--settings" => {
                settings_ui::run_settings_window();
                return;
            }
            "--benchmark" => {
                attach_cli_console();
                benchmark::run_benchmarks();
                return;
            }
            "--status" => {
                attach_cli_console();
                match send_ipc_command("GET_STATUS") {
                    Ok(s) => println!("{s}"),
                    Err(e) => println!("Offline: {e}"),
                }
                return;
            }
            "--install-autostart" => {
                attach_cli_console();
                match install_autostart() {
                    Ok(m) => println!("OK: {m}"),
                    Err(e) => {
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--uninstall-autostart" => {
                attach_cli_console();
                match uninstall_autostart() {
                    Ok(m) => println!("OK: {m}"),
                    Err(e) => {
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--setup-firewall" => {
                attach_cli_console();
                match setup_firewall_rules() {
                    Ok(m) => println!("OK: {m}"),
                    Err(e) => {
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--pair" => {
                attach_cli_console();
                let pin = args.get(1).map(String::as_str).unwrap_or("");
                match send_ipc_command(&format!("START_PAIR {pin}")) {
                    Ok(s) => println!("{s}"),
                    Err(e) => eprintln!("ERR: {e}"),
                }
                return;
            }
            "--quit" => {
                attach_cli_console();
                match send_ipc_command("QUIT") {
                    Ok(s) => println!("{s}"),
                    Err(e) => eprintln!("ERR: {e}"),
                }
                return;
            }
            "--server" | "--host" => {
                let mut cfg = AppConfig::load_or_create();
                cfg.role = "server".into();
                let _ = cfg.save();
                maybe_open_first_run_settings(&cfg, &args);
                let state = SharedTelemetry::new(cfg);
                tray::run_tray_daemon(state);
                return;
            }
            "--client" => {
                let mut cfg = AppConfig::load_or_create();
                cfg.role = "client".into();
                let _ = cfg.save();
                maybe_open_first_run_settings(&cfg, &args);
                let state = SharedTelemetry::new(cfg);
                tray::run_tray_daemon(state);
                return;
            }
            "--help" | "-h" => {
                attach_cli_console();
                println!(
                    "DuckTape 0.1.0 — Software KVM & Virtual Second Display for Windows\n\
                     Usage:\n\
                       ducktape.exe                    Start system tray daemon\n\
                       ducktape.exe --settings         Open Settings window\n\
                       ducktape.exe --server           Start in Server role (shares mouse, keyboard & display)\n\
                       ducktape.exe --client           Start in Client role (receives input & extended display)\n\
                       ducktape.exe --pair [PIN]       Trigger PIN pairing on running daemon\n\
                       ducktape.exe --status           Query running daemon status\n\
                       ducktape.exe --quit             Shut down running daemon cleanly\n\
                       ducktape.exe --benchmark        Run local input, codec & GPU benchmarks\n\
                       ducktape.exe --install-autostart\n\
                       ducktape.exe --uninstall-autostart\n\
                       ducktape.exe --setup-firewall"
                );
                return;
            }
            _ => {}
        }
    }

    let cfg = AppConfig::load_or_create();
    maybe_open_first_run_settings(&cfg, &args);
    let state = SharedTelemetry::new(cfg);
    tray::run_tray_daemon(state);
}

fn maybe_open_first_run_settings(cfg: &AppConfig, args: &[String]) {
    let silent = args.iter().any(|a| a == "--silent");
    if !silent && cfg.paired_peers.is_empty() && let Ok(exe) = env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--settings").spawn();
    }
}
