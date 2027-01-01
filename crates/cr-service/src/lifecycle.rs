//! Lifecycle management, Steam process monitoring, and structured logging.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

#[cfg(target_os = "windows")]
#[repr(C)]
#[allow(non_snake_case)]
struct SYSTEMTIME {
    wYear: u16,
    wMonth: u16,
    wDayOfWeek: u16,
    wDay: u16,
    wHour: u16,
    wMinute: u16,
    wSecond: u16,
    wMilliseconds: u16,
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(lpSystemTime: *mut SYSTEMTIME);
}

pub fn get_local_timestamp_str() -> String {
    #[cfg(target_os = "windows")]
    {
        let mut st = SYSTEMTIME {
            wYear: 0,
            wMonth: 0,
            wDayOfWeek: 0,
            wDay: 0,
            wHour: 0,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        unsafe { GetLocalTime(&mut st) };
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        "1970-01-01 00:00:00".to_string()
    }
}

static WATCHING_PID: AtomicU32 = AtomicU32::new(0);

pub fn ensure_parent_watcher(pid: u32, log_path: Arc<PathBuf>) {
    if pid == 0 {
        return;
    }
    if WATCHING_PID
        .compare_exchange(0, pid, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    #[cfg(target_os = "windows")]
    {
        std::thread::spawn(move || {
            type HANDLE = *mut std::ffi::c_void;
            #[link(name = "kernel32")]
            extern "system" {
                fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> HANDLE;
                fn WaitForSingleObject(hHandle: HANDLE, dwMilliseconds: u32) -> u32;
                fn CloseHandle(hObject: HANDLE) -> i32;
            }
            const SYNCHRONIZE: u32 = 0x0010_0000;
            const INFINITE: u32 = 0xFFFF_FFFF;

            let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                log_msg(
                    &log_path,
                    &format!(
                        "[Lifecycle] Nao foi possivel abrir handle de sincronizacao para Steam PID={}",
                        pid
                    ),
                );
                return;
            }

            log_msg(
                &log_path,
                &format!(
                    "[Lifecycle] Monitorando encerramento do processo Steam (PID={})...",
                    pid
                ),
            );

            unsafe {
                WaitForSingleObject(handle, INFINITE);
                CloseHandle(handle);
            }

            if cr_common::gdrive_rate_limit::is_rate_limited_now() {
                log_msg(
                    &log_path,
                    &format!(
                        "[INFO] [Lifecycle] Processo Steam (PID={}) encerrou durante pausa de rate limit do Google Drive. Usando drenagem rapida (<= 5s) e preservando pendencias no Cofre Local.",
                        pid
                    ),
                );
            } else {
                log_msg(
                    &log_path,
                    &format!(
                        "[INFO] [Lifecycle] Processo Steam (PID={}) encerrou. Drenando uploads pendentes antes de finalizar chrono-daemon.exe...",
                        pid
                    ),
                );
            }

            crate::gdrive::wait_for_all_uploads(
                std::time::Duration::from_secs(25),
                Some(log_path.as_ref()),
            );

            if let Some(exe_dir) = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            {
                if cr_common::config::load_guardian_enabled(Some(&exe_dir)) {
                    for _ in 0..6 {
                        let (th, dh) = cr_common::config::auto_heal_steam_dir(&exe_dir);
                        if th || dh {
                            log_msg(
                                &log_path,
                                &format!(
                                    "[Guardian] Auto-cura aplicada no encerramento da Steam (opensteamtool.toml={}, cloud_redirect.dll={})",
                                    th, dh
                                ),
                            );
                        }
                        std::thread::sleep(std::time::Duration::from_millis(500));
                    }
                }
            }

            std::thread::sleep(std::time::Duration::from_millis(150));
            std::process::exit(0);
        });
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = log_path;
    }
}

pub static DEBUG_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn is_debug_mode() -> bool {
    DEBUG_MODE.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_debug_mode(enabled: bool) {
    DEBUG_MODE.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

pub fn log_msg(log_path: &Path, msg: &str) {
    let (tag, clean_msg) = if let Some(rest) = msg.strip_prefix("[DEBUG]") {
        ("[DEBUG]", rest.trim())
    } else if let Some(rest) = msg.strip_prefix("[WARN]") {
        ("[WARN]", rest.trim())
    } else if let Some(rest) = msg.strip_prefix("[WARNING]") {
        ("[WARN]", rest.trim())
    } else if let Some(rest) = msg.strip_prefix("[AVISO]") {
        ("[WARN]", rest.trim())
    } else if let Some(rest) = msg.strip_prefix("[ERROR]") {
        ("[ERROR]", rest.trim())
    } else if let Some(rest) = msg.strip_prefix("[ERRO]") {
        ("[ERROR]", rest.trim())
    } else if let Some(rest) = msg.strip_prefix("[FALHA]") {
        ("[ERROR]", rest.trim())
    } else if let Some(rest) = msg.strip_prefix("[INFO]") {
        ("[INFO]", rest.trim())
    } else {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("aviso") || lower.contains("warn") {
            ("[WARN]", msg.trim())
        } else if (lower.contains("erro") && !lower.contains("encerr")) || lower.contains("falha") || lower.contains("error") {
            ("[ERROR]", msg.trim())
        } else {
            ("[INFO]", msg.trim())
        }
    };
    let line = format!("[{}][chrono-daemon]{} {}\r\n", get_local_timestamp_str(), tag, clean_msg);
    print!("{}", line);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = f.write_all(line.as_bytes());
        let _ = f.flush();
    }
}

pub fn log_debug(log_path: &Path, msg: &str) {
    if is_debug_mode() {
        let clean = msg.strip_prefix("[DEBUG]").map(|s| s.trim()).unwrap_or_else(|| msg.trim());
        let line = format!("[{}][chrono-daemon][DEBUG] {}\r\n", get_local_timestamp_str(), clean);
        print!("{}", line);
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
        }
    }
}

static LAST_GUI_LAUNCH_STEAM_PID: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuiLaunchPlan {
    Disabled,
    MissingExecutable { configured_path: Option<PathBuf> },
    Launch(PathBuf),
}

pub fn try_claim_steam_gui_launch(slot: &AtomicU32, steam_pid: u32) -> bool {
    if steam_pid == 0 {
        return false;
    }
    slot.swap(steam_pid, Ordering::AcqRel) != steam_pid
}

pub fn resolve_gui_launch_plan(steam_dir: &Path) -> GuiLaunchPlan {
    if !cr_common::config::load_launch_gui_with_steam(Some(steam_dir)) {
        return GuiLaunchPlan::Disabled;
    }

    let configured = cr_common::config::load_gui_exe_path(Some(steam_dir));
    if let Some(ref p) = configured {
        if p.is_file() {
            return GuiLaunchPlan::Launch(p.clone());
        }
    }

    if configured.is_none() {
        let fallback = steam_dir.join("ChronoKeep.exe");
        if fallback.is_file() {
            return GuiLaunchPlan::Launch(fallback);
        }
    }

    GuiLaunchPlan::MissingExecutable {
        configured_path: configured,
    }
}

pub fn maybe_launch_gui_for_steam(steam_dir: PathBuf, steam_pid: u32, log_path: Arc<PathBuf>) {
    if !try_claim_steam_gui_launch(&LAST_GUI_LAUNCH_STEAM_PID, steam_pid) {
        return;
    }

    std::thread::spawn(move || match resolve_gui_launch_plan(&steam_dir) {
        GuiLaunchPlan::Disabled => {
            log_debug(
                &log_path,
                "[AutoLaunch] Abertura automatica da GUI com a Steam desativada.",
            );
        }
        GuiLaunchPlan::MissingExecutable { configured_path } => {
            log_msg(
                &log_path,
                &format!(
                    "[INFO] [AutoLaunch] ChronoKeep.exe nao encontrado no caminho salvo ({:?}); ignorando abertura automatica sem afetar a Steam.",
                    configured_path
                ),
            );
        }
        GuiLaunchPlan::Launch(exe_path) => {
            let mut cmd = std::process::Command::new(&exe_path);
            cmd.arg("--minimized");
            if let Some(parent) = exe_path.parent() {
                cmd.current_dir(parent);
            }

            match cmd.spawn() {
                Ok(_) => {
                    log_msg(
                        &log_path,
                        &format!(
                            "[INFO] [AutoLaunch] Iniciando ChronoKeep GUI minimizado na bandeja: {}",
                            exe_path.display()
                        ),
                    );
                }
                Err(err) => {
                    log_msg(
                        &log_path,
                        &format!(
                            "[WARN] [AutoLaunch] Nao foi possivel iniciar ChronoKeep GUI ({}): {}",
                            exe_path.display(),
                            err
                        ),
                    );
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn make_temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ck_test_lifecycle_{}_{}_{}",
            tag,
            std::process::id(),
            nanos
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn test_try_claim_steam_gui_launch_deduplicates_pid_and_ignores_zero() {
        let slot = AtomicU32::new(0);
        assert!(!try_claim_steam_gui_launch(&slot, 0));
        assert!(try_claim_steam_gui_launch(&slot, 4242));
        assert!(!try_claim_steam_gui_launch(&slot, 4242));
        assert!(try_claim_steam_gui_launch(&slot, 5353));
        assert!(!try_claim_steam_gui_launch(&slot, 5353));
    }

    #[test]
    fn test_resolve_gui_launch_plan_enabled_disabled_and_missing() {
        let dir = make_temp_dir("s5_plan");
        let ini_path = dir.join("chronokeep.ini");

        // 1. Disabled -> GuiLaunchPlan::Disabled
        fs::write(&ini_path, "launch_gui_with_steam=false\r\n").unwrap();
        assert_eq!(resolve_gui_launch_plan(&dir), GuiLaunchPlan::Disabled);

        // 2. Enabled with existing gui_exe_path -> Launch(path)
        let fake_exe = dir.join("portable").join("ChronoKeep.exe");
        fs::create_dir_all(fake_exe.parent().unwrap()).unwrap();
        fs::write(&fake_exe, b"fake-exe").unwrap();
        fs::write(
            &ini_path,
            format!(
                "launch_gui_with_steam=true\r\ngui_exe_path={}\r\n",
                fake_exe.display()
            ),
        )
        .unwrap();
        assert_eq!(
            resolve_gui_launch_plan(&dir),
            GuiLaunchPlan::Launch(fake_exe.clone())
        );

        // 3. Enabled with moved/missing configured path -> MissingExecutable { configured_path: Some(...) }
        let missing_exe = dir.join("moved_away").join("ChronoKeep.exe");
        fs::write(
            &ini_path,
            format!(
                "launch_gui_with_steam=true\r\ngui_exe_path={}\r\n",
                missing_exe.display()
            ),
        )
        .unwrap();
        assert_eq!(
            resolve_gui_launch_plan(&dir),
            GuiLaunchPlan::MissingExecutable {
                configured_path: Some(missing_exe),
            }
        );

        // 4. Enabled with no configured path and no ChronoKeep.exe in steam_dir -> MissingExecutable { configured_path: None }
        fs::write(&ini_path, "launch_gui_with_steam=true\r\n").unwrap();
        assert_eq!(
            resolve_gui_launch_plan(&dir),
            GuiLaunchPlan::MissingExecutable {
                configured_path: None,
            }
        );

        // 5. Fallback when no gui_exe_path is configured, but ChronoKeep.exe exists in steam_dir
        let steam_exe = dir.join("ChronoKeep.exe");
        fs::write(&steam_exe, b"fallback-exe").unwrap();
        assert_eq!(
            resolve_gui_launch_plan(&dir),
            GuiLaunchPlan::Launch(steam_exe)
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
