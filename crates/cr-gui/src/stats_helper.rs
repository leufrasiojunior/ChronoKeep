//! Isolated `--stats-helper <appId>` CLI subprocess and Win64 `steamclient64.dll` FFI bridge.
//!
//! Runs inside a short-lived child instance of `ChronoKeep.exe` with per-process `SteamAppId`
//! and `SteamGameId` environment variables, communicating via structured JSON over stdin/stdout.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const DEFAULT_HELPER_TIMEOUT_MS: u64 = 15_000;

fn default_timeout_ms() -> u64 {
    DEFAULT_HELPER_TIMEOUT_MS
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StatsHelperRequest {
    pub app_id: u32,
    #[serde(default)]
    pub fetch_only: bool,
    #[serde(default)]
    pub achievements: HashMap<String, bool>,
    #[serde(default)]
    pub stats: HashMap<String, f64>,
    #[serde(default)]
    pub stat_types: HashMap<String, String>,
    #[serde(default)]
    pub reset_all_stats: Option<bool>,
    #[serde(default)]
    pub read_achievements: Vec<String>,
    #[serde(default)]
    pub read_stats: Vec<(String, String)>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

impl Default for StatsHelperRequest {
    fn default() -> Self {
        Self {
            app_id: 0,
            fetch_only: false,
            achievements: HashMap::new(),
            stats: HashMap::new(),
            stat_types: HashMap::new(),
            reset_all_stats: None,
            read_achievements: Vec::new(),
            read_stats: Vec::new(),
            timeout_ms: DEFAULT_HELPER_TIMEOUT_MS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct HelperAchievementState {
    pub unlocked: bool,
    pub unlock_time: u32,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StatsHelperResponse {
    pub ok: bool,
    pub outcome: String,
    #[serde(default)]
    pub steam_id64: u64,
    #[serde(default)]
    pub store_result: i32,
    #[serde(default)]
    pub achievements: HashMap<String, HelperAchievementState>,
    #[serde(default)]
    pub stats: HashMap<String, f64>,
    #[serde(default)]
    pub rejected_achievements: Vec<String>,
    #[serde(default)]
    pub rejected_stats: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
}

impl StatsHelperResponse {
    pub fn failed(err: impl Into<String>) -> Self {
        Self {
            ok: false,
            outcome: "Failed".to_string(),
            steam_id64: 0,
            store_result: 0,
            achievements: HashMap::new(),
            stats: HashMap::new(),
            rejected_achievements: Vec::new(),
            rejected_stats: Vec::new(),
            error: Some(err.into()),
        }
    }
}

/// Steamworks `CallbackMsg_t` (x64 layout: 24 bytes with `#pragma pack(push, 8)`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct CallbackMsgT {
    pub m_h_steam_user: i32,
    pub m_i_callback: i32,
    pub m_pub_param: *mut u8,
    pub m_cub_param: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveVerificationResult {
    pub outcome: String,
    pub rejected_achievements: Vec<String>,
    pub rejected_stats: Vec<String>,
}

/// Evaluates whether a Live `StoreStats` round-trip was fully accepted (`SavedLive`),
/// partially rejected (`LivePartialReject`), or completely rejected (`LiveRejected`)
/// across achievements, stats (`Integer`, `Float`, `AverageRate` with fallback), and `ResetAllStats`.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_live_verification_full(
    requested_achs: &HashMap<String, bool>,
    requested_stats: &HashMap<String, f64>,
    stat_types: &HashMap<String, String>,
    reset_all_stats: Option<bool>,
    reset_call_ok: bool,
    api_rejected_achs: &HashSet<String>,
    api_rejected_stats: &HashSet<String>,
    avgrate_fallback_stats: &HashSet<String>,
    readback_achs: &HashMap<String, HelperAchievementState>,
    readback_stats: &HashMap<String, f64>,
    store_result: i32,
) -> LiveVerificationResult {
    if reset_all_stats.is_some() {
        let outcome = if reset_call_ok && store_result == 1 {
            "SavedLive".to_string()
        } else {
            "LiveRejected".to_string()
        };
        return LiveVerificationResult {
            outcome,
            rejected_achievements: Vec::new(),
            rejected_stats: Vec::new(),
        };
    }

    if store_result != 1 {
        let mut all_achs: Vec<String> = requested_achs.keys().cloned().collect();
        all_achs.sort();
        let mut all_stats: Vec<String> = requested_stats.keys().cloned().collect();
        all_stats.sort();
        return LiveVerificationResult {
            outcome: "LiveRejected".to_string(),
            rejected_achievements: all_achs,
            rejected_stats: all_stats,
        };
    }

    let mut rejected_achievements: Vec<String> = Vec::new();
    for (api_name, &desired) in requested_achs {
        if api_rejected_achs.contains(api_name) {
            rejected_achievements.push(api_name.clone());
            continue;
        }
        match readback_achs.get(api_name) {
            Some(actual) if actual.unlocked == desired => {}
            _ => rejected_achievements.push(api_name.clone()),
        }
    }
    for rej in api_rejected_achs {
        if !rejected_achievements.contains(rej) {
            rejected_achievements.push(rej.clone());
        }
    }
    rejected_achievements.sort();

    let mut rejected_stats: Vec<String> = Vec::new();
    for (api_name, &desired) in requested_stats {
        if api_rejected_stats.contains(api_name) {
            rejected_stats.push(api_name.clone());
            continue;
        }
        let kind = stat_types
            .get(api_name)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_else(|| "int".to_string());
        let is_avgrate = kind == "average_rate" || kind == "avgrate";
        if is_avgrate && avgrate_fallback_stats.contains(api_name) {
            // UpdateAvgRateStat succeeded with EResult == 1; real moving-average value comes from readback
            continue;
        }
        if kind == "float" || is_avgrate {
            let tol = 1e-3_f32.max((desired.abs() as f32) * 1e-4_f32);
            match readback_stats.get(api_name) {
                Some(&actual) if (actual as f32 - desired as f32).abs() <= tol => {}
                _ => rejected_stats.push(api_name.clone()),
            }
        } else {
            match readback_stats.get(api_name) {
                Some(&actual) if (actual.round() as i32) == (desired.round() as i32) => {}
                _ => rejected_stats.push(api_name.clone()),
            }
        }
    }
    for rej in api_rejected_stats {
        if !rejected_stats.contains(rej) {
            rejected_stats.push(rej.clone());
        }
    }
    rejected_stats.sort();

    let total_req = requested_achs.len() + requested_stats.len();
    let total_rej = rejected_achievements.len() + rejected_stats.len();
    let outcome = if total_rej == 0 {
        "SavedLive".to_string()
    } else if total_req > 0 && total_rej >= total_req {
        "LiveRejected".to_string()
    } else {
        "LivePartialReject".to_string()
    };

    LiveVerificationResult {
        outcome,
        rejected_achievements,
        rejected_stats,
    }
}

/// Evaluates whether a Live `StoreStats` round-trip was fully accepted (`SavedLive`),
/// partially rejected (`LivePartialReject`), or completely rejected (`LiveRejected`).
#[allow(dead_code)]
pub fn evaluate_live_verification(
    requested_achs: &HashMap<String, bool>,
    readback_achs: &HashMap<String, HelperAchievementState>,
    store_result: i32,
) -> (String, Vec<String>) {
    if store_result != 1 {
        let mut all_req: Vec<String> = requested_achs.keys().cloned().collect();
        all_req.sort();
        return ("LiveRejected".to_string(), all_req);
    }

    let mut rejected: Vec<String> = Vec::new();
    for (api_name, &desired) in requested_achs {
        match readback_achs.get(api_name) {
            Some(actual) if actual.unlocked == desired => {}
            _ => rejected.push(api_name.clone()),
        }
    }
    rejected.sort();

    if rejected.is_empty() {
        ("SavedLive".to_string(), rejected)
    } else if !requested_achs.is_empty() && rejected.len() == requested_achs.len() {
        ("LiveRejected".to_string(), rejected)
    } else {
        ("LivePartialReject".to_string(), rejected)
    }
}

/// CLI entrypoint for `ChronoKeep.exe --stats-helper <app_id>`.
/// Reads a JSON `StatsHelperRequest` from stdin, executes against `steamclient64.dll`,
/// writes a single JSON `StatsHelperResponse` to stdout, and exits cleanly.
pub fn run_stats_helper_cli(app_id: u32) -> i32 {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return 1;
    }

    let resp = match serde_json::from_str::<StatsHelperRequest>(&input) {
        Ok(mut req) => {
            if req.app_id == 0 {
                req.app_id = app_id;
            }
            if req.app_id != app_id {
                StatsHelperResponse::failed(format!(
                    "AppID mismatch: CLI argument {} != request payload {}",
                    app_id, req.app_id
                ))
            } else {
                execute_live_steam_request(&req)
            }
        }
        Err(e) => StatsHelperResponse::failed(format!("Invalid stats-helper JSON payload: {}", e)),
    };

    let Ok(out_bytes) = serde_json::to_vec(&resp) else {
        return 1;
    };
    let mut stdout = std::io::stdout();
    if stdout.write_all(&out_bytes).is_err() || stdout.flush().is_err() {
        return 1;
    }
    0
}

/// Spawns `ChronoKeep.exe --stats-helper <app_id>` without `CREATE_NO_WINDOW` (Windows Defender mitigation),
/// pipes the JSON request over stdin, enforces a strict timeout, and decodes the JSON response.
pub fn invoke_stats_helper(steam_dir: &Path, req: &StatsHelperRequest) -> StatsHelperResponse {
    let Ok(exe_path) = std::env::current_exe() else {
        return StatsHelperResponse::failed("Unable to resolve current ChronoKeep executable path");
    };

    let Ok(payload) = serde_json::to_vec(req) else {
        return StatsHelperResponse::failed("Failed to serialize stats-helper request");
    };

    let mut cmd = Command::new(&exe_path);
    cmd.args(["--stats-helper", &req.app_id.to_string()])
        .env("SteamAppId", req.app_id.to_string())
        .env("SteamGameId", req.app_id.to_string())
        .env("CHRONOKEEP_STEAM_DIR", steam_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // IMPORTANT: Do NOT set CREATE_NO_WINDOW here (ChronoKeep.exe uses `#![windows_subsystem = "windows"]`).
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return StatsHelperResponse::failed(format!(
                "Failed to spawn --stats-helper subprocess: {}",
                e
            ));
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        if let Err(e) = stdin.write_all(&payload) {
            let _ = child.kill();
            let _ = child.wait();
            return StatsHelperResponse::failed(format!(
                "Failed writing payload to --stats-helper stdin: {}",
                e
            ));
        }
        // Dropping stdin closes EOF so child proceeds immediately
    }

    // Drain stdout and stderr concurrently to avoid pipe buffer deadlocks
    let stdout_handle = child.stdout.take().map(|mut out| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut err| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf);
            buf
        })
    });

    let effective_timeout = Duration::from_millis(
        req.timeout_ms
            .max(1_000)
            .saturating_add(5_000),
    );
    let started = Instant::now();
    let mut timed_out = false;

    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) => {
                if started.elapsed() >= effective_timeout {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return StatsHelperResponse::failed(format!(
                    "Failed waiting on --stats-helper process: {}",
                    e
                ));
            }
        }
    }

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if timed_out {
        return StatsHelperResponse::failed(format!(
            "Steam live stats helper timed out after {} ms",
            effective_timeout.as_millis()
        ));
    }

    if stdout_bytes.is_empty() {
        let stderr_str = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
        let detail = if stderr_str.is_empty() {
            "empty stdout from --stats-helper".to_string()
        } else {
            stderr_str
        };
        return StatsHelperResponse::failed(format!(
            "Steam live stats helper exited without response: {}",
            detail
        ));
    }

    match serde_json::from_slice::<StatsHelperResponse>(&stdout_bytes) {
        Ok(resp) => resp,
        Err(e) => StatsHelperResponse::failed(format!(
            "Failed to parse --stats-helper JSON output: {}",
            e
        )),
    }
}

