//! Native Win32 single-instance coordination (Named Mutex + Named Auto-Reset Event)
//! and portable launch-intent classification for ChronoKeep GUI.

use std::sync::{Mutex, OnceLock};

/// Default per-session Named Mutex for ChronoKeep GUI single-instance lock.
pub const DEFAULT_MUTEX_NAME: &str = "Local\\ChronoKeep_SingleInstance_Mutex_v1";

/// Default per-session Named Auto-Reset Event used to wake the primary instance.
pub const DEFAULT_ACTIVATE_EVENT_NAME: &str = "Local\\ChronoKeep_SingleInstance_Activate_v1";

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LaunchIntent {
    StatsHelper(u32),
    SilentInstall,
    Uninstall,
    Minimized,
    Normal,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SecondaryInstanceAction {
    SignalAndExit,
    SilentExit,
}

/// Classifies the executable's launch intent from CLI arguments and optional executable filename.
///
/// Precedence:
/// 0. `--stats-helper <app_id>` or `--stats-helper=<app_id>` (with `app_id > 0`) -> `StatsHelper(app_id)`
/// 1. Silent install flags (`/s`, `-s`, `/silent`, `--silent`, `/quiet`, `-q`, `/install`) -> `SilentInstall`
/// 2. `--uninstall` flag or executable name containing `"uninstall"` (case-insensitive) -> `Uninstall`
/// 3. Minimized/tray flags (`--minimized`, `-m`, `--tray`) -> `Minimized`
/// 4. Default -> `Normal`
pub fn classify_launch_intent(args: &[String], exe_name: Option<&str>) -> LaunchIntent {
    for (idx, raw_arg) in args.iter().enumerate() {
        let trimmed = raw_arg.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "--stats-helper" {
            if let Some(next_arg) = args.get(idx + 1) {
                if let Ok(app_id) = next_arg.trim().parse::<u32>() {
                    if app_id > 0 {
                        return LaunchIntent::StatsHelper(app_id);
                    }
                }
            }
        } else if let Some(val_part) = lower.strip_prefix("--stats-helper=") {
            if let Ok(app_id) = val_part.trim().parse::<u32>() {
                if app_id > 0 {
                    return LaunchIntent::StatsHelper(app_id);
                }
            }
        }
    }

    let has_silent = args.iter().any(|arg| {
        matches!(
            arg.trim().to_ascii_lowercase().as_str(),
            "/s" | "-s" | "/silent" | "--silent" | "/quiet" | "-q" | "/install"
        )
    });
    if has_silent {
        return LaunchIntent::SilentInstall;
    }

    let has_uninstall_flag = args
        .iter()
        .any(|arg| arg.trim().eq_ignore_ascii_case("--uninstall"));
    let has_uninstall_exe = exe_name
        .map(|name| name.to_ascii_lowercase().contains("uninstall"))
        .unwrap_or(false);
    if has_uninstall_flag || has_uninstall_exe {
        return LaunchIntent::Uninstall;
    }

    let has_minimized = args.iter().any(|arg| {
        matches!(
            arg.trim().to_ascii_lowercase().as_str(),
            "--minimized" | "-m" | "--tray"
        )
    });
    if has_minimized {
        return LaunchIntent::Minimized;
    }

    LaunchIntent::Normal
}

/// Determines how a secondary instance should behave when another primary instance is already running.
pub fn secondary_action_for(intent: LaunchIntent) -> SecondaryInstanceAction {
    match intent {
        LaunchIntent::Normal => SecondaryInstanceAction::SignalAndExit,
        LaunchIntent::StatsHelper(_)
        | LaunchIntent::SilentInstall
        | LaunchIntent::Uninstall
        | LaunchIntent::Minimized => SecondaryInstanceAction::SilentExit,
    }
}

/// Returns whether this launch intent participates in the single-instance lock.
pub fn uses_single_instance_lock(intent: LaunchIntent) -> bool {
    matches!(intent, LaunchIntent::Normal | LaunchIntent::Minimized)
}

/// Returns whether this launch intent should create the System Tray icon and Guardian background thread.
pub fn should_create_tray_and_guardian(intent: LaunchIntent) -> bool {
    matches!(intent, LaunchIntent::Normal | LaunchIntent::Minimized)
}

/// Returns whether the main window should start hidden/minimized in the System Tray.
pub fn should_start_minimized(intent: LaunchIntent) -> bool {
    matches!(intent, LaunchIntent::Minimized)
}

pub enum AcquireOutcome {
    Primary(SingleInstanceGuard),
    AlreadyRunning,
}

static GLOBAL_GUARD: OnceLock<Mutex<Option<SingleInstanceGuard>>> = OnceLock::new();

fn global_guard_slot() -> &'static Mutex<Option<SingleInstanceGuard>> {
    GLOBAL_GUARD.get_or_init(|| Mutex::new(None))
}

