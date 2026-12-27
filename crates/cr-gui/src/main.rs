#![windows_subsystem = "windows"]

mod cloud_discovery;
mod commands;
pub mod embedded;
mod games_catalog;
mod i18n;
mod installer;
mod oauth_flow;
mod onboarding;
mod orphans;
mod service_mgr;
mod single_instance;
mod updater;
mod win32;

use commands::*;
use installer::run_silent_install;
use std::env;
use std::path::Path;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager};

pub(crate) const MAIN_TRAY_ID: &str = "chronokeep-main-tray";

fn tray_tooltip(lang: crate::i18n::Lang) -> &'static str {
    if lang.is_pt() {
        "ChronoKeep — Guardião Steam Cloud"
    } else {
        "ChronoKeep — Steam Cloud Guardian"
    }
}

fn build_tray_menu(
    app_handle: &tauri::AppHandle,
    lang: crate::i18n::Lang,
) -> tauri::Result<Menu<tauri::Wry>> {
    let is_pt = lang.is_pt();
    let open_label = if is_pt {
        "Abrir ChronoKeep"
    } else {
        "Open ChronoKeep"
    };
    let heal_label = if is_pt {
        "Verificar / Restaurar Proteção Steam"
    } else {
        "Verify / Restore Steam Protection"
    };
    let quit_label = if is_pt {
        "Sair Completamente"
    } else {
        "Quit Completely"
    };

    let open_i = MenuItem::with_id(app_handle, "open", open_label, true, None::<&str>)?;
    let heal_i = MenuItem::with_id(app_handle, "heal", heal_label, true, None::<&str>)?;
    let quit_i = MenuItem::with_id(app_handle, "quit", quit_label, true, None::<&str>)?;
    Menu::with_items(app_handle, &[&open_i, &heal_i, &quit_i])
}

pub(crate) fn refresh_tray_menu(app_handle: &tauri::AppHandle, lang: crate::i18n::Lang) {
    if let Some(tray) = app_handle.tray_by_id(MAIN_TRAY_ID) {
        if let Ok(menu) = build_tray_menu(app_handle, lang) {
            let _ = tray.set_menu(Some(menu));
        }
        let _ = tray.set_tooltip(Some(tray_tooltip(lang)));
    }
}

pub(crate) fn cleanup_tray(app_handle: &tauri::AppHandle) {
    if let Some(tray) = app_handle.tray_by_id(MAIN_TRAY_ID) {
        let _ = tray.set_visible(false);
    }
    let _ = app_handle.remove_tray_by_id(MAIN_TRAY_ID);
}

pub(crate) fn prepare_clean_exit(app_handle: &tauri::AppHandle) {
    single_instance::release_global_guard();
    cleanup_tray(app_handle);
}

