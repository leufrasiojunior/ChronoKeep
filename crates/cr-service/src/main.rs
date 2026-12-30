//! `chrono-daemon.exe` — External Cloud Save Daemon & Local HTTP Block Server.
//! Listens on `127.0.0.1:<port>` (default `39771`) to serve both:
//! 1. RPC forwarding from `chronokeep.dll` (`POST /v1/rpc`, `POST /v1/session`, `GET /v1/health`)
//! 2. Native Steam Cloud file transfers from `steamclient64.dll` (`PUT /upload/...`, `GET /download/...`)

mod config;
mod gdrive;
mod lifecycle;
mod rpc_engine;
mod server;
mod vault;

use config::{bind_first_available_port, update_ini_port, ServiceConfig};
use lifecycle::{ensure_parent_watcher, log_msg, maybe_launch_gui_for_steam};
use rpc_engine::RpcEngine;
use server::{handle_connection, run_self_test};
use std::env;
use std::fs;
use std::sync::{Arc, Mutex};
use std::thread;
use vault::VaultStorage;

#[no_mangle]
#[used]
pub static CHRONOKEEP_DAEMON_VERSION_MARKER: &[u8] =
    concat!("CK_DAEMON_VER:", env!("CARGO_PKG_VERSION"), "\0").as_bytes();

fn main() {
    let _ = CHRONOKEEP_DAEMON_VERSION_MARKER;
    let args: Vec<String> = env::args().collect();
    let cfg = ServiceConfig::load();

    let mut parent_pid = 0u32;
    let mut idx = 1;
    while idx < args.len() {
        if args[idx] == "--parent-pid" && idx + 1 < args.len() {
            if let Ok(p) = args[idx + 1].parse::<u32>() {
                parent_pid = p;
            }
            idx += 2;
            continue;
        }
        idx += 1;
    }

    if args.len() >= 2 && (args[1].eq_ignore_ascii_case("version") || args[1] == "--version" || args[1] == "-v") {
        println!("v{}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if args.len() >= 2 && args[1].eq_ignore_ascii_case("status") {
        println!("=== ChronoKeep Daemon (chrono-daemon) ===");
        println!("Porta configurada : 127.0.0.1:{}", cfg.port);
        println!("Pasta do Vault    : {}", cfg.vault_dir.display());
        println!("Arquivo de Log    : {}", cfg.log_path.display());
        return;
    }

    if args.len() >= 2 && args[1].eq_ignore_ascii_case("self-test") {
        run_self_test(&cfg);
        return;
    }

    let Some((actual_port, listener)) = bind_first_available_port(cfg.port) else {
        log_msg(
            &cfg.log_path,
            "Erro: Falha ao abrir socket em qualquer porta local disponivel.",
        );
        return;
    };

    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));

    if let Some(ref d) = exe_dir {
        let _ = fs::write(d.join("chrono_port.dat"), actual_port.to_string());
        update_ini_port(d, actual_port);

        if cr_common::config::load_guardian_enabled(Some(d)) {
            let (toml_healed, dll_healed) = cr_common::config::auto_heal_steam_dir(d);
            if toml_healed || dll_healed {
                log_msg(
                    &cfg.log_path,
                    &format!(
                        "[Guardian] Auto-cura aplicada na inicializacao do daemon (opensteamtool.toml={}, cloud_redirect.dll={})",
                        toml_healed, dll_healed
                    ),
                );
            }
        }

        let guard_dir = d.clone();
        let guard_log = cfg.log_path.clone();
        thread::spawn(move || loop {
            thread::sleep(std::time::Duration::from_secs(2));
            if !cr_common::config::load_guardian_enabled(Some(&guard_dir)) {
                continue;
            }
            let (toml_h, dll_h) = cr_common::config::auto_heal_steam_dir(&guard_dir);
            if toml_h || dll_h {
                log_msg(
                    &guard_log,
                    &format!(
                        "[Guardian] Alteracao externa detectada (ex: LuaTools)! Auto-cura aplicada em tempo real (opensteamtool.toml={}, cloud_redirect.dll={})",
                        toml_h, dll_h
                    ),
                );
                if cr_common::config::load_notifications_enabled(Some(&guard_dir)) {
                    let is_pt = cr_common::config::is_portuguese_language(Some(&guard_dir));
                    let title = if is_pt {
                        "ChronoKeep Guardião"
                    } else {
                        "ChronoKeep Guardian"
                    };
                    let msg = if is_pt {
                        "Alteração externa detectada (ex: LuaTools). A proteção da Steam Cloud foi restaurada automaticamente!"
                    } else {
                        "External change detected (e.g. LuaTools). Steam Cloud protection was automatically restored!"
                    };
                    cr_common::notify::show_balloon_notification(title, msg, false);
                }
            }
        });
    }

    log_msg(
        &cfg.log_path,
        &format!(
            "Servidor iniciado em 127.0.0.1:{} (Limite Upload: {}MB, Debug: {}) | Vault={}",
            actual_port,
            cfg.max_upload_mb,
            if cfg.debug_mode { "ATIVADO" } else { "DESATIVADO" },
            cfg.vault_dir.display()
        ),
    );

    let token_file = exe_dir.as_ref().map(|d| d.join("chronokeep_gdrive.json"));
    let gdrive_ok = token_file.as_ref().map(|p| p.exists()).unwrap_or(false);
    if gdrive_ok {
        log_msg(&cfg.log_path, "Google Drive: ATIVO (chronokeep_gdrive.json encontrado)");
    } else {
        log_msg(&cfg.log_path, "Google Drive: INATIVO (chronokeep_gdrive.json nao encontrado)");
    }

    let vault = VaultStorage::new(cfg.vault_dir.clone(), exe_dir.clone());
    if let Some(ref d) = exe_dir {
        crate::gdrive::register_drain_context(d.clone(), vault.clone());
    }
    let engine = Arc::new(Mutex::new(RpcEngine::new(vault, actual_port, Some(cfg.log_path.clone()))));
    let log_path = Arc::new(cfg.log_path);

    if parent_pid > 0 {
        ensure_parent_watcher(parent_pid, Arc::clone(&log_path));
        if let Some(ref d) = exe_dir {
            maybe_launch_gui_for_steam(d.clone(), parent_pid, Arc::clone(&log_path));
        }
    }

    let max_upload_mb = cfg.max_upload_mb;
    let (conn_tx, conn_rx) = std::sync::mpsc::sync_channel::<std::net::TcpStream>(256);
    let shared_rx = Arc::new(Mutex::new(conn_rx));

    for _ in 0..64 {
        let rx_clone = Arc::clone(&shared_rx);
        let eng = Arc::clone(&engine);
        let lp = Arc::clone(&log_path);
        thread::spawn(move || loop {
            let next_stream = {
                let Ok(guard) = rx_clone.lock() else {
                    break;
                };
                guard.recv()
            };
            let Ok(stream) = next_stream else {
                break;
            };
            handle_connection(stream, Arc::clone(&eng), Arc::clone(&lp), max_upload_mb);
        });
    }

    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            continue;
        };
        if let Err(std::sync::mpsc::TrySendError::Full(overflow_stream)) = conn_tx.try_send(stream)
        {
            let eng = Arc::clone(&engine);
            let lp = Arc::clone(&log_path);
            thread::spawn(move || {
                handle_connection(overflow_stream, eng, lp, max_upload_mb);
            });
        }
    }
}