/// Registers the primary instance guard globally for clean release during shutdown or self-update.
pub fn register_global_guard(guard: SingleInstanceGuard) {
    if let Ok(mut slot) = global_guard_slot().lock() {
        *slot = Some(guard);
    }
}

/// Releases the globally registered guard (idempotent).
pub fn release_global_guard() {
    let taken = global_guard_slot()
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    if let Some(mut guard) = taken {
        guard.release();
    }
}

/// Spawns the activation listener on the globally registered primary guard.
pub fn start_activation_listener<F>(on_activate: F)
where
    F: Fn() + Send + 'static,
{
    if let Ok(mut slot) = global_guard_slot().lock() {
        if let Some(guard) = slot.as_mut() {
            guard.start_listener(on_activate);
        }
    }
}

/// Acquires the default ChronoKeep single-instance lock.
pub fn acquire_primary_lock() -> AcquireOutcome {
    acquire_with_names(DEFAULT_MUTEX_NAME, DEFAULT_ACTIVATE_EVENT_NAME)
}

/// Signals an already-running ChronoKeep primary instance to restore and focus its main window.
pub fn signal_existing_instance() -> bool {
    signal_existing_instance_with_name(DEFAULT_ACTIVATE_EVENT_NAME)
}

#[cfg(target_os = "windows")]
mod imp {
    use super::AcquireOutcome;
    use cr_common::http::to_wide;
    use std::ffi::c_void;
    use std::ptr;
    use std::thread::JoinHandle;
    use std::time::Duration;

    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    const WAIT_OBJECT_0: u32 = 0x0000_0000;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const ASFW_ANY: u32 = 0xFFFF_FFFF;
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *const c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> usize;
        fn CreateEventW(
            lp_event_attributes: *const c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> usize;
        fn OpenEventW(dw_desired_access: u32, b_inherit_handle: i32, lp_name: *const u16) -> usize;
        fn SetEvent(h_event: usize) -> i32;
        fn WaitForMultipleObjects(
            n_count: u32,
            lp_handles: *const usize,
            b_wait_all: i32,
            dw_milliseconds: u32,
        ) -> u32;
        fn CloseHandle(h_object: usize) -> i32;
        fn GetLastError() -> u32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
        fn IsIconic(h_wnd: usize) -> i32;
        fn ShowWindow(h_wnd: usize, n_cmd_show: i32) -> i32;
        fn BringWindowToTop(h_wnd: usize) -> i32;
        fn SetForegroundWindow(h_wnd: usize) -> i32;
    }

    pub struct SingleInstanceGuard {
        mutex_handle: usize,
        activate_event: usize,
        shutdown_event: usize,
        listener_thread: Option<JoinHandle<()>>,
    }

    impl SingleInstanceGuard {
        pub(crate) fn empty() -> Self {
            Self {
                mutex_handle: 0,
                activate_event: 0,
                shutdown_event: 0,
                listener_thread: None,
            }
        }