#[cfg(target_os = "windows")]
fn execute_live_steam_request(req: &StatsHelperRequest) -> StatsHelperResponse {
    steam_client_ffi::execute(req)
}

#[cfg(not(target_os = "windows"))]
fn execute_live_steam_request(_req: &StatsHelperRequest) -> StatsHelperResponse {
    StatsHelperResponse::failed("steamclient64.dll live bridge is only available on Windows")
}

#[cfg(target_os = "windows")]
mod steam_client_ffi {
    use super::{
        evaluate_live_verification_full, CallbackMsgT, HelperAchievementState, StatsHelperRequest,
        StatsHelperResponse,
    };
    use cr_common::http::to_wide;
    use std::collections::{HashMap, HashSet};
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::path::PathBuf;
    use std::ptr;
    use std::time::{Duration, Instant};

    const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x0000_0008;
    const K_I_CALLBACK_USER_STATS_RECEIVED: i32 = 1101;
    const K_I_CALLBACK_USER_STATS_STORED: i32 = 1102;
    const K_E_RESULT_OK: i32 = 1;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(lp_lib_file_name: *const u16, h_file: usize, dw_flags: u32) -> usize;
        fn GetProcAddress(h_module: usize, lp_proc_name: *const c_char) -> *const c_void;
        fn FreeLibrary(h_lib_module: usize) -> i32;
    }

    // Export signatures from steamclient64.dll (R01: C++ bool -> u8)
    type FnCreateInterface = unsafe extern "C" fn(*const c_char, *mut i32) -> *mut c_void;
    type FnSteamBGetCallback = unsafe extern "C" fn(i32, *mut CallbackMsgT) -> u8;
    type FnSteamFreeLastCallback = unsafe extern "C" fn(i32);

    // ISteamClient018 vtable slots
    type FnCreateSteamPipe = unsafe extern "C" fn(*mut c_void) -> i32;
    type FnBReleaseSteamPipe = unsafe extern "C" fn(*mut c_void, i32) -> u8;
    type FnConnectToGlobalUser = unsafe extern "C" fn(*mut c_void, i32) -> i32;
    type FnReleaseUser = unsafe extern "C" fn(*mut c_void, i32, i32);
    type FnGetISteamUser =
        unsafe extern "C" fn(*mut c_void, i32, i32, *const c_char) -> *mut c_void;
    type FnGetISteamUserStats =
        unsafe extern "C" fn(*mut c_void, i32, i32, *const c_char) -> *mut c_void;

    // ISteamUser012 vtable slots
    type FnBLoggedOn = unsafe extern "C" fn(*mut c_void) -> u8;
    // MSVC x64 CSteamID return uses hidden sret pointer in RDX
    type FnGetSteamId = unsafe extern "C" fn(*mut c_void, *mut u64) -> *mut u64;

    // ISteamUserStats013 vtable slots (MSVC x64 overload ordering: float precedes int32)
    type FnGetStatFloat = unsafe extern "C" fn(*mut c_void, *const c_char, *mut f32) -> u8;
    type FnGetStatInt32 = unsafe extern "C" fn(*mut c_void, *const c_char, *mut i32) -> u8;
    type FnSetStatFloat = unsafe extern "C" fn(*mut c_void, *const c_char, f32) -> u8;
    type FnSetStatInt32 = unsafe extern "C" fn(*mut c_void, *const c_char, i32) -> u8;
    type FnUpdateAvgRateStat = unsafe extern "C" fn(*mut c_void, *const c_char, f32, f64) -> u8;
    #[allow(dead_code)]
    type FnGetAchievement = unsafe extern "C" fn(*mut c_void, *const c_char, *mut u8) -> u8;
    type FnSetAchievement = unsafe extern "C" fn(*mut c_void, *const c_char) -> u8;
    type FnClearAchievement = unsafe extern "C" fn(*mut c_void, *const c_char) -> u8;
    type FnGetAchievementAndUnlockTime =
        unsafe extern "C" fn(*mut c_void, *const c_char, *mut u8, *mut u32) -> u8;
    type FnStoreStats = unsafe extern "C" fn(*mut c_void) -> u8;
    type FnGetAchievementDisplayAttribute =
        unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> *const c_char;
    type FnGetNumAchievements = unsafe extern "C" fn(*mut c_void) -> u32;
    type FnGetAchievementName = unsafe extern "C" fn(*mut c_void, u32) -> *const c_char;
    type FnRequestUserStats = unsafe extern "C" fn(*mut c_void, u64) -> u64;
    type FnResetAllStats = unsafe extern "C" fn(*mut c_void, u8) -> u8;

    #[inline]
    unsafe fn vtable_slot(this: *mut c_void, slot: usize) -> *const c_void {
        let vtbl = *(this as *const *const *const c_void);
        *vtbl.add(slot)
    }

    struct SteamSessionGuard {
        hmod: usize,
        client: *mut c_void,
        pipe: i32,
        user: i32,
    }

    impl Drop for SteamSessionGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.client.is_null() {
                    if self.user != 0 && self.pipe != 0 {
                        let release_user: FnReleaseUser =
                            std::mem::transmute(vtable_slot(self.client, 4));
                        release_user(self.client, self.pipe, self.user);
                    }
                    if self.pipe != 0 {
                        let release_pipe: FnBReleaseSteamPipe =
                            std::mem::transmute(vtable_slot(self.client, 1));
                        let _ = release_pipe(self.client, self.pipe);
                    }
                }
                if self.hmod != 0 {
                    let _ = FreeLibrary(self.hmod);
                }
            }
        }
    }

    fn resolve_steamclient64_path() -> PathBuf {
        if let Ok(env_dir) = std::env::var("CHRONOKEEP_STEAM_DIR") {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                let candidate = PathBuf::from(trimmed).join("steamclient64.dll");
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
        let detected = cr_common::config::detect_default_steam_dir();
        PathBuf::from(detected).join("steamclient64.dll")
    }

    unsafe fn wait_for_stats_callback(
        pipe: i32,
        b_get_callback: FnSteamBGetCallback,
        free_last_callback: FnSteamFreeLastCallback,
        expected_callback_id: i32,
        expected_app_id: u32,
        timeout: Duration,
    ) -> Result<i32, String> {
        let deadline = Instant::now() + timeout;
        let mut msg = CallbackMsgT {
            m_h_steam_user: 0,
            m_i_callback: 0,
            m_pub_param: ptr::null_mut(),
            m_cub_param: 0,
        };

        while Instant::now() < deadline {
            while b_get_callback(pipe, &mut msg) != 0 {
                let cb_id = msg.m_i_callback;
                let mut matched_result: Option<i32> = None;

                if cb_id == expected_callback_id
                    && !msg.m_pub_param.is_null()
                    && msg.m_cub_param >= 12
                {
                    let game_id = ptr::read_unaligned(msg.m_pub_param as *const u64);
                    let cb_app_id = (game_id & 0x00FF_FFFF) as u32;
                    let e_result = ptr::read_unaligned(msg.m_pub_param.add(8) as *const i32);
                    if cb_app_id == 0 || cb_app_id == expected_app_id {
                        matched_result = Some(e_result);
                    }
                }

                free_last_callback(pipe);

                if let Some(res) = matched_result {
                    return Ok(res);
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        Err(format!(
            "Timed out waiting for Steam callback {} ({} ms)",
            expected_callback_id,
            timeout.as_millis()
        ))
    }

    unsafe fn read_achievements_from_steam(
        user_stats: *mut c_void,
        extra_names: &[String],
    ) -> HashMap<String, HelperAchievementState> {
        let get_display_attr: FnGetAchievementDisplayAttribute =
            std::mem::transmute(vtable_slot(user_stats, 11));
        let get_num_achs: FnGetNumAchievements =
            std::mem::transmute(vtable_slot(user_stats, 13));
        let get_ach_name: FnGetAchievementName =
            std::mem::transmute(vtable_slot(user_stats, 14));
        let get_ach_and_time: FnGetAchievementAndUnlockTime =
            std::mem::transmute(vtable_slot(user_stats, 8));

        let mut names: HashSet<String> = HashSet::new();
        let num = get_num_achs(user_stats);
        for i in 0..num {
            let ptr_name = get_ach_name(user_stats, i);
            if !ptr_name.is_null() {
                if let Ok(s) = CStr::from_ptr(ptr_name).to_str() {
                    if !s.is_empty() {
                        names.insert(s.to_string());
                    }
                }
            }
        }
        for name in extra_names {
            if !name.is_empty() {
                names.insert(name.clone());
            }
        }

        let mut out = HashMap::with_capacity(names.len());
        for api_name in names {
            let Ok(c_name) = CString::new(api_name.as_str()) else {
                continue;
            };
            let mut achieved: u8 = 0;
            let mut unlock_time: u32 = 0;
            let ok = get_ach_and_time(
                user_stats,
                c_name.as_ptr(),
                &mut achieved,
                &mut unlock_time,
            );
            if ok != 0 {
                let read_attr = |key: &[u8]| -> String {
                    let p = get_display_attr(
                        user_stats,
                        c_name.as_ptr(),
                        key.as_ptr() as *const c_char,
                    );
                    if p.is_null() {
                        String::new()
                    } else {
                        CStr::from_ptr(p).to_string_lossy().into_owned()
                    }
                };
                let display_name = read_attr(b"name\0");
                let description = read_attr(b"desc\0");
                let hidden_raw = read_attr(b"hidden\0");
                let hidden = matches!(
                    hidden_raw.trim().to_ascii_lowercase().as_str(),
                    "1" | "true"
                );
                let unlocked = achieved != 0;
                out.insert(
                    api_name,
                    HelperAchievementState {
                        unlocked,
                        unlock_time: if unlocked { unlock_time } else { 0 },
                        display_name,
                        description,
                        hidden,
                    },
                );
            }
        }
        out
    }

    unsafe fn read_stats_from_steam(
        user_stats: *mut c_void,
        read_stats: &[(String, String)],
    ) -> HashMap<String, f64> {
        let get_stat_float: FnGetStatFloat = std::mem::transmute(vtable_slot(user_stats, 0));
        let get_stat_int: FnGetStatInt32 = std::mem::transmute(vtable_slot(user_stats, 1));

        let mut out = HashMap::new();
        for (api_name, stat_kind) in read_stats {
            let Ok(c_name) = CString::new(api_name.as_str()) else {
                continue;
            };
            let is_float = matches!(
                stat_kind.trim().to_ascii_lowercase().as_str(),
                "float" | "average_rate" | "avgrate"
            );
            if is_float {
                let mut val: f32 = 0.0;
                if get_stat_float(user_stats, c_name.as_ptr(), &mut val) != 0 {
                    out.insert(api_name.clone(), val as f64);
                }
            } else {
                let mut val: i32 = 0;
                if get_stat_int(user_stats, c_name.as_ptr(), &mut val) != 0 {
                    out.insert(api_name.clone(), val as f64);
                }
            }
        }
        out
    }

    pub fn execute(req: &StatsHelperRequest) -> StatsHelperResponse {
        let dll_path = resolve_steamclient64_path();
        if !dll_path.is_file() {
            return StatsHelperResponse::failed(format!(
                "steamclient64.dll not found at {}",
                dll_path.display()
            ));
        }

        let wide_path = to_wide(&dll_path.to_string_lossy());
        let hmod = unsafe { LoadLibraryExW(wide_path.as_ptr(), 0, LOAD_WITH_ALTERED_SEARCH_PATH) };
        if hmod == 0 {
            return StatsHelperResponse::failed(format!(
                "LoadLibraryExW failed for {}",
                dll_path.display()
            ));
        }

        let mut guard = SteamSessionGuard {
            hmod,
            client: ptr::null_mut(),
            pipe: 0,
            user: 0,
        };

        unsafe {
            let p_create_if = GetProcAddress(hmod, b"CreateInterface\0".as_ptr() as *const c_char);
            let p_get_cb =
                GetProcAddress(hmod, b"Steam_BGetCallback\0".as_ptr() as *const c_char);
            let p_free_cb =
                GetProcAddress(hmod, b"Steam_FreeLastCallback\0".as_ptr() as *const c_char);

            if p_create_if.is_null() || p_get_cb.is_null() || p_free_cb.is_null() {
                return StatsHelperResponse::failed(
                    "Missing required exports in steamclient64.dll",
                );
            }

            let create_interface: FnCreateInterface = std::mem::transmute(p_create_if);
            let b_get_callback: FnSteamBGetCallback = std::mem::transmute(p_get_cb);
            let free_last_callback: FnSteamFreeLastCallback = std::mem::transmute(p_free_cb);

            let mut return_code: i32 = 0;
            let client = create_interface(
                b"SteamClient018\0".as_ptr() as *const c_char,
                &mut return_code,
            );
            if client.is_null() {
                return StatsHelperResponse::failed(format!(
                    "CreateInterface(SteamClient018) returned null (code={})",
                    return_code
                ));
            }
            guard.client = client;

            let create_pipe: FnCreateSteamPipe = std::mem::transmute(vtable_slot(client, 0));
            let pipe = create_pipe(client);
            if pipe == 0 {
                return StatsHelperResponse::failed("ISteamClient018::CreateSteamPipe failed");
            }
            guard.pipe = pipe;

            let connect_global: FnConnectToGlobalUser =
                std::mem::transmute(vtable_slot(client, 2));
            let user = connect_global(client, pipe);
            if user == 0 {
                return StatsHelperResponse::failed(
                    "ISteamClient018::ConnectToGlobalUser failed (is Steam running and logged in?)",
                );
            }
            guard.user = user;

            let get_isteam_user: FnGetISteamUser = std::mem::transmute(vtable_slot(client, 5));
            let steam_user = get_isteam_user(
                client,
                user,
                pipe,
                b"SteamUser012\0".as_ptr() as *const c_char,
            );
            if steam_user.is_null() {
                return StatsHelperResponse::failed("GetISteamUser(SteamUser012) returned null");
            }

            let b_logged_on: FnBLoggedOn = std::mem::transmute(vtable_slot(steam_user, 1));
            if b_logged_on(steam_user) == 0 {
                return StatsHelperResponse::failed("Steam client is not logged in");
            }

            let get_steam_id: FnGetSteamId = std::mem::transmute(vtable_slot(steam_user, 2));
            let mut steam_id64: u64 = 0;
            let _ = get_steam_id(steam_user, &mut steam_id64);
            if steam_id64 == 0 {
                return StatsHelperResponse::failed("ISteamUser012::GetSteamID returned 0");
            }

            let get_user_stats: FnGetISteamUserStats =
                std::mem::transmute(vtable_slot(client, 13));
            let user_stats = get_user_stats(
                client,
                user,
                pipe,
                b"STEAMUSERSTATS_INTERFACE_VERSION013\0".as_ptr() as *const c_char,
            );
            if user_stats.is_null() {
                return StatsHelperResponse::failed(
                    "GetISteamUserStats(STEAMUSERSTATS_INTERFACE_VERSION013) returned null",
                );
            }

            // 1. RequestUserStats (triggers UserStatsReceived_t = 1101 and downloads schema)
            let request_user_stats: FnRequestUserStats =
                std::mem::transmute(vtable_slot(user_stats, 15));
            let _call_handle = request_user_stats(user_stats, steam_id64);

            let timeout = Duration::from_millis(req.timeout_ms.max(2_000));
            let received_res = match wait_for_stats_callback(
                pipe,
                b_get_callback,
                free_last_callback,
                K_I_CALLBACK_USER_STATS_RECEIVED,
                req.app_id,
                timeout,
            ) {
                Ok(r) => r,
                Err(e) => return StatsHelperResponse::failed(e),
            };

            if received_res != K_E_RESULT_OK {
                return StatsHelperResponse {
                    ok: false,
                    outcome: "Failed".to_string(),
                    steam_id64,
                    store_result: received_res,
                    achievements: HashMap::new(),
                    stats: HashMap::new(),
                    rejected_achievements: Vec::new(),
                    rejected_stats: Vec::new(),
                    error: Some(format!(
                        "UserStatsReceived_t failed with EResult={}",
                        received_res
                    )),
                };
            }

            // 2. Fetch-only branch
            if req.fetch_only {
                let achievements = read_achievements_from_steam(user_stats, &req.read_achievements);
                let stats = read_stats_from_steam(user_stats, &req.read_stats);
                return StatsHelperResponse {
                    ok: true,
                    outcome: "Fetched".to_string(),
                    steam_id64,
                    store_result: K_E_RESULT_OK,
                    achievements,
                    stats,
                    rejected_achievements: Vec::new(),
                    rejected_stats: Vec::new(),
                    error: None,
                };
            }

            // 3. Apply mutations (ResetAllStats, Achievements, Stats)
            let mut reset_call_ok = true;
            let mut any_mutation_accepted = false;
            if let Some(achievements_too) = req.reset_all_stats {
                let reset_all: FnResetAllStats =
                    std::mem::transmute(vtable_slot(user_stats, 20));
                reset_call_ok = reset_all(user_stats, if achievements_too { 1 } else { 0 }) != 0;
                if reset_call_ok {
                    any_mutation_accepted = true;
                }
            }

            let set_ach: FnSetAchievement = std::mem::transmute(vtable_slot(user_stats, 6));
            let clear_ach: FnClearAchievement = std::mem::transmute(vtable_slot(user_stats, 7));
            let set_stat_float: FnSetStatFloat = std::mem::transmute(vtable_slot(user_stats, 2));
            let set_stat_int: FnSetStatInt32 = std::mem::transmute(vtable_slot(user_stats, 3));
            let update_avg_rate: FnUpdateAvgRateStat =
                std::mem::transmute(vtable_slot(user_stats, 4));

            let mut api_rejected_achs: HashSet<String> = HashSet::new();
            for (api_name, &desired_unlocked) in &req.achievements {
                let Ok(c_name) = CString::new(api_name.as_str()) else {
                    api_rejected_achs.insert(api_name.clone());
                    continue;
                };
                let ok = if desired_unlocked {
                    set_ach(user_stats, c_name.as_ptr())
                } else {
                    clear_ach(user_stats, c_name.as_ptr())
                };
                if ok == 0 {
                    api_rejected_achs.insert(api_name.clone());
                } else {
                    any_mutation_accepted = true;
                }
            }

            let mut api_rejected_stats: HashSet<String> = HashSet::new();
            let mut avgrate_fallback_stats: HashSet<String> = HashSet::new();
            for (api_name, &val) in &req.stats {
                let Ok(c_name) = CString::new(api_name.as_str()) else {
                    api_rejected_stats.insert(api_name.clone());
                    continue;
                };
                let kind = req
                    .stat_types
                    .get(api_name)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "int".to_string());
                if kind == "float" {
                    if set_stat_float(user_stats, c_name.as_ptr(), val as f32) == 0 {
                        api_rejected_stats.insert(api_name.clone());
                    } else {
                        any_mutation_accepted = true;
                    }
                } else if kind == "average_rate" || kind == "avgrate" {
                    if set_stat_float(user_stats, c_name.as_ptr(), val as f32) == 0 {
                        if update_avg_rate(user_stats, c_name.as_ptr(), val as f32, 1.0_f64) != 0 {
                            avgrate_fallback_stats.insert(api_name.clone());
                            any_mutation_accepted = true;
                        } else {
                            api_rejected_stats.insert(api_name.clone());
                        }
                    } else {
                        any_mutation_accepted = true;
                    }
                } else if set_stat_int(user_stats, c_name.as_ptr(), val.round() as i32) == 0 {
                    api_rejected_stats.insert(api_name.clone());
                } else {
                    any_mutation_accepted = true;
                }
            }

            let should_store = any_mutation_accepted
                && !(req.reset_all_stats.is_some() && !reset_call_ok);
            let store_result = if should_store {
                let store_stats: FnStoreStats = std::mem::transmute(vtable_slot(user_stats, 9));
                let store_call_ok = store_stats(user_stats);
                if store_call_ok != 0 {
                    match wait_for_stats_callback(
                        pipe,
                        b_get_callback,
                        free_last_callback,
                        K_I_CALLBACK_USER_STATS_STORED,
                        req.app_id,
                        timeout,
                    ) {
                        Ok(res) => res,
                        Err(e) => return StatsHelperResponse::failed(e),
                    }
                } else {
                    0
                }
            } else {
                0
            };

            let mut extra_read_achs = req.read_achievements.clone();
            for k in req.achievements.keys() {
                extra_read_achs.push(k.clone());
            }
            let readback_achs = read_achievements_from_steam(user_stats, &extra_read_achs);

            let mut all_read_stats = req.read_stats.clone();
            let existing_read_keys: HashSet<String> =
                all_read_stats.iter().map(|(k, _)| k.clone()).collect();
            for k in req.stats.keys() {
                if !existing_read_keys.contains(k) {
                    let kind = req
                        .stat_types
                        .get(k)
                        .cloned()
                        .unwrap_or_else(|| "int".to_string());
                    all_read_stats.push((k.clone(), kind));
                }
            }
            let readback_stats = read_stats_from_steam(user_stats, &all_read_stats);

            let verification = evaluate_live_verification_full(
                &req.achievements,
                &req.stats,
                &req.stat_types,
                req.reset_all_stats,
                reset_call_ok,
                &api_rejected_achs,
                &api_rejected_stats,
                &avgrate_fallback_stats,
                &readback_achs,
                &readback_stats,
                store_result,
            );

            let outcome = verification.outcome;
            let rejected_achievements = verification.rejected_achievements;
            let rejected_stats = verification.rejected_stats;
            let ok = outcome == "SavedLive" || outcome == "LivePartialReject";
            let error = if outcome == "LiveRejected" {
                Some(format!(
                    "Steam rejected the live stats/achievements update (EResult={})",
                    store_result
                ))
            } else {
                None
            };

            StatsHelperResponse {
                ok,
                outcome,
                steam_id64,
                store_result,
                achievements: readback_achs,
                stats: readback_stats,
                rejected_achievements,
                rejected_stats,
                error,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // S-12: Protocol JSON roundtrip (including Eixo 2 fields), CallbackMsgT layout, and live verification logic
    #[test]
    fn test_helper_protocol_roundtrip_and_live_verification() {
        // Verify x64 CallbackMsgT layout (24 bytes with 8-byte alignment)
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<CallbackMsgT>(), 24);

        let mut req = StatsHelperRequest {
            app_id: 232090,
            fetch_only: false,
            achievements: HashMap::from([
                ("ACH_01".to_string(), true),
                ("ACH_02".to_string(), false),
            ]),
            stats: HashMap::from([("STAT_KILLS".to_string(), 150.0)]),
            stat_types: HashMap::from([("STAT_KILLS".to_string(), "int".to_string())]),
            reset_all_stats: Some(false),
            read_achievements: vec!["ACH_01".to_string(), "ACH_02".to_string()],
            read_stats: vec![("STAT_KILLS".to_string(), "int".to_string())],
            timeout_ms: 15_000,
        };

        let req_json = serde_json::to_string(&req).expect("serialize request");
        let parsed_req: StatsHelperRequest =
            serde_json::from_str(&req_json).expect("deserialize request");
        assert_eq!(parsed_req, req);

        // Response roundtrip
        let resp = StatsHelperResponse {
            ok: true,
            outcome: "SavedLive".to_string(),
            steam_id64: 76561198142713003,
            store_result: 1,
            achievements: HashMap::from([
                (
                    "ACH_01".to_string(),
                    HelperAchievementState {
                        unlocked: true,
                        unlock_time: 1767210000,
                        display_name: "First Win".to_string(),
                        description: "Win your first match".to_string(),
                        hidden: false,
                    },
                ),
                (
                    "ACH_02".to_string(),
                    HelperAchievementState {
                        unlocked: false,
                        unlock_time: 0,
                        display_name: "Secret".to_string(),
                        description: "Hidden objective".to_string(),
                        hidden: true,
                    },
                ),
            ]),
            stats: HashMap::from([("STAT_KILLS".to_string(), 150.0)]),
            rejected_achievements: Vec::new(),
            rejected_stats: Vec::new(),
            error: None,
        };
        let resp_json = serde_json::to_string(&resp).expect("serialize response");
        let parsed_resp: StatsHelperResponse =
            serde_json::from_str(&resp_json).expect("deserialize response");
        assert_eq!(parsed_resp, resp);

        // 1. SavedLive (all match & store_result == 1)
        let (outcome, rej) = evaluate_live_verification(&req.achievements, &resp.achievements, 1);
        assert_eq!(outcome, "SavedLive");
        assert!(rej.is_empty());

        // 2. LivePartialReject (1 accepted, 1 rejected)
        let mut partial_readback = resp.achievements.clone();
        partial_readback.insert(
            "ACH_02".to_string(),
            HelperAchievementState {
                unlocked: true, // Steam refused to lock it
                unlock_time: 1700000000,
                ..Default::default()
            },
        );
        let (outcome, rej) = evaluate_live_verification(&req.achievements, &partial_readback, 1);
        assert_eq!(outcome, "LivePartialReject");
        assert_eq!(rej, vec!["ACH_02".to_string()]);

        // 3. LiveRejected when store_result != 1
        let (outcome, rej) = evaluate_live_verification(&req.achievements, &resp.achievements, 2);
        assert_eq!(outcome, "LiveRejected");
        assert_eq!(rej, vec!["ACH_01".to_string(), "ACH_02".to_string()]);

        // 4. LiveRejected when all requested achievements fail readback
        req.achievements = HashMap::from([("ACH_01".to_string(), true)]);
        let mismatch_readback = HashMap::from([(
            "ACH_01".to_string(),
            HelperAchievementState {
                unlocked: false,
                unlock_time: 0,
                ..Default::default()
            },
        )]);
        let (outcome, rej) = evaluate_live_verification(&req.achievements, &mismatch_readback, 1);
        assert_eq!(outcome, "LiveRejected");
        assert_eq!(rej, vec!["ACH_01".to_string()]);
    }

    // E2-S7: Full live verification for Integer, Float (f32 tolerance), AverageRate fallback, LivePartialReject & LiveRejected
    #[test]
    fn test_live_verification_full_stats_int_float_avgrate_and_partial_reject() {
        let req_stats = HashMap::from([
            ("STAT_KILLS".to_string(), 150.0),
            ("STAT_DIST".to_string(), 42.125),
            ("STAT_RATE".to_string(), 75.5),
        ]);
        let stat_types = HashMap::from([
            ("STAT_KILLS".to_string(), "int".to_string()),
            ("STAT_DIST".to_string(), "float".to_string()),
            ("STAT_RATE".to_string(), "average_rate".to_string()),
        ]);

        // 1. All accepted (Float within f32 tolerance + AverageRate via UpdateAvgRateStat fallback)
        let readback_ok = HashMap::from([
            ("STAT_KILLS".to_string(), 150.0),
            ("STAT_DIST".to_string(), 42.1251),
            ("STAT_RATE".to_string(), 68.2), // moving average adjusted by Steam
        ]);
        let fallback_set = HashSet::from(["STAT_RATE".to_string()]);
        let r1 = evaluate_live_verification_full(
            &HashMap::new(),
            &req_stats,
            &stat_types,
            None,
            true,
            &HashSet::new(),
            &HashSet::new(),
            &fallback_set,
            &HashMap::new(),
            &readback_ok,
            1,
        );
        assert_eq!(r1.outcome, "SavedLive");
        assert!(r1.rejected_stats.is_empty());

        // 2. Partial reject: STAT_KILLS accepted, STAT_DIST rejected on readback
        let readback_partial = HashMap::from([
            ("STAT_KILLS".to_string(), 150.0),
            ("STAT_DIST".to_string(), 10.0), // Steam ignored change
            ("STAT_RATE".to_string(), 75.5),
        ]);
        let r2 = evaluate_live_verification_full(
            &HashMap::new(),
            &req_stats,
            &stat_types,
            None,
            true,
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &readback_partial,
            1,
        );
        assert_eq!(r2.outcome, "LivePartialReject");
        assert_eq!(r2.rejected_stats, vec!["STAT_DIST".to_string()]);

        // 3. Full reject: store_result != 1 rejects all requested stats
        let r3 = evaluate_live_verification_full(
            &HashMap::new(),
            &req_stats,
            &stat_types,
            None,
            true,
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &readback_ok,
            2,
        );
        assert_eq!(r3.outcome, "LiveRejected");
        assert_eq!(
            r3.rejected_stats,
            vec![
                "STAT_DIST".to_string(),
                "STAT_KILLS".to_string(),
                "STAT_RATE".to_string()
            ]
        );

        // 4. Full reject when every requested stat fails readback / API call
        let single_stat = HashMap::from([("STAT_KILLS".to_string(), 999.0)]);
        let r4 = evaluate_live_verification_full(
            &HashMap::new(),
            &single_stat,
            &stat_types,
            None,
            true,
            &HashSet::new(),
            &HashSet::from(["STAT_KILLS".to_string()]),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::from([("STAT_KILLS".to_string(), 10.0)]),
            1,
        );
        assert_eq!(r4.outcome, "LiveRejected");
        assert_eq!(r4.rejected_stats, vec!["STAT_KILLS".to_string()]);
    }

    // E2-S8: Full live verification for ResetAllStats outcomes
    #[test]
    fn test_live_verification_full_reset_all_stats_outcomes() {
        // 1. ResetAllStats succeeded + StoreStats EResult == 1 -> SavedLive
        let r_ok = evaluate_live_verification_full(
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            Some(false),
            true,
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
            1,
        );
        assert_eq!(r_ok.outcome, "SavedLive");
        assert!(r_ok.rejected_achievements.is_empty());
        assert!(r_ok.rejected_stats.is_empty());

        // 2. ResetAllStats call returned false (0) -> LiveRejected
        let r_call_fail = evaluate_live_verification_full(
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            Some(true),
            false,
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
            1,
        );
        assert_eq!(r_call_fail.outcome, "LiveRejected");

        // 3. StoreStats failed (EResult == 2) -> LiveRejected
        let r_store_fail = evaluate_live_verification_full(
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            Some(false),
            true,
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
            2,
        );
        assert_eq!(r_store_fail.outcome, "LiveRejected");
    }
}