fn reveal_main_window(app_handle: &tauri::AppHandle, notify_already_running: bool) {
    crate::onboarding::mark_window_revealed();
    if let Some(window) = app_handle.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();

        #[cfg(target_os = "windows")]
        {
            let brought = window
                .hwnd()
                .map(|hwnd| single_instance::bring_hwnd_to_foreground(hwnd.0 as usize))
                .unwrap_or(false);
            if !brought {
                let _ = window.set_always_on_top(true);
                let _ = window.set_always_on_top(false);
            }
        }

        let _ = window.set_focus();
        let _ = window.emit("chronokeep://window-revealed", ());
        if notify_already_running {
            let _ = window.emit("chronokeep://already-running", ());
        }
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let exe_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
    let intent = single_instance::classify_launch_intent(&args, exe_name.as_deref());

    if intent == single_instance::LaunchIntent::SilentInstall {
        let exit_code = run_silent_install();
        std::process::exit(exit_code);
    }

    let use_single_instance = single_instance::uses_single_instance_lock(intent);
    if use_single_instance {
        match single_instance::acquire_primary_lock() {
            single_instance::AcquireOutcome::Primary(guard) => {
                single_instance::register_global_guard(guard);
            }
            single_instance::AcquireOutcome::AlreadyRunning => {
                if single_instance::secondary_action_for(intent)
                    == single_instance::SecondaryInstanceAction::SignalAndExit
                {
                    let _ = single_instance::signal_existing_instance();
                }
                std::process::exit(0);
            }
        }
    }

    let start_minimized = single_instance::should_start_minimized(intent);
    let enable_tray_and_guardian = single_instance::should_create_tray_and_guardian(intent);
    crate::onboarding::set_started_minimized(start_minimized);

    // Limpa eventuais binarios temporarios de atualizacoes anteriores (.new.exe)
    if let Ok(cur_exe) = std::env::current_exe() {
        let new_exe = cur_exe.with_extension("new.exe");
        if new_exe.exists() {
            let _ = std::fs::remove_file(&new_exe);
        }
    }

    let app = tauri::Builder::default()
        .setup(move |app| {
            #[cfg(target_os = "windows")]
            {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window_vibrancy::apply_mica(&window, None);
                }
            }

            if start_minimized {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }

            if use_single_instance {
                let activate_handle = app.handle().clone();
                single_instance::start_activation_listener(move || {
                    let handle_for_main = activate_handle.clone();
                    let _ = activate_handle.run_on_main_thread(move || {
                        reveal_main_window(&handle_for_main, true);
                    });
                });
            }

            if enable_tray_and_guardian {
                // Configura o ícone na Bandeja do Sistema (System Tray)
                let s_dir_init = load_preferred_steam_dir();
                let lang = crate::i18n::current_lang(Some(Path::new(&s_dir_init)));

                if let Ok(menu) = build_tray_menu(app.handle(), lang) {
                    let mut tray_builder = TrayIconBuilder::with_id(MAIN_TRAY_ID)
                        .tooltip(tray_tooltip(lang))
                        .menu(&menu)
                        .show_menu_on_left_click(false)
                        .on_menu_event(|app_handle, event| match event.id.as_ref() {
                            "open" => {
                                reveal_main_window(app_handle, false);
                            }
                            "heal" => {
                                std::thread::spawn(|| {
                                    let s_dir = load_preferred_steam_dir();
                                    let s_path = Path::new(&s_dir);
                                    let lang = crate::i18n::current_lang(Some(s_path));
                                    let (th, dh) = cr_common::config::auto_heal_steam_dir(s_path);
                                    let title = if lang.is_pt() {
                                        "ChronoKeep — Proteção Steam Cloud"
                                    } else {
                                        "ChronoKeep — Steam Cloud Protection"
                                    };
                                    let msg = if th || dh {
                                        if lang.is_pt() {
                                            "A configuração do OpenSteamTool e a DLL oficial foram restauradas com sucesso!"
                                        } else {
                                            "OpenSteamTool configuration and official DLL were successfully restored!"
                                        }
                                    } else if lang.is_pt() {
                                        "Proteção verificada: chronokeep.dll e opensteamtool.toml estão íntegros e ativos."
                                    } else {
                                        "Protection verified: chronokeep.dll and opensteamtool.toml are intact and active."
                                    };
                                    cr_common::notify::show_balloon_notification(title, msg, false);
                                });
                            }
                            "quit" => {
                                prepare_clean_exit(app_handle);
                                app_handle.exit(0);
                            }
                            _ => {}
                        })
                        .on_tray_icon_event(|tray, event| match event {
                            TrayIconEvent::Click {
                                button: MouseButton::Left,
                                button_state: MouseButtonState::Up,
                                ..
                            }
                            | TrayIconEvent::DoubleClick {
                                button: MouseButton::Left,
                                ..
                            } => {
                                let app_handle = tray.app_handle();
                                reveal_main_window(app_handle, false);
                            }
                            _ => {}
                        });

                    if let Some(icon) = app.default_window_icon() {
                        tray_builder = tray_builder.icon(icon.clone());
                    }
                    let _ = tray_builder.build(app);
                }

                // Thread Guardião em segundo plano (monitora e auto-cura opensteamtool.toml e cloud_redirect.dll)
                std::thread::spawn(move || {
                    let mut legacy_locked_notified = false;
                    loop {
                        std::thread::sleep(Duration::from_secs(2));
                        let s_dir = load_preferred_steam_dir();
                        let s_path = Path::new(&s_dir);
                        if !s_path.exists() {
                            continue;
                        }
                        if !cr_common::config::load_guardian_enabled(Some(s_path)) {
                            continue;
                        }

                        let (toml_healed, dll_healed) =
                            cr_common::config::auto_heal_steam_dir(s_path);
                        let lang = crate::i18n::current_lang(Some(s_path));
                        let is_pt = lang.is_pt();

                        if toml_healed || dll_healed {
                            legacy_locked_notified = false;
                            if cr_common::config::load_notifications_enabled(Some(s_path)) {
                                let title = if is_pt {
                                    "ChronoKeep — Guardião Steam Cloud"
                                } else {
                                    "ChronoKeep — Steam Cloud Guardian"
                                };
                                let msg = if is_pt {
                                    "Alteração externa (ex: LuaTools) detectada e corrigida automaticamente na pasta da Steam."
                                } else {
                                    "External change (e.g. LuaTools) detected and automatically healed in the Steam folder."
                                };
                                cr_common::notify::show_balloon_notification(title, msg, false);
                            }
                        }

                        // Se chronokeep.dll existe mas cloud_redirect.dll continua sendo a legada mesmo após auto_heal_steam_dir,
                        // significa que a Steam está rodando com a DLL legada bloqueada em memória.
                        let ck_dll = s_path.join("chronokeep.dll");
                        let redir_dll = s_path.join("cloud_redirect.dll");
                        if ck_dll.exists()
                            && redir_dll.exists()
                            && !cr_common::config::is_chronokeep_bridge(&redir_dll)
                        {
                            if !legacy_locked_notified {
                                legacy_locked_notified = true;
                                let title = if is_pt {
                                    "ChronoKeep — Reinicie a Steam"
                                } else {
                                    "ChronoKeep — Restart Steam"
                                };
                                let msg = if is_pt {
                                    "A DLL legada está bloqueada em memória pela Steam! O opensteamtool.toml já foi restaurado — reinicie a Steam para reativar o ChronoKeep."
                                } else {
                                    "The legacy DLL is locked in memory by Steam! opensteamtool.toml has been restored — restart Steam to re-enable ChronoKeep."
                                };
                                cr_common::notify::show_balloon_notification(title, msg, true);
                            }
                        } else {
                            legacy_locked_notified = false;
                        }
                    }
                });
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let is_uninstall = get_launch_mode() == "uninstall";
                let s_dir = load_preferred_steam_dir();
                if !is_uninstall
                    && cr_common::config::load_guardian_enabled(Some(Path::new(&s_dir)))
                {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_system_info,
            set_onboarding_completed,
            get_config,
            save_config,
            set_language,
            set_update_channel,
            get_service_status,
            start_service,
            stop_service,
            check_system_dependencies,
            install_chronokeep,
            enable_opensteamtool_cloud,
            start_google_login,
            disconnect_google,
            scan_saves,
            upload_game_save,
            sync_game_stats,
            get_logs,
            clear_log,
            set_debug_mode,
            open_directory,
            open_url,
            is_steam_running,
            launch_steam,
            check_for_updates,
            update_component,
            get_launch_mode,
            uninstall_chronokeep,
            repair_bridge,
            get_games_catalog,
            games_catalog::discover_games_fast,
            games_catalog::enrich_game_item,
            games_catalog::resolve_steam_media_batch,
            cloud_discovery::load_cached_cloud_catalog,
            cloud_discovery::discover_cloud_game_folders,
            cloud_discovery::inspect_cloud_game_item,
            cloud_discovery::discover_cloud_games,
            cloud_discovery::get_game_save_details,
            cloud_discovery::download_cloud_game_saves,
            get_game_achievements,
            get_steam_api_key,
            set_steam_api_key,
            test_steam_api_key,
            resolve_game_cover_url,
            open_steam_store,
        ])
        .build(tauri::generate_context!())
        .expect("error while building ChronoKeep GUI");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::Exit = event {
            prepare_clean_exit(app_handle);
        }
    });
}