        pub fn start_listener<F>(&mut self, on_activate: F)
        where
            F: Fn() + Send + 'static,
        {
            if self.listener_thread.is_some()
                || self.activate_event == 0
                || self.shutdown_event == 0
            {
                return;
            }

            let activate_event = self.activate_event;
            let shutdown_event = self.shutdown_event;

            self.listener_thread = Some(std::thread::spawn(move || {
                let handles = [activate_event, shutdown_event];
                loop {
                    let wait_res =
                        unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    if wait_res == WAIT_OBJECT_0 {
                        on_activate();
                    } else {
                        break;
                    }
                }
            }));
        }

        pub fn release(&mut self) {
            if self.shutdown_event != 0 {
                unsafe {
                    let _ = SetEvent(self.shutdown_event);
                }
            }

            if let Some(handle) = self.listener_thread.take() {
                let _ = handle.join();
            }

            if self.activate_event != 0 {
                let h = self.activate_event;
                self.activate_event = 0;
                unsafe {
                    let _ = CloseHandle(h);
                }
            }

            if self.shutdown_event != 0 {
                let h = self.shutdown_event;
                self.shutdown_event = 0;
                unsafe {
                    let _ = CloseHandle(h);
                }
            }

            if self.mutex_handle != 0 {
                let h = self.mutex_handle;
                self.mutex_handle = 0;
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            self.release();
        }
    }

    pub fn acquire_with_names(mutex_name: &str, event_name: &str) -> AcquireOutcome {
        let mutex_wide = to_wide(mutex_name);
        let mutex_handle = unsafe { CreateMutexW(ptr::null(), 0, mutex_wide.as_ptr()) };
        let last_err = unsafe { GetLastError() };

        if mutex_handle == 0 {
            if last_err == ERROR_ACCESS_DENIED {
                return AcquireOutcome::AlreadyRunning;
            }
            return AcquireOutcome::Primary(SingleInstanceGuard::empty());
        }

        if last_err == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(mutex_handle);
            }
            return AcquireOutcome::AlreadyRunning;
        }

        let event_wide = to_wide(event_name);
        let activate_event = unsafe { CreateEventW(ptr::null(), 0, 0, event_wide.as_ptr()) };
        let shutdown_event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };

        if activate_event == 0 || shutdown_event == 0 {
            if activate_event != 0 {
                unsafe {
                    let _ = CloseHandle(activate_event);
                }
            }
            if shutdown_event != 0 {
                unsafe {
                    let _ = CloseHandle(shutdown_event);
                }
            }
            return AcquireOutcome::Primary(SingleInstanceGuard {
                mutex_handle,
                activate_event: 0,
                shutdown_event: 0,
                listener_thread: None,
            });
        }

        AcquireOutcome::Primary(SingleInstanceGuard {
            mutex_handle,
            activate_event,
            shutdown_event,
            listener_thread: None,
        })
    }

    pub fn signal_existing_instance_with_name(event_name: &str) -> bool {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }

        let event_wide = to_wide(event_name);
        for attempt in 0..5 {
            let h_event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, event_wide.as_ptr()) };
            if h_event != 0 {
                let ok = unsafe { SetEvent(h_event) } != 0;
                unsafe {
                    let _ = CloseHandle(h_event);
                }
                return ok;
            }

            let err = unsafe { GetLastError() };
            if err == ERROR_FILE_NOT_FOUND && attempt < 4 {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            break;
        }

        false
    }

    pub fn bring_hwnd_to_foreground(hwnd: usize) -> bool {
        if hwnd == 0 {
            return false;
        }
        unsafe {
            if IsIconic(hwnd) != 0 {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let _ = BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd) != 0
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::AcquireOutcome;

    pub struct SingleInstanceGuard;

    impl SingleInstanceGuard {
        pub(crate) fn empty() -> Self {
            Self
        }

        pub fn start_listener<F>(&mut self, _on_activate: F)
        where
            F: Fn() + Send + 'static,
        {
        }

        pub fn release(&mut self) {}
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            self.release();
        }
    }

    pub fn acquire_with_names(_mutex_name: &str, _event_name: &str) -> AcquireOutcome {
        AcquireOutcome::Primary(SingleInstanceGuard::empty())
    }

    pub fn signal_existing_instance_with_name(_event_name: &str) -> bool {
        false
    }

    pub fn bring_hwnd_to_foreground(_hwnd: usize) -> bool {
        false
    }
}

