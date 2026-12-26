#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod benchmark;
mod config;
mod engine;
mod os_setup;
mod settings_ui;
mod tray;

use config::AppConfig;
use engine::SharedTelemetry;
use os_setup::{
    acquire_single_instance, install_autostart, install_vdd_easy, log_event, send_ipc_command,
    setup_firewall_rules, uninstall_autostart, uninstall_vdd_easy,
};
use std::env;
use std::process::{Command, Stdio};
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
                    Err(e) => {
                        println!("Offline: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--peers" => {
                attach_cli_console();
                match send_ipc_command("GET_PEERS") {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        println!("Offline: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--connect" => {
                attach_cli_console();
                let target = args.get(1).map(String::as_str).unwrap_or("");
                match send_ipc_command(&format!("CONNECT_PEER {target}")) {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--disconnect" => {
                attach_cli_console();
                match send_ipc_command("DISCONNECT") {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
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
            "--install-vdd" => {
                attach_cli_console();
                match install_vdd_easy() {
                    Ok(m) => {
                        log_event(&format!("install-vdd OK: {m}"));
                        println!("OK: {m}");
                    }
                    Err(e) => {
                        log_event(&format!("install-vdd ERR: {e}"));
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--uninstall-vdd" => {
                attach_cli_console();
                match uninstall_vdd_easy() {
                    Ok(m) => {
                        log_event(&format!("uninstall-vdd OK: {m}"));
                        println!("OK: {m}");
                    }
                    Err(e) => {
                        log_event(&format!("uninstall-vdd ERR: {e}"));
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
                    Err(e) => {
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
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
            "--send-window" => {
                attach_cli_console();
                match send_ipc_command("TELEPORT") {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--return-window" => {
                attach_cli_console();
                match send_ipc_command("RETURN_WINDOW") {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--mode" => {
                attach_cli_console();
                let m = args.get(1).map(String::as_str).unwrap_or("seamless");
                let cmd_arg = if m.eq_ignore_ascii_case("monitor")
                    || m.eq_ignore_ascii_case("extended")
                {
                    "monitor"
                } else {
                    "seamless"
                };
                match send_ipc_command(&format!("SET_DISPLAY_MODE {cmd_arg}")) {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--server" | "--host" => {
                let mut cfg = AppConfig::load_or_create();
                cfg.role = "server".into();
                let _ = cfg.save_preserving_peers();
                let Some(_guard) = acquire_single_instance() else {
                    let _ = send_ipc_command("RELOAD_CONFIG");
                    maybe_open_first_run_settings(&cfg, &args);
                    return;
                };
                maybe_open_first_run_settings(&cfg, &args);
                let state = SharedTelemetry::new(cfg);
                tray::run_tray_daemon(state);
                return;
            }
            "--client" => {
                let mut cfg = AppConfig::load_or_create();
                cfg.role = "client".into();
                let _ = cfg.save_preserving_peers();
                let Some(_guard) = acquire_single_instance() else {
                    let _ = send_ipc_command("RELOAD_CONFIG");
                    maybe_open_first_run_settings(&cfg, &args);
                    return;
                };
                maybe_open_first_run_settings(&cfg, &args);
                let state = SharedTelemetry::new(cfg);
                tray::run_tray_daemon(state);
                return;
            }
            "--help" | "-h" => {
                attach_cli_console();
                println!(
                    "DuckTape 0.3.0 — Software KVM & App Window Projection for Windows\n\
                     Usage:\n\
                       ducktape.exe                    Start system tray daemon\n\
                       ducktape.exe --settings         Open Settings window\n\
                       ducktape.exe --server           Start in Server role\n\
                       ducktape.exe --client           Start in Client role\n\
                       ducktape.exe --pair [PIN]       Trigger PIN pairing on running daemon\n\
                       ducktape.exe --status           Query running daemon status\n\
                       ducktape.exe --peers            List saved and online peers\n\
                       ducktape.exe --connect <ID>     Connect to a specific paired peer\n\
                       ducktape.exe --disconnect       Disconnect current peer into standby\n\
                       ducktape.exe --send-window      Send/return foreground window to client\n\
                       ducktape.exe --return-window    Return hosted window back to PC\n\
                       ducktape.exe --mode <window|monitor>  Set display projection mode\n\
                       ducktape.exe --quit             Shut down running daemon cleanly\n\
                       ducktape.exe --benchmark        Run local input, codec & GPU benchmarks\n\
                       ducktape.exe --install-vdd      Install Virtual Display Driver (Admin)\n\
                       ducktape.exe --uninstall-vdd    Remove Virtual Display Driver (Admin)\n\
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
    let Some(_guard) = acquire_single_instance() else {
        if !args.iter().any(|a| a == "--silent")
            && let Ok(exe) = env::current_exe()
        {
            let _ = Command::new(exe)
                .arg("--settings")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
        return;
    };
    maybe_open_first_run_settings(&cfg, &args);
    let state = SharedTelemetry::new(cfg);
    tray::run_tray_daemon(state);
}

fn maybe_open_first_run_settings(cfg: &AppConfig, args: &[String]) {
    let silent = args.iter().any(|a| a == "--silent");
    if !silent && cfg.paired_peers.is_empty() && let Ok(exe) = env::current_exe() {
        let _ = Command::new(exe)
            .arg("--settings")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}