pub use imp::{
    acquire_with_names, bring_hwnd_to_foreground, signal_existing_instance_with_name,
    SingleInstanceGuard,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn test_classify_launch_intent_and_precedence() {
        assert_eq!(
            classify_launch_intent(&s(&["ChronoKeep.exe"]), Some("ChronoKeep.exe")),
            LaunchIntent::Normal
        );

        for flag in ["/s", "-s", "/silent", "--silent", "/quiet", "-q", "/install", "/SILENT"] {
            assert_eq!(
                classify_launch_intent(&s(&["ChronoKeep.exe", flag]), Some("ChronoKeep.exe")),
                LaunchIntent::SilentInstall,
                "flag {} should classify as SilentInstall",
                flag
            );
        }

        assert_eq!(
            classify_launch_intent(&s(&["ChronoKeep.exe", "--uninstall"]), Some("ChronoKeep.exe")),
            LaunchIntent::Uninstall
        );
        assert_eq!(
            classify_launch_intent(&s(&["ChronoKeep-Uninstall.exe"]), Some("ChronoKeep-Uninstall.exe")),
            LaunchIntent::Uninstall
        );
        assert_eq!(
            classify_launch_intent(&s(&["app.exe"]), Some("UNINSTALL_chronokeep.exe")),
            LaunchIntent::Uninstall
        );

        for flag in ["--minimized", "-m", "--tray", "--MINIMIZED"] {
            assert_eq!(
                classify_launch_intent(&s(&["ChronoKeep.exe", flag]), Some("ChronoKeep.exe")),
                LaunchIntent::Minimized,
                "flag {} should classify as Minimized",
                flag
            );
        }

        // Precedence: SilentInstall > Uninstall > Minimized > Normal
        assert_eq!(
            classify_launch_intent(
                &s(&["ChronoKeep-Uninstall.exe", "--minimized", "--uninstall", "/s"]),
                Some("ChronoKeep-Uninstall.exe")
            ),
            LaunchIntent::SilentInstall
        );
        assert_eq!(
            classify_launch_intent(
                &s(&["ChronoKeep.exe", "--minimized", "--uninstall"]),
                Some("ChronoKeep.exe")
            ),
            LaunchIntent::Uninstall
        );
        assert_eq!(
            classify_launch_intent(
                &s(&["ChronoKeep-Uninstall.exe", "--tray"]),
                Some("ChronoKeep-Uninstall.exe")
            ),
            LaunchIntent::Uninstall
        );
    }

    #[test]
    fn test_secondary_action_and_lifecycle_policies() {
        assert_eq!(
            secondary_action_for(LaunchIntent::Normal),
            SecondaryInstanceAction::SignalAndExit
        );
        assert_eq!(
            secondary_action_for(LaunchIntent::Minimized),
            SecondaryInstanceAction::SilentExit
        );
        assert_eq!(
            secondary_action_for(LaunchIntent::Uninstall),
            SecondaryInstanceAction::SilentExit
        );
        assert_eq!(
            secondary_action_for(LaunchIntent::SilentInstall),
            SecondaryInstanceAction::SilentExit
        );

        assert!(uses_single_instance_lock(LaunchIntent::Normal));
        assert!(uses_single_instance_lock(LaunchIntent::Minimized));
        assert!(!uses_single_instance_lock(LaunchIntent::Uninstall));
        assert!(!uses_single_instance_lock(LaunchIntent::SilentInstall));

        assert!(should_create_tray_and_guardian(LaunchIntent::Normal));
        assert!(should_create_tray_and_guardian(LaunchIntent::Minimized));
        assert!(!should_create_tray_and_guardian(LaunchIntent::Uninstall));
        assert!(!should_create_tray_and_guardian(LaunchIntent::SilentInstall));

        assert!(should_start_minimized(LaunchIntent::Minimized));
        assert!(!should_start_minimized(LaunchIntent::Normal));
        assert!(!should_start_minimized(LaunchIntent::Uninstall));
        assert!(!should_start_minimized(LaunchIntent::SilentInstall));
    }

    // S-11: StatsHelper launch intent precedence and isolation policies
    #[test]
    fn test_stats_helper_launch_intent_precedence_and_isolation() {
        assert_eq!(
            classify_launch_intent(
                &s(&["ChronoKeep.exe", "--stats-helper", "232090"]),
                Some("ChronoKeep.exe")
            ),
            LaunchIntent::StatsHelper(232090)
        );
        assert_eq!(
            classify_launch_intent(
                &s(&["ChronoKeep.exe", "--STATS-HELPER=232090"]),
                Some("ChronoKeep.exe")
            ),
            LaunchIntent::StatsHelper(232090)
        );
        // Precedence 0 over SilentInstall / Uninstall / Minimized
        assert_eq!(
            classify_launch_intent(
                &s(&[
                    "ChronoKeep-Uninstall.exe",
                    "/s",
                    "--uninstall",
                    "--minimized",
                    "--stats-helper",
                    "730"
                ]),
                Some("ChronoKeep-Uninstall.exe")
            ),
            LaunchIntent::StatsHelper(730)
        );
        // Invalid app_id (0 or missing) falls through to Normal
        assert_eq!(
            classify_launch_intent(
                &s(&["ChronoKeep.exe", "--stats-helper", "0"]),
                Some("ChronoKeep.exe")
            ),
            LaunchIntent::Normal
        );
        assert_eq!(
            classify_launch_intent(
                &s(&["ChronoKeep.exe", "--stats-helper"]),
                Some("ChronoKeep.exe")
            ),
            LaunchIntent::Normal
        );
        assert_eq!(
            classify_launch_intent(
                &s(&["ChronoKeep.exe", "--stats-helper=abc"]),
                Some("ChronoKeep.exe")
            ),
            LaunchIntent::Normal
        );

        let intent = LaunchIntent::StatsHelper(232090);
        assert_eq!(secondary_action_for(intent), SecondaryInstanceAction::SilentExit);
        assert!(!uses_single_instance_lock(intent));
        assert!(!should_create_tray_and_guardian(intent));
        assert!(!should_start_minimized(intent));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_win32_single_instance_full_lifecycle() {
        use std::sync::mpsc;
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mutex_name = format!("Local\\ChronoKeep_Test_Mutex_{}_{}", pid, nanos);
        let event_name = format!("Local\\ChronoKeep_Test_Event_{}_{}", pid, nanos);

        // 1. First acquisition must succeed as Primary
        let mut primary_guard = match acquire_with_names(&mutex_name, &event_name) {
            AcquireOutcome::Primary(g) => g,
            AcquireOutcome::AlreadyRunning => {
                panic!("First acquisition with unique names must be Primary")
            }
        };

        // 2. Concurrent acquisition must report AlreadyRunning
        match acquire_with_names(&mutex_name, &event_name) {
            AcquireOutcome::AlreadyRunning => {}
            AcquireOutcome::Primary(_) => {
                panic!("Second concurrent acquisition must report AlreadyRunning")
            }
        }

        // 3. Activation listener must wake when signaled by secondary instance
        let (tx, rx) = mpsc::channel::<()>();
        primary_guard.start_listener(move || {
            let _ = tx.send(());
        });

        assert!(
            signal_existing_instance_with_name(&event_name),
            "signal_existing_instance_with_name must succeed while primary is alive"
        );
        assert!(
            rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "Activation callback must fire promptly after signal"
        );

        // 4. Explicit release (and subsequent drop) must be idempotent and free all handles
        primary_guard.release();
        drop(primary_guard);

        // 5. After release/drop, a new acquisition (e.g. post-update restart) must succeed as Primary
        let mut reacquired = match acquire_with_names(&mutex_name, &event_name) {
            AcquireOutcome::Primary(g) => g,
            AcquireOutcome::AlreadyRunning => {
                panic!("Re-acquisition after release/drop must succeed as Primary")
            }
        };
        reacquired.release();
    }
}
