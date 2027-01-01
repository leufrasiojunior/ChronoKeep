//! Achievements & Stats Manager domain logic and async Tauri IPC commands.
//!
//! Supports both Tools games (`stplug-in`/`lua`/`AppList`/Vault) and Official Steam games,
//! live application via `--stats-helper <appId>` when Steam is running, atomic offline BKV
//! updates with `.bak` backups for Tools games when Steam is closed, and authoritative sync
//! with the Local Vault and Google Drive exclusively for Tools games.

use crate::cloud_discovery::{
    compute_account_fingerprint, current_global_rate_limit_ms, gui_cloud_inspect_gate,
    lookup_cloud_stats_descriptor, rate_limit_pause_message,
    refresh_cloud_stats_descriptor_from_snapshot, CloudStatsDescriptor,
};
use crate::commands::{
    canonicalize_steam_icon_url, detect_default_vault_dir, is_system_app_id,
    load_preferred_steam_dir, parse_local_librarycache_achievements, resolve_target_steam_account,
    scan_local_tool_apps,
};
use crate::games_catalog::scan_installed_steam_apps;
use crate::stats_helper::{
    invoke_stats_helper, HelperAchievementState, StatsHelperRequest, StatsHelperResponse,
    DEFAULT_HELPER_TIMEOUT_MS,
};
use cr_common::gdrive::{
    download_drive_file, download_drive_file_status_with_options, find_drive_file_meta,
    find_or_create_drive_folder, get_access_token_checked_with_options, is_rate_limited_diagnostic,
    refresh_access_token, DriveListStatus, DriveLookup, DriveRequestOptions, DriveTokenStatus,
};
use cr_common::stats::{
    apply_changes_to_user_game_stats_bin, apply_reset_all_stats_to_user_game_stats_bin,
    base64_decode, base64_encode, export_user_game_stats_bin, parse_user_game_stats_schema,
    read_user_game_stats_bin, update_librarycache_json, write_file_atomic_with_backup,
    AchievementUnlockRecord, GameStatsData, GameStatsSchema, StatDefinition, StatRecord,
    StatValueType,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AchievementProgressDto {
    pub stat_name: String,
    pub min: f64,
    pub max: f64,
    pub current_value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManagedAchievementItemDto {
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub icon: String,
    pub icon_gray: String,
    pub unlocked: bool,
    pub unlock_time: Option<u64>,
    pub hidden: bool,
    pub protected: bool,
    pub permission: u32,
    pub stat_id: u32,
    pub bit: u32,
    pub progress: Option<AchievementProgressDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManagedStatItemDto {
    pub stat_id: u32,
    pub api_name: String,
    pub display_name: String,
    pub stat_type: StatValueType,
    pub current_value: f64,
    pub min_val: Option<f64>,
    pub max_val: Option<f64>,
    pub default_val: f64,
    pub increment_only: bool,
    pub protected: bool,
    pub permission: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GameAchievementsManagerDto {
    pub app_id: u32,
    pub account_id: u32,
    pub is_official: bool,
    pub origin: String,
    pub steam_running: bool,
    pub is_game_running: bool,
    pub data_source: String,
    pub schema_status: String,
    pub total: usize,
    pub unlocked: usize,
    pub achievements: Vec<ManagedAchievementItemDto>,
    pub stats: Vec<ManagedStatItemDto>,
    pub error: Option<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub cloud_only: bool,
    #[serde(default)]
    pub cloud_backup_kind: Option<String>,
    #[serde(default)]
    pub from_cache: bool,
    #[serde(default)]
    pub rate_limited: bool,
    #[serde(default)]
    pub retry_after_ms: Option<u64>,
    #[serde(default)]
    pub stats_updated_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApplyAchievementsRequestDto {
    pub app_id: u32,
    #[serde(default)]
    pub changes: HashMap<String, bool>,
    #[serde(default)]
    pub official_confirmed: bool,
    #[serde(default)]
    pub cloud_only: bool,
    #[serde(default)]
    pub steam_dir: Option<String>,
    #[serde(default)]
    pub vault_dir: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApplyStatsRequestDto {
    pub app_id: u32,
    #[serde(default)]
    pub changes: HashMap<String, f64>,
    #[serde(default)]
    pub official_confirmed: bool,
    #[serde(default)]
    pub cloud_only: bool,
    #[serde(default)]
    pub steam_dir: Option<String>,
    #[serde(default)]
    pub vault_dir: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ResetAllStatsRequestDto {
    pub app_id: u32,
    #[serde(default)]
    pub achievements_too: bool,
    #[serde(default)]
    pub official_confirmed: bool,
    #[serde(default)]
    pub cloud_only: bool,
    #[serde(default)]
    pub steam_dir: Option<String>,
    #[serde(default)]
    pub vault_dir: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ApplyAchievementsResultDto {
    pub ok: bool,
    pub outcome: String,
    pub mode_used: String,
    pub is_official: bool,
    pub is_game_running: bool,
    pub applied_count: usize,
    pub rejected_achievements: Vec<String>,
    #[serde(default)]
    pub rejected_stats: Vec<String>,
    pub vault_synced: bool,
    pub cloud_sync_status: String,
    pub cloud_sync_error: Option<String>,
    pub updated_achievements: Vec<ManagedAchievementItemDto>,
    #[serde(default)]
    pub updated_stats: Vec<ManagedStatItemDto>,
    pub message: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AchievementsRuntimeStatusDto {
    pub steam_running: bool,
    pub running_app_id: Option<u32>,
    pub is_game_running: bool,
}

/// Authoritative backend classification of a game's origin.
/// Returns `Ok(false)` for Tools games, `Ok(true)` for Official Steam games,
/// and `Err(...)` for forbidden Valve system AppIDs (`0`, `7`, `760`, `241100`, `241300`).
pub fn classify_game_origin(
    steam_path: &Path,
    vault_path: &Path,
    account_id: u32,
    app_id: u32,
) -> Result<bool, String> {
    let is_pt = crate::i18n::current_lang(Some(steam_path)).is_pt();
    classify_game_origin_localized(steam_path, vault_path, account_id, app_id, is_pt)
}

fn classify_game_origin_localized(
    steam_path: &Path,
    vault_path: &Path,
    account_id: u32,
    app_id: u32,
    is_pt: bool,
) -> Result<bool, String> {
    if is_system_app_id(app_id) {
        return Err(if is_pt {
            format!(
                "O AppID {} é um AppID interno protegido da Steam/Valve e não pode ser gerenciado.",
                app_id
            )
        } else {
            format!(
                "AppID {} is a protected Steam/Valve system AppID and cannot be managed.",
                app_id
            )
        });
    }

    let tool_apps = scan_local_tool_apps(steam_path);
    if tool_apps.contains_key(&app_id) {
        return Ok(false);
    }

    let installed_apps = scan_installed_steam_apps(steam_path);
    let has_vault_entry = if account_id > 0 {
        vault_has_app_data(vault_path, account_id, app_id)
    } else {
        vault_any_account_has_app_data(vault_path, app_id)
    };

    if has_vault_entry && !installed_apps.contains_key(&app_id) {
        return Ok(false);
    }

    Ok(true)
}

fn vault_has_app_data(vault_path: &Path, account_id: u32, app_id: u32) -> bool {
    let app_dir = vault_path
        .join(account_id.to_string())
        .join(app_id.to_string());
    if !app_dir.is_dir() {
        return false;
    }
    if app_dir.join("manifest.tsv").is_file() || app_dir.join("stats.json").is_file() {
        return true;
    }
    fs::read_dir(app_dir.join("files"))
        .ok()
        .and_then(|mut it| it.next())
        .is_some()
}

fn vault_any_account_has_app_data(vault_path: &Path, app_id: u32) -> bool {
    let Ok(entries) = fs::read_dir(vault_path) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let Some(acct) = p
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if acct > 0 && vault_has_app_data(vault_path, acct, app_id) {
            return true;
        }
    }
    false
}

pub(crate) fn has_local_manageable_game_presence(
    steam_path: &Path,
    vault_path: &Path,
    account_id: u32,
    app_id: u32,
) -> bool {
    if is_system_app_id(app_id) {
        return false;
    }
    if scan_installed_steam_apps(steam_path).contains_key(&app_id) {
        return true;
    }
    if scan_local_tool_apps(steam_path).contains_key(&app_id) {
        return true;
    }
    let has_vault = if account_id > 0 {
        vault_has_app_data(vault_path, account_id, app_id)
    } else {
        vault_any_account_has_app_data(vault_path, app_id)
    };
    if has_vault {
        return true;
    }
    if find_local_schema_path(steam_path, app_id).is_some() {
        return true;
    }
    if account_id > 0 {
        if user_game_stats_bin_path(steam_path, account_id, app_id).is_file() {
            return true;
        }
        if librarycache_json_path(steam_path, account_id, app_id).is_file() {
            return true;
        }
        let remote_dir = steam_path
            .join("userdata")
            .join(account_id.to_string())
            .join(app_id.to_string())
            .join("remote");
        if fs::read_dir(&remote_dir)
            .ok()
            .and_then(|mut it| it.next())
            .is_some()
        {
            return true;
        }
        let localconfig_path = steam_path
            .join("userdata")
            .join(account_id.to_string())
            .join("config")
            .join("localconfig.vdf");
        if let Ok(content) = fs::read_to_string(&localconfig_path) {
            let playtimes = cr_common::config::parse_localconfig_playtime(&content);
            if let Some(info) = playtimes.get(&app_id) {
                if info.playtime_minutes > 0 || info.last_played_ts > 0 {
                    return true;
                }
            }
        }
    }
    false
}

/// Reads `HKCU\Software\Valve\Steam\RunningAppID` on Windows to detect whether a Steam game is active.
#[cfg(target_os = "windows")]
pub fn get_running_steam_app_id() -> Option<u32> {
    use cr_common::http::to_wide;

    const HKEY_CURRENT_USER: usize = 0x8000_0001;
    const KEY_READ: u32 = 0x0002_0019;
    const REG_DWORD: u32 = 4;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            h_key: usize,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut usize,
        ) -> u32;
        fn RegQueryValueExW(
            h_key: usize,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> u32;
        fn RegCloseKey(h_key: usize) -> u32;
    }

    let sub_key = to_wide("Software\\Valve\\Steam");
    let val_name = to_wide("RunningAppID");
    let mut hkey: usize = 0;
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub_key.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let mut val_type: u32 = 0;
        let mut val_data: u32 = 0;
        let mut data_size: u32 = std::mem::size_of::<u32>() as u32;
        let status = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            std::ptr::null_mut(),
            &mut val_type,
            (&mut val_data as *mut u32) as *mut u8,
            &mut data_size,
        );
        let _ = RegCloseKey(hkey);
        if status == 0 && val_type == REG_DWORD && val_data > 0 {
            Some(val_data)
        } else {
            None
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn get_running_steam_app_id() -> Option<u32> {
    None
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn resolve_is_pt(steam_path: &Path, lang: Option<&str>) -> bool {
    let raw = lang.unwrap_or("").trim().to_ascii_lowercase();
    if !raw.is_empty() {
        raw.starts_with("pt")
    } else {
        crate::i18n::current_lang(Some(steam_path)).is_pt()
    }
}

fn find_local_schema_path(steam_path: &Path, app_id: u32) -> Option<PathBuf> {
    let candidates = [
        steam_path
            .join("appcache")
            .join("stats")
            .join(format!("UserGameStatsSchema_{}.bin", app_id)),
        steam_path
            .join("appcache")
            .join(format!("UserGameStatsSchema_{}.bin", app_id)),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn user_game_stats_bin_path(steam_path: &Path, account_id: u32, app_id: u32) -> PathBuf {
    steam_path
        .join("appcache")
        .join("stats")
        .join(format!("UserGameStats_{}_{}.bin", account_id, app_id))
}

fn librarycache_json_path(steam_path: &Path, account_id: u32, app_id: u32) -> PathBuf {
    steam_path
        .join("userdata")
        .join(account_id.to_string())
        .join("config")
        .join("librarycache")
        .join(format!("{}.json", app_id))
}

fn stat_type_wire_str(t: StatValueType) -> String {
    match t {
        StatValueType::Integer => "int".to_string(),
        StatValueType::Float => "float".to_string(),
        StatValueType::AverageRate => "average_rate".to_string(),
    }
}

fn build_managed_items_from_schema(
    app_id: u32,
    schema: &GameStatsSchema,
    ach_states: &HashMap<String, (bool, u64)>,
    stat_values: &HashMap<String, f64>,
) -> (Vec<ManagedAchievementItemDto>, Vec<ManagedStatItemDto>) {
    let mut stat_defaults: HashMap<&str, f64> = HashMap::new();
    let mut stats_out = Vec::with_capacity(schema.stats.len());
    for st in &schema.stats {
        stat_defaults.insert(st.api_name.as_str(), st.default_val);
        let cur = stat_values
            .get(&st.api_name)
            .copied()
            .unwrap_or(st.default_val);
        stats_out.push(ManagedStatItemDto {
            stat_id: st.stat_id,
            api_name: st.api_name.clone(),
            display_name: st.display_name.clone(),
            stat_type: st.stat_type,
            current_value: cur,
            min_val: st.min_val,
            max_val: st.max_val,
            default_val: st.default_val,
            increment_only: st.increment_only,
            protected: st.protected,
            permission: st.permission,
        });
    }

    let mut achs_out = Vec::with_capacity(schema.achievements.len());
    for def in &schema.achievements {
        let (unlocked, ts) = ach_states
            .get(&def.api_name)
            .copied()
            .unwrap_or((false, 0));
        let unlock_time = if unlocked && ts > 0 { Some(ts) } else { None };
        let icon = canonicalize_steam_icon_url(app_id, &def.icon);
        let icon_gray = canonicalize_steam_icon_url(
            app_id,
            if def.icon_gray.trim().is_empty() {
                &def.icon
            } else {
                &def.icon_gray
            },
        );

        let progress = def.progress.as_ref().map(|p| {
            let cur = stat_values
                .get(&p.stat_name)
                .copied()
                .or_else(|| stat_defaults.get(p.stat_name.as_str()).copied())
                .unwrap_or(p.min_val);
            AchievementProgressDto {
                stat_name: p.stat_name.clone(),
                min: p.min_val,
                max: p.max_val,
                current_value: cur,
            }
        });

        achs_out.push(ManagedAchievementItemDto {
            name: def.api_name.clone(),
            display_name: def.display_name.clone(),
            description: def.description.clone(),
            icon,
            icon_gray,
            unlocked,
            unlock_time,
            hidden: def.hidden,
            protected: def.protected,
            permission: def.permission,
            stat_id: def.stat_id,
            bit: def.bit,
            progress,
        });
    }

    (achs_out, stats_out)
}

/// Core testable loader for the Achievements Manager. Accepts an injectable Live runner `F`
/// so all schema/live/offline/progress/protection branches are 100% deterministic in tests.
#[allow(dead_code)]
pub fn load_game_achievements_manager_with_runner<F>(
    app_id: u32,
    steam_path: &Path,
    vault_path: &Path,
    lang: Option<&str>,
    steam_running: bool,
    running_app_id: Option<u32>,
    force_live_fetch: bool,
    live_runner: F,
) -> GameAchievementsManagerDto
where
    F: Fn(&Path, &StatsHelperRequest) -> StatsHelperResponse,
{
    load_game_achievements_manager_with_runner_and_poll(
        app_id,
        steam_path,
        vault_path,
        lang,
        steam_running,
        running_app_id,
        force_live_fetch,
        0,
        0,
        live_runner,
    )
}

#[allow(clippy::too_many_arguments)]
fn load_game_achievements_manager_with_runner_and_poll<F>(
    app_id: u32,
    steam_path: &Path,
    vault_path: &Path,
    lang: Option<&str>,
    steam_running: bool,
    running_app_id: Option<u32>,
    _force_live_fetch: bool,
    schema_poll_max_ms: u64,
    schema_poll_step_ms: u64,
    live_runner: F,
) -> GameAchievementsManagerDto
where
    F: Fn(&Path, &StatsHelperRequest) -> StatsHelperResponse,
{
    let is_pt = resolve_is_pt(steam_path, lang);
    let lang_param = if is_pt { "brazilian" } else { "english" };
    let account_id = resolve_target_steam_account(steam_path, vault_path, None);
    let is_game_running = steam_running && running_app_id == Some(app_id);

    let is_official =
        match classify_game_origin_localized(steam_path, vault_path, account_id, app_id, is_pt) {
            Ok(v) => v,
            Err(e) => {
                return GameAchievementsManagerDto {
                    app_id,
                    account_id,
                    is_official: true,
                    origin: "official".to_string(),
                    steam_running,
                    is_game_running,
                    data_source: "none".to_string(),
                    schema_status: "error".to_string(),
                    total: 0,
                    unlocked: 0,
                    achievements: Vec::new(),
                    stats: Vec::new(),
                    error: Some(e),
                    read_only: false,
                    cloud_only: false,
                    cloud_backup_kind: None,
                    from_cache: false,
                    rate_limited: false,
                    retry_after_ms: None,
                    stats_updated_at: None,
                };
        }
    };
    let origin = if is_official {
        "official".to_string()
    } else {
        "tools".to_string()
    };

    // 1. Locate local UserGameStatsSchema_<app_id>.bin; if missing and Steam is running,
    // trigger a Live fetch_only helper call so Steam downloads the schema automatically without API Key.
    let mut schema_path = find_local_schema_path(steam_path, app_id);
    let mut prefetched_live: Option<StatsHelperResponse> = None;
    let mut live_fetch_error: Option<String> = None;
    let mut live_fetch_store_result: i32 = 0;

    if schema_path.is_none() && steam_running {
        let req = StatsHelperRequest {
            app_id,
            fetch_only: true,
            timeout_ms: DEFAULT_HELPER_TIMEOUT_MS,
            ..Default::default()
        };
        let live_resp = live_runner(steam_path, &req);
        live_fetch_store_result = live_resp.store_result;
        if live_resp.ok {
            prefetched_live = Some(live_resp);
            schema_path = find_local_schema_path(steam_path, app_id);
            // Steam writes UserGameStatsSchema_<appId>.bin asynchronously (~150-500ms after callback).
            // Poll briefly when configured before falling back to direct Live attributes.
            if schema_path.is_none() && schema_poll_max_ms > 0 {
                let deadline = Instant::now() + Duration::from_millis(schema_poll_max_ms);
                let step = Duration::from_millis(schema_poll_step_ms.max(10));
                while Instant::now() < deadline {
                    std::thread::sleep(step);
                    schema_path = find_local_schema_path(steam_path, app_id);
                    if schema_path.is_some() {
                        break;
                    }
                }
            }
        } else {
            live_fetch_error = live_resp.error;
            schema_path = find_local_schema_path(steam_path, app_id);
        }
    }

    // 2. If schema file exists, parse it and resolve user state (Live or Offline BKV)
    if let Some(ref s_path) = schema_path {
        match fs::read(s_path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| parse_user_game_stats_schema(&bytes, lang_param))
        {
            Ok(schema) => {
                let mut ach_states: HashMap<String, (bool, u64)> = HashMap::new();
                let mut stat_values: HashMap<String, f64> = HashMap::new();
                let mut data_source = "offline_bkv".to_string();

                let mut live_loaded = false;
                if steam_running {
                    let read_achievements: Vec<String> = schema
                        .achievements
                        .iter()
                        .map(|a| a.api_name.clone())
                        .collect();
                    let read_stats: Vec<(String, String)> = schema
                        .stats
                        .iter()
                        .map(|s| (s.api_name.clone(), stat_type_wire_str(s.stat_type)))
                        .collect();

                    // If we had prefetched without read_stats and schema has stats, do a targeted fetch
                    let resp = match prefetched_live {
                        Some(r) if read_stats.is_empty() || !r.stats.is_empty() => r,
                        _ => {
                            let req = StatsHelperRequest {
                                app_id,
                                fetch_only: true,
                                read_achievements,
                                read_stats,
                                timeout_ms: DEFAULT_HELPER_TIMEOUT_MS,
                                ..Default::default()
                            };
                            live_runner(steam_path, &req)
                        }
                    };

                    if resp.ok {
                        live_loaded = true;
                        data_source = "live".to_string();
                        for (k, v) in resp.achievements {
                            ach_states.insert(k, (v.unlocked, v.unlock_time as u64));
                        }
                        for (k, v) in resp.stats {
                            stat_values.insert(k, v);
                        }
                    }
                }

                // Fallback or Offline BKV reading
                if !live_loaded {
                    let bin_path = user_game_stats_bin_path(steam_path, account_id, app_id);
                    let mut read_bin_ok = false;
                    if let Ok(bin_bytes) = fs::read(&bin_path) {
                        if let Ok(user_state) = read_user_game_stats_bin(&bin_bytes, &schema) {
                            read_bin_ok = true;
                            for (k, (u, ts)) in user_state.achievements {
                                ach_states.insert(k, (u, ts as u64));
                            }
                            for (k, v) in user_state.stats {
                                stat_values.insert(k, v);
                            }
                        }
                    }

                    // Complement unlock_time from librarycache only when .bin is missing
                    if !read_bin_ok && account_id > 0 {
                        let lc_path = librarycache_json_path(steam_path, account_id, app_id);
                        if let Ok(content) = fs::read_to_string(&lc_path) {
                            let (pm, _) = parse_local_librarycache_achievements(&content);
                            if !pm.is_empty() {
                                data_source = "librarycache".to_string();
                                for (id, (unlocked, ts, _)) in pm {
                                    ach_states.insert(id, (unlocked, ts.unwrap_or(0)));
                                }
                            }
                        }
                    }
                }

                let (achievements, stats) =
                    build_managed_items_from_schema(app_id, &schema, &ach_states, &stat_values);
                let total = achievements.len();
                let unlocked = achievements.iter().filter(|a| a.unlocked).count();
                let schema_status = if total == 0 && stats.is_empty() {
                    "no_achievements".to_string()
                } else {
                    "ok".to_string()
                };

                return GameAchievementsManagerDto {
                    app_id,
                    account_id,
                    is_official,
                    origin,
                    steam_running,
                    is_game_running,
                    data_source,
                    schema_status,
                    total,
                    unlocked,
                    achievements,
                    stats,
                    error: None,
                    read_only: false,
                    cloud_only: false,
                    cloud_backup_kind: None,
                    from_cache: false,
                    rate_limited: false,
                    retry_after_ms: None,
                    stats_updated_at: None,
                };
            }
            Err(parse_err) => {
                return GameAchievementsManagerDto {
                    app_id,
                    account_id,
                    is_official,
                    origin,
                    steam_running,
                    is_game_running,
                    data_source: "none".to_string(),
                    schema_status: "error".to_string(),
                    total: 0,
                    unlocked: 0,
                    achievements: Vec::new(),
                    stats: Vec::new(),
                    error: Some(parse_err),
                    read_only: false,
                    cloud_only: false,
                    cloud_backup_kind: None,
                    from_cache: false,
                    rate_limited: false,
                    retry_after_ms: None,
                    stats_updated_at: None,
                };
            }
        }
    }

    // 3. Schema file still missing
    if steam_running {
        if let Some(ref resp) = prefetched_live {
            if resp.ok {
                if resp.achievements.is_empty() {
                    return GameAchievementsManagerDto {
                        app_id,
                        account_id,
                        is_official,
                        origin,
                        steam_running,
                        is_game_running,
                        data_source: "live".to_string(),
                        schema_status: "no_achievements".to_string(),
                        total: 0,
                        unlocked: 0,
                        achievements: Vec::new(),
                        stats: Vec::new(),
                        error: None,
                        read_only: false,
                        cloud_only: false,
                        cloud_backup_kind: None,
                        from_cache: false,
                        rate_limited: false,
                        retry_after_ms: None,
                        stats_updated_at: None,
                    };
                }

                // Direct Live fallback: build items straight from Steam's live attributes
                let mut achievements: Vec<ManagedAchievementItemDto> = resp
                    .achievements
                    .iter()
                    .map(|(api_name, st)| {
                        let display_name = if st.display_name.trim().is_empty() {
                            api_name.clone()
                        } else {
                            st.display_name.clone()
                        };
                        let unlock_time = if st.unlocked && st.unlock_time > 0 {
                            Some(st.unlock_time as u64)
                        } else {
                            None
                        };
                        ManagedAchievementItemDto {
                            name: api_name.clone(),
                            display_name,
                            description: st.description.clone(),
                            icon: String::new(),
                            icon_gray: String::new(),
                            unlocked: st.unlocked,
                            unlock_time,
                            hidden: st.hidden,
                            protected: false,
                            permission: 0,
                            stat_id: 0,
                            bit: 0,
                            progress: None,
                        }
                    })
                    .collect();

                achievements.sort_by(|a, b| {
                    b.unlocked
                        .cmp(&a.unlocked)
                        .then_with(|| b.unlock_time.unwrap_or(0).cmp(&a.unlock_time.unwrap_or(0)))
                        .then_with(|| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()))
                        .then_with(|| a.name.cmp(&b.name))
                });

                let total = achievements.len();
                let unlocked = achievements.iter().filter(|a| a.unlocked).count();
                return GameAchievementsManagerDto {
                    app_id,
                    account_id,
                    is_official,
                    origin,
                    steam_running,
                    is_game_running,
                    data_source: "live".to_string(),
                    schema_status: "ok".to_string(),
                    total,
                    unlocked,
                    achievements,
                    stats: Vec::new(),
                    error: None,
                    read_only: false,
                    cloud_only: false,
                    cloud_backup_kind: None,
                    from_cache: false,
                    rate_limited: false,
                    retry_after_ms: None,
                    stats_updated_at: None,
                };
            }
        }
    } else if account_id > 0 {
        // Steam closed, check librarycache fallback for read-only metadata
        let lc_path = librarycache_json_path(steam_path, account_id, app_id);
        if let Ok(content) = fs::read_to_string(&lc_path) {
            let (_pm, entries) = parse_local_librarycache_achievements(&content);
            if !entries.is_empty() {
                let mut achievements = Vec::with_capacity(entries.len());
                let mut unlocked = 0usize;
                for entry in entries {
                    let is_unlocked = entry.bAchieved.unwrap_or(false);
                    if is_unlocked {
                        unlocked += 1;
                    }
                    let raw_icon = entry.get_icon_raw().unwrap_or_default();
                    let raw_gray = entry
                        .get_icon_gray_raw()
                        .unwrap_or_else(|| raw_icon.clone());
                    achievements.push(ManagedAchievementItemDto {
                        name: entry.strID.clone(),
                        display_name: entry.strName.unwrap_or(entry.strID),
                        description: entry.strDescription.unwrap_or_default(),
                        icon: canonicalize_steam_icon_url(app_id, &raw_icon),
                        icon_gray: canonicalize_steam_icon_url(app_id, &raw_gray),
                        unlocked: is_unlocked,
                        unlock_time: if is_unlocked {
                            entry.rtUnlocked.filter(|&t| t > 0)
                        } else {
                            None
                        },
                        hidden: entry.bHidden.unwrap_or(false),
                        protected: false,
                        permission: 0,
                        stat_id: 0,
                        bit: 0,
                        progress: None,
                    });
                }
                let total = achievements.len();
                return GameAchievementsManagerDto {
                    app_id,
                    account_id,
                    is_official,
                    origin,
                    steam_running,
                    is_game_running,
                    data_source: "librarycache".to_string(),
                    schema_status: "ok".to_string(),
                    total,
                    unlocked,
                    achievements,
                    stats: Vec::new(),
                    error: None,
                    read_only: false,
                    cloud_only: false,
                    cloud_backup_kind: None,
                    from_cache: false,
                    rate_limited: false,
                    retry_after_ms: None,
                    stats_updated_at: None,
                };
            }
        }
    }

    let missing_msg = if steam_running {
        let refused_by_steam = live_fetch_store_result != 0
            || live_fetch_error
                .as_deref()
                .map(|e| {
                    let lower = e.to_ascii_lowercase();
                    lower.contains("connecttoglobaluser")
                        || lower.contains("eresult")
                        || lower.contains("userstatsreceived")
                })
                .unwrap_or(false);

        if refused_by_steam {
            if is_pt {
                format!(
                    "A Steam recusou abrir o AppID {}. Isso geralmente ocorre quando o jogo não está instalado ou não possui licença/manifesto ativo no cliente Steam.",
                    app_id
                )
            } else {
                format!(
                    "Steam refused to open AppID {}. This usually happens when the game is not installed or does not have an active license/manifest in the Steam client.",
                    app_id
                )
            }
        } else if is_pt {
            format!(
                "Não foi possível obter o esquema de conquistas do AppID {} via cliente Steam. Verifique se a conta Steam está conectada.",
                app_id
            )
        } else {
            format!(
                "Could not obtain the achievements schema for AppID {} from the Steam client. Ensure your Steam account is logged in.",
                app_id
            )
        }
    } else if is_pt {
        "O catálogo local de conquistas deste jogo ainda não existe. Abra o cliente Steam e tente novamente para obtê-lo automaticamente.".to_string()
    } else {
        "The local achievements schema for this game does not exist yet. Open the Steam client and retry to fetch it automatically.".to_string()
    };

    GameAchievementsManagerDto {
        app_id,
        account_id,
        is_official,
        origin,
        steam_running,
        is_game_running,
        data_source: "none".to_string(),
        schema_status: if steam_running {
            "error".to_string()
        } else {
            "missing_steam_closed".to_string()
        },
        total: 0,
        unlocked: 0,
        achievements: Vec::new(),
        stats: Vec::new(),
        error: Some(missing_msg),
        read_only: false,
        cloud_only: false,
        cloud_backup_kind: None,
        from_cache: false,
        rate_limited: false,
        retry_after_ms: None,
        stats_updated_at: None,
    }
}

/// Core reusable applier for both Eixo 1 (Achievements) and Eixo 2 (Stats & ResetAllStats).
/// Accepts injectable `live_runner` and `cloud_syncer` callbacks for deterministic testing.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn apply_game_stats_and_achievements_with_deps<F, G>(
    app_id: u32,
    ach_changes: &HashMap<String, bool>,
    stat_changes: &HashMap<String, f64>,
    reset_all_stats: Option<bool>,
    official_confirmed: bool,
    steam_path: &Path,
    vault_path: &Path,
    lang: Option<&str>,
    steam_running: bool,
    running_app_id: Option<u32>,
    live_runner: F,
    cloud_syncer: G,
) -> ApplyAchievementsResultDto
where
    F: Fn(&Path, &StatsHelperRequest) -> StatsHelperResponse,
    G: Fn(u32, u32, &GameStatsData, &[u8]) -> Result<Option<GameStatsData>, String>,
{
    apply_game_stats_and_achievements_with_cloud_flag(
        app_id,
        ach_changes,
        stat_changes,
        reset_all_stats,
        official_confirmed,
        false,
        steam_path,
        vault_path,
        lang,
        steam_running,
        running_app_id,
        live_runner,
        cloud_syncer,
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_game_stats_and_achievements_with_cloud_flag<F, G>(
    app_id: u32,
    ach_changes: &HashMap<String, bool>,
    stat_changes: &HashMap<String, f64>,
    reset_all_stats: Option<bool>,
    official_confirmed: bool,
    cloud_only_requested: bool,
    steam_path: &Path,
    vault_path: &Path,
    lang: Option<&str>,
    steam_running: bool,
    running_app_id: Option<u32>,
    live_runner: F,
    cloud_syncer: G,
) -> ApplyAchievementsResultDto
where
    F: Fn(&Path, &StatsHelperRequest) -> StatsHelperResponse,
    G: Fn(u32, u32, &GameStatsData, &[u8]) -> Result<Option<GameStatsData>, String>,
{
    let is_pt = resolve_is_pt(steam_path, lang);
    let lang_param = if is_pt { "brazilian" } else { "english" };
    let account_id = resolve_target_steam_account(steam_path, vault_path, None);
    let is_game_running = steam_running && running_app_id == Some(app_id);
    let is_reset_op = reset_all_stats.is_some();
    let is_stats_op = !stat_changes.is_empty() && ach_changes.is_empty();

    let is_official =
        match classify_game_origin_localized(steam_path, vault_path, account_id, app_id, is_pt) {
            Ok(v) => v,
            Err(e) => {
                return ApplyAchievementsResultDto {
                    ok: false,
                    outcome: "Failed".to_string(),
                    mode_used: "none".to_string(),
                    is_official: true,
                    is_game_running,
                    applied_count: 0,
                    rejected_achievements: Vec::new(),
                    rejected_stats: Vec::new(),
                    vault_synced: false,
                    cloud_sync_status: "skipped_official".to_string(),
                    cloud_sync_error: None,
                    updated_achievements: Vec::new(),
                    updated_stats: Vec::new(),
                    message: e.clone(),
                    error: Some(e),
                };
            }
        };

    // Guard 0: Cloud-only games (without local manageable presence or flagged cloud_only) are strictly read-only
    if cloud_only_requested
        || !has_local_manageable_game_presence(steam_path, vault_path, account_id, app_id)
    {
        let msg = if is_pt {
            "Este jogo está disponível apenas na nuvem (Somente leitura — Nuvem). Reinstale o jogo localmente para desbloquear, editar ou redefinir conquistas e estatísticas.".to_string()
        } else {
            "This game is available in the cloud only (Read-only — Cloud). Reinstall the game locally to unlock, edit, or reset achievements and stats.".to_string()
        };
        return ApplyAchievementsResultDto {
            ok: false,
            outcome: "CloudOnlyReadOnly".to_string(),
            mode_used: "none".to_string(),
            is_official: false,
            is_game_running: false,
            applied_count: 0,
            rejected_achievements: Vec::new(),
            rejected_stats: Vec::new(),
            vault_synced: false,
            cloud_sync_status: "skipped_cloud_only".to_string(),
            cloud_sync_error: None,
            updated_achievements: Vec::new(),
            updated_stats: Vec::new(),
            message: msg.clone(),
            error: Some(msg),
        };
    }

    // Guard 1: Official game requires explicit user confirmation
    if is_official && !official_confirmed {
        let msg = if is_reset_op {
            if is_pt {
                "Confirmação explícita obrigatória antes de redefinir estatísticas (ResetAllStats) em um jogo Steam Oficial.".to_string()
            } else {
                "Explicit confirmation is required before resetting stats (ResetAllStats) on an Official Steam game.".to_string()
            }
        } else if is_stats_op {
            if is_pt {
                "Confirmação explícita obrigatória antes de alterar estatísticas em um jogo Steam Oficial.".to_string()
            } else {
                "Explicit confirmation is required before modifying stats on an Official Steam game.".to_string()
            }
        } else if is_pt {
            "Confirmação explícita obrigatória antes de alterar conquistas em um jogo Steam Oficial.".to_string()
        } else {
            "Explicit confirmation is required before modifying achievements on an Official Steam game.".to_string()
        };
        return ApplyAchievementsResultDto {
            ok: false,
            outcome: "OfficialConfirmationRequired".to_string(),
            mode_used: "none".to_string(),
            is_official: true,
            is_game_running,
            applied_count: 0,
            rejected_achievements: Vec::new(),
            rejected_stats: Vec::new(),
            vault_synced: false,
            cloud_sync_status: "skipped_official".to_string(),
            cloud_sync_error: None,
            updated_achievements: Vec::new(),
            updated_stats: Vec::new(),
            message: msg.clone(),
            error: Some(msg),
        };
    }

    // Guard 2: Official game cannot be edited or reset offline
    if is_official && !steam_running {
        let msg = if is_reset_op {
            if is_pt {
                "Jogos Steam Oficiais não podem redefinir estatísticas offline, pois a nuvem da Steam sobrescreve alterações locais ao reabrir. Abra o cliente Steam para executar ResetAllStats ao vivo.".to_string()
            } else {
                "Official Steam games cannot reset stats offline because Steam Cloud overwrites local edits upon reopening. Open the Steam client to run ResetAllStats live.".to_string()
            }
        } else if is_stats_op {
            if is_pt {
                "Jogos Steam Oficiais não podem ter estatísticas editadas offline, pois a nuvem da Steam sobrescreve alterações locais ao reabrir. Abra o cliente Steam para aplicar ao vivo.".to_string()
            } else {
                "Official Steam games cannot edit stats offline because Steam Cloud overwrites local edits upon reopening. Open the Steam client to apply live.".to_string()
            }
        } else if is_pt {
            "Jogos Steam Oficiais não podem ser editados offline, pois a nuvem da Steam sobrescreve alterações locais ao reabrir. Abra o cliente Steam para aplicar ao vivo.".to_string()
        } else {
            "Official Steam games cannot be edited offline because Steam Cloud overwrites local edits upon reopening. Open the Steam client to apply live.".to_string()
        };
        return ApplyAchievementsResultDto {
            ok: false,
            outcome: "OfficialOfflineBlocked".to_string(),
            mode_used: "none".to_string(),
            is_official: true,
            is_game_running,
            applied_count: 0,
            rejected_achievements: Vec::new(),
            rejected_stats: Vec::new(),
            vault_synced: false,
            cloud_sync_status: "skipped_official".to_string(),
            cloud_sync_error: None,
            updated_achievements: Vec::new(),
            updated_stats: Vec::new(),
            message: msg.clone(),
            error: Some(msg),
        };
    }

    // Load local schema if available
    let schema_path = find_local_schema_path(steam_path, app_id);
    let schema_bytes_opt = schema_path.as_ref().and_then(|p| fs::read(p).ok());
    let parsed_schema_opt = schema_bytes_opt
        .as_deref()
        .and_then(|b| parse_user_game_stats_schema(b, lang_param).ok());

    // Guard 3: Defense-in-depth for achievements & stats (protected, finite, bounds, overflow, offline increment_only)
    let mut filtered_ach_changes: HashMap<String, bool> = HashMap::new();
    let mut blocked_protected: Vec<String> = Vec::new();
    let mut filtered_stat_changes: HashMap<String, f64> = HashMap::new();
    let mut blocked_stats: Vec<String> = Vec::new();

    if let Some(ref schema) = parsed_schema_opt {
        let protected_set: HashSet<&str> = schema
            .achievements
            .iter()
            .filter(|a| a.protected)
            .map(|a| a.api_name.as_str())
            .collect();
        for (k, &v) in ach_changes {
            if is_official && protected_set.contains(k.as_str()) {
                blocked_protected.push(k.clone());
            } else {
                filtered_ach_changes.insert(k.clone(), v);
            }
        }

        let stat_def_map: HashMap<&str, &StatDefinition> = schema
            .stats
            .iter()
            .map(|s| (s.api_name.as_str(), s))
            .collect();

        let offline_current_stats: HashMap<String, f64> = if !steam_running && !stat_changes.is_empty()
        {
            let bin_path = user_game_stats_bin_path(steam_path, account_id, app_id);
            fs::read(&bin_path)
                .ok()
                .and_then(|b| read_user_game_stats_bin(&b, schema).ok())
                .map(|s| s.stats)
                .unwrap_or_default()
        } else {
            HashMap::new()
        };

        for (k, &val) in stat_changes {
            if !val.is_finite() {
                blocked_stats.push(k.clone());
                continue;
            }
            if let Some(def) = stat_def_map.get(k.as_str()) {
                if is_official && def.protected {
                    blocked_stats.push(k.clone());
                    continue;
                }
                let type_ok = match def.stat_type {
                    StatValueType::Integer => {
                        val.fract() == 0.0
                            && val >= (i32::MIN as f64)
                            && val <= (i32::MAX as f64)
                    }
                    StatValueType::Float | StatValueType::AverageRate => (val as f32).is_finite(),
                };
                if !type_ok {
                    blocked_stats.push(k.clone());
                    continue;
                }
                if let Some(min_v) = def.min_val {
                    if val < min_v {
                        blocked_stats.push(k.clone());
                        continue;
                    }
                }
                if let Some(max_v) = def.max_val {
                    if val > max_v {
                        blocked_stats.push(k.clone());
                        continue;
                    }
                }
                if !steam_running && def.increment_only {
                    let cur = offline_current_stats
                        .get(k)
                        .copied()
                        .unwrap_or(def.default_val);
                    if val < cur {
                        blocked_stats.push(k.clone());
                        continue;
                    }
                }
            }
            filtered_stat_changes.insert(k.clone(), val);
        }
    } else {
        filtered_ach_changes = ach_changes.clone();
        for (k, &val) in stat_changes {
            if !val.is_finite() {
                blocked_stats.push(k.clone());
            } else {
                filtered_stat_changes.insert(k.clone(), val);
            }
        }
    }
    blocked_protected.sort();
    blocked_stats.sort();

    if filtered_ach_changes.is_empty()
        && filtered_stat_changes.is_empty()
        && reset_all_stats.is_none()
    {
        let msg = if !blocked_protected.is_empty() && blocked_stats.is_empty() {
            if is_pt {
                "Todas as conquistas selecionadas são protegidas pelo servidor e não podem ser modificadas em jogos Steam Oficiais.".to_string()
            } else {
                "All selected achievements are server-protected and cannot be modified on Official Steam games.".to_string()
            }
        } else if !blocked_stats.is_empty() {
            if is_pt {
                "As estatísticas selecionadas são protegidas, inválidas ou violam os limites/regras do catálogo.".to_string()
            } else {
                "The selected stats are server-protected, invalid, or violate schema bounds/rules.".to_string()
            }
        } else if is_pt {
            "Nenhuma alteração pendente para aplicar.".to_string()
        } else {
            "No pending changes to apply.".to_string()
        };
        return ApplyAchievementsResultDto {
            ok: false,
            outcome: "Failed".to_string(),
            mode_used: "none".to_string(),
            is_official,
            is_game_running,
            applied_count: 0,
            rejected_achievements: blocked_protected,
            rejected_stats: blocked_stats,
            vault_synced: false,
            cloud_sync_status: if is_official {
                "skipped_official".to_string()
            } else {
                "skipped".to_string()
            },
            cloud_sync_error: None,
            updated_achievements: Vec::new(),
            updated_stats: Vec::new(),
            message: msg.clone(),
            error: Some(msg),
        };
    }

    let now_ts = current_unix_secs();
    let outcome: String;
    let mode_used: String;
    let mut rejected_achievements: Vec<String> = blocked_protected;
    let mut rejected_stats: Vec<String> = blocked_stats;
    let applied_count: usize;
    let mut live_readback_achs: HashMap<String, HelperAchievementState> = HashMap::new();
    let mut live_readback_stats: HashMap<String, f64> = HashMap::new();
    let mut offline_written_bin: Option<Vec<u8>> = None;
    let mut op_error: Option<String> = None;

    if steam_running {
        // LIVE MODE: NEVER touch UserGameStats_*.bin while Steam is running
        mode_used = "live".to_string();
        let mut stat_types = HashMap::new();
        let mut read_achievements: Vec<String> = Vec::new();
        let mut read_stats: Vec<(String, String)> = Vec::new();
        if let Some(ref schema) = parsed_schema_opt {
            for a in &schema.achievements {
                read_achievements.push(a.api_name.clone());
            }
            for s in &schema.stats {
                let kind = stat_type_wire_str(s.stat_type);
                stat_types.insert(s.api_name.clone(), kind.clone());
                read_stats.push((s.api_name.clone(), kind));
            }
        }
        for k in filtered_ach_changes.keys() {
            if !read_achievements.contains(k) {
                read_achievements.push(k.clone());
            }
        }
        for k in filtered_stat_changes.keys() {
            if !read_stats.iter().any(|(name, _)| name == k) {
                let kind = stat_types
                    .get(k)
                    .cloned()
                    .unwrap_or_else(|| "int".to_string());
                read_stats.push((k.clone(), kind));
            }
        }

        let helper_req = StatsHelperRequest {
            app_id,
            fetch_only: false,
            achievements: filtered_ach_changes.clone(),
            stats: filtered_stat_changes.clone(),
            stat_types,
            reset_all_stats,
            read_achievements,
            read_stats,
            timeout_ms: DEFAULT_HELPER_TIMEOUT_MS,
        };

        let resp = live_runner(steam_path, &helper_req);
        outcome = resp.outcome.clone();
        live_readback_achs = resp.achievements;
        live_readback_stats = resp.stats;
        op_error = resp.error;
        for r in resp.rejected_achievements {
            if !rejected_achievements.contains(&r) {
                rejected_achievements.push(r);
            }
        }
        rejected_achievements.sort();
        for r in resp.rejected_stats {
            if !rejected_stats.contains(&r) {
                rejected_stats.push(r);
            }
        }
        rejected_stats.sort();

        if outcome == "SavedLive" || outcome == "LivePartialReject" {
            if let Some(achievements_too) = reset_all_stats {
                if outcome == "SavedLive" {
                    let count = parsed_schema_opt
                        .as_ref()
                        .map(|s| {
                            s.stats.len() + if achievements_too { s.achievements.len() } else { 0 }
                        })
                        .unwrap_or(0);
                    applied_count = count.max(1);
                } else {
                    applied_count = 0;
                }
            } else {
                let rej_ach_set: HashSet<&str> =
                    rejected_achievements.iter().map(|s| s.as_str()).collect();
                let rej_stat_set: HashSet<&str> =
                    rejected_stats.iter().map(|s| s.as_str()).collect();
                applied_count = filtered_ach_changes
                    .keys()
                    .filter(|k| !rej_ach_set.contains(k.as_str()))
                    .count()
                    + filtered_stat_changes
                        .keys()
                        .filter(|k| !rej_stat_set.contains(k.as_str()))
                        .count();
            }
        } else {
            applied_count = 0;
        }
    } else {
        // OFFLINE MODE (Tools only): requires local schema, writes atomically with .bak
        mode_used = "offline".to_string();
        let Some(ref schema) = parsed_schema_opt else {
            let msg = if is_pt {
                "Esquema local de conquistas e estatísticas não encontrado. Abra o cliente Steam uma vez para baixar o esquema antes de editar offline.".to_string()
            } else {
                "Local achievements and stats schema not found. Open the Steam client once to download the schema before editing offline.".to_string()
            };
            return ApplyAchievementsResultDto {
                ok: false,
                outcome: "Failed".to_string(),
                mode_used,
                is_official: false,
                is_game_running: false,
                applied_count: 0,
                rejected_achievements,
                rejected_stats,
                vault_synced: false,
                cloud_sync_status: "skipped".to_string(),
                cloud_sync_error: None,
                updated_achievements: Vec::new(),
                updated_stats: Vec::new(),
                message: msg.clone(),
                error: Some(msg),
            };
        };

        let bin_path = user_game_stats_bin_path(steam_path, account_id, app_id);
        let existing_bytes = fs::read(&bin_path).ok();

        if let Some(achievements_too) = reset_all_stats {
            match apply_reset_all_stats_to_user_game_stats_bin(
                existing_bytes.as_deref(),
                schema,
                achievements_too,
            )
            .and_then(|new_bytes| {
                write_file_atomic_with_backup(&bin_path, &new_bytes)?;
                Ok(new_bytes)
            }) {
                Ok(new_bytes) => {
                    offline_written_bin = Some(new_bytes);
                    outcome = "SavedToFile".to_string();
                    applied_count = (schema.stats.len()
                        + if achievements_too {
                            schema.achievements.len()
                        } else {
                            0
                        })
                    .max(1);

                    // Reconcile librarycache/<app_id>.json ONLY when achievements_too == true
                    if achievements_too && account_id > 0 {
                        let lc_path = librarycache_json_path(steam_path, account_id, app_id);
                        if let Ok(content) = fs::read_to_string(&lc_path) {
                            let override_records: Vec<AchievementUnlockRecord> = schema
                                .achievements
                                .iter()
                                .map(|def| AchievementUnlockRecord {
                                    id: def.api_name.clone(),
                                    stat_id: def.stat_id,
                                    bit: def.bit,
                                    unlocked: false,
                                    unlock_time: 0,
                                    manual_override: true,
                                    manual_updated_at: now_ts,
                                })
                                .collect();
                            if let Some(updated_json) =
                                update_librarycache_json(&content, &override_records)
                            {
                                let _ = write_file_atomic_with_backup(
                                    &lc_path,
                                    updated_json.as_bytes(),
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    outcome = "Failed".to_string();
                    applied_count = 0;
                    op_error = Some(e);
                }
            }
        } else {
            match apply_changes_to_user_game_stats_bin(
                existing_bytes.as_deref(),
                schema,
                &filtered_ach_changes,
                &filtered_stat_changes,
                now_ts as u32,
            )
            .and_then(|new_bytes| {
                write_file_atomic_with_backup(&bin_path, &new_bytes)?;
                Ok(new_bytes)
            }) {
                Ok(new_bytes) => {
                    offline_written_bin = Some(new_bytes);
                    outcome = "SavedToFile".to_string();
                    applied_count = filtered_ach_changes.len() + filtered_stat_changes.len();

                    // Reconcile librarycache/<app_id>.json if achievement changes occurred
                    if !filtered_ach_changes.is_empty() && account_id > 0 {
                        let lc_path = librarycache_json_path(steam_path, account_id, app_id);
                        if let Ok(content) = fs::read_to_string(&lc_path) {
                            let override_records: Vec<AchievementUnlockRecord> =
                                filtered_ach_changes
                                    .iter()
                                    .map(|(id, &unlocked)| AchievementUnlockRecord {
                                        id: id.clone(),
                                        stat_id: 0,
                                        bit: 0,
                                        unlocked,
                                        unlock_time: if unlocked { now_ts } else { 0 },
                                        manual_override: true,
                                        manual_updated_at: now_ts,
                                    })
                                    .collect();
                            if let Some(updated_json) =
                                update_librarycache_json(&content, &override_records)
                            {
                                let _ = write_file_atomic_with_backup(
                                    &lc_path,
                                    updated_json.as_bytes(),
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    outcome = "Failed".to_string();
                    applied_count = 0;
                    op_error = Some(e);
                }
            }
        }
    }

    let ok = outcome == "SavedLive" || outcome == "LivePartialReject" || outcome == "SavedToFile";

    // Authoritative Vault & Google Drive sync — EXCLUSIVELY for Tools games after success
    let mut vault_synced = false;
    let mut cloud_sync_status = if is_official {
        "skipped_official".to_string()
    } else {
        "skipped".to_string()
    };
    let mut cloud_sync_error: Option<String> = None;

    if ok && !is_official && (applied_count > 0 || reset_all_stats.is_some()) && account_id > 0 {
        let stats_path = vault_path
            .join(account_id.to_string())
            .join(app_id.to_string())
            .join("stats.json");

        let mut vault_data = fs::read(&stats_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<GameStatsData>(&b).ok())
            .unwrap_or_else(|| GameStatsData {
                app_id,
                account_id,
                ..Default::default()
            });

        vault_data.app_id = app_id;
        vault_data.account_id = account_id;
        vault_data.updated_at = vault_data.updated_at.max(now_ts);
        let next_rev = (vault_data.manual_revision + 1).max(now_ts);
        vault_data.manual_revision = next_rev;

        // Index schema definitions
        let schema_ach_map: HashMap<&str, (u32, u32)> = parsed_schema_opt
            .as_ref()
            .map(|s| {
                s.achievements
                    .iter()
                    .map(|a| (a.api_name.as_str(), (a.stat_id, a.bit)))
                    .collect()
            })
            .unwrap_or_default();
        let schema_stat_map: HashMap<&str, &StatDefinition> = parsed_schema_opt
            .as_ref()
            .map(|s| s.stats.iter().map(|st| (st.api_name.as_str(), st)).collect())
            .unwrap_or_default();

        let mut ach_map: HashMap<String, AchievementUnlockRecord> = vault_data
            .achievements
            .into_iter()
            .map(|a| (a.id.clone(), a))
            .collect();
        let mut stat_map: HashMap<u32, StatRecord> = vault_data
            .stats
            .into_iter()
            .map(|s| (s.stat_id, s))
            .collect();

        // Populate baseline from offline written BKV, or (in Live mode) from live readback + read-only on-disk BKV
        // so untouched achievements/stats are never dropped from Vault / BKV snapshot (A1).
        let live_on_disk_bin: Option<Vec<u8>> = if steam_running && offline_written_bin.is_none() {
            fs::read(user_game_stats_bin_path(steam_path, account_id, app_id)).ok()
        } else {
            None
        };
        if steam_running {
            for (api_name, live_st) in &live_readback_achs {
                let (stat_id, bit) = schema_ach_map
                    .get(api_name.as_str())
                    .copied()
                    .unwrap_or((0, 0));
                ach_map
                    .entry(api_name.clone())
                    .or_insert_with(|| AchievementUnlockRecord {
                        id: api_name.clone(),
                        stat_id,
                        bit,
                        unlocked: live_st.unlocked,
                        unlock_time: if live_st.unlocked {
                            live_st.unlock_time as u64
                        } else {
                            0
                        },
                        manual_override: false,
                        manual_updated_at: 0,
                    });
            }
            for (api_name, &val) in &live_readback_stats {
                if let Some(st) = schema_stat_map.get(api_name.as_str()) {
                    let is_float = matches!(
                        st.stat_type,
                        StatValueType::Float | StatValueType::AverageRate
                    );
                    let encoded = if is_float {
                        (val as f32).to_bits()
                    } else {
                        (val.round() as i32) as u32
                    };
                    stat_map.entry(st.stat_id).or_insert_with(|| StatRecord {
                        stat_id: st.stat_id,
                        value: encoded,
                        is_float,
                        manual_override: false,
                        manual_updated_at: 0,
                    });
                }
            }
        }
        if let Some(ref schema) = parsed_schema_opt {
            let baseline_bin = offline_written_bin.as_deref().or(live_on_disk_bin.as_deref());
            if let Some(bytes) = baseline_bin {
                if let Ok(state) = read_user_game_stats_bin(bytes, schema) {
                    for def in &schema.achievements {
                        let (u, ts) = state
                            .achievements
                            .get(&def.api_name)
                            .copied()
                            .unwrap_or((false, 0));
                        ach_map
                            .entry(def.api_name.clone())
                            .or_insert_with(|| AchievementUnlockRecord {
                                id: def.api_name.clone(),
                                stat_id: def.stat_id,
                                bit: def.bit,
                                unlocked: u,
                                unlock_time: ts as u64,
                                manual_override: false,
                                manual_updated_at: 0,
                            });
                    }
                    for st in &schema.stats {
                        if let Some(&v) = state.stats.get(&st.api_name) {
                            let is_float = matches!(
                                st.stat_type,
                                StatValueType::Float | StatValueType::AverageRate
                            );
                            let encoded = if is_float {
                                (v as f32).to_bits()
                            } else {
                                (v.round() as i32) as u32
                            };
                            stat_map.entry(st.stat_id).or_insert_with(|| StatRecord {
                                stat_id: st.stat_id,
                                value: encoded,
                                is_float,
                                manual_override: false,
                                manual_updated_at: 0,
                            });
                        }
                    }
                }
            }
        }

        if let Some(achievements_too) = reset_all_stats {
            let mut touched_stat_ids: HashSet<u32> = HashSet::new();
            if let Some(ref schema) = parsed_schema_opt {
                for st in &schema.stats {
                    let confirmed_val = if steam_running {
                        live_readback_stats
                            .get(&st.api_name)
                            .copied()
                            .unwrap_or(st.default_val)
                    } else {
                        st.default_val
                    };
                    let is_float = matches!(
                        st.stat_type,
                        StatValueType::Float | StatValueType::AverageRate
                    );
                    let encoded = if is_float {
                        (confirmed_val as f32).to_bits()
                    } else {
                        (confirmed_val.round() as i32) as u32
                    };
                    touched_stat_ids.insert(st.stat_id);
                    stat_map.insert(
                        st.stat_id,
                        StatRecord {
                            stat_id: st.stat_id,
                            value: encoded,
                            is_float,
                            manual_override: true,
                            manual_updated_at: next_rev,
                        },
                    );
                }
            }
            for (sid, rec) in stat_map.iter_mut() {
                if !touched_stat_ids.contains(sid) {
                    rec.value = 0;
                    rec.manual_override = true;
                    rec.manual_updated_at = next_rev;
                }
            }

            if achievements_too {
                let mut touched_achs: HashSet<String> = HashSet::new();
                if let Some(ref schema) = parsed_schema_opt {
                    for def in &schema.achievements {
                        let (unlocked, unlock_time) = if steam_running {
                            live_readback_achs
                                .get(&def.api_name)
                                .map(|s| {
                                    (s.unlocked, if s.unlocked { s.unlock_time as u64 } else { 0 })
                                })
                                .unwrap_or((false, 0))
                        } else {
                            (false, 0)
                        };
                        touched_achs.insert(def.api_name.clone());
                        ach_map.insert(
                            def.api_name.clone(),
                            AchievementUnlockRecord {
                                id: def.api_name.clone(),
                                stat_id: def.stat_id,
                                bit: def.bit,
                                unlocked,
                                unlock_time,
                                manual_override: true,
                                manual_updated_at: next_rev,
                            },
                        );
                    }
                }
                for (id, rec) in ach_map.iter_mut() {
                    if !touched_achs.contains(id) {
                        let (unlocked, unlock_time) = if steam_running {
                            live_readback_achs
                                .get(id)
                                .map(|s| {
                                    (s.unlocked, if s.unlocked { s.unlock_time as u64 } else { 0 })
                                })
                                .unwrap_or((false, 0))
                        } else {
                            (false, 0)
                        };
                        rec.unlocked = unlocked;
                        rec.unlock_time = unlock_time;
                        rec.manual_override = true;
                        rec.manual_updated_at = next_rev;
                    }
                }
            }
        } else {
            let rej_ach_set: HashSet<&str> =
                rejected_achievements.iter().map(|s| s.as_str()).collect();
            for (api_name, &desired_unlocked) in &filtered_ach_changes {
                if rej_ach_set.contains(api_name.as_str()) {
                    continue;
                }
                let (stat_id, bit) = schema_ach_map
                    .get(api_name.as_str())
                    .copied()
                    .unwrap_or((1, 0));
                let confirmed_ts = if desired_unlocked {
                    live_readback_achs
                        .get(api_name)
                        .map(|s| s.unlock_time as u64)
                        .filter(|&t| t > 0)
                        .unwrap_or(now_ts)
                } else {
                    0
                };

                let rec = ach_map
                    .entry(api_name.clone())
                    .or_insert_with(|| AchievementUnlockRecord {
                        id: api_name.clone(),
                        stat_id,
                        bit,
                        unlocked: desired_unlocked,
                        unlock_time: confirmed_ts,
                        manual_override: true,
                        manual_updated_at: next_rev,
                    });
                if rec.stat_id == 0 {
                    rec.stat_id = stat_id;
                }
                if rec.bit == 0 && bit > 0 {
                    rec.bit = bit;
                }
                rec.unlocked = desired_unlocked;
                rec.unlock_time = confirmed_ts;
                rec.manual_override = true;
                rec.manual_updated_at = next_rev;
            }

            let rej_stat_set: HashSet<&str> = rejected_stats.iter().map(|s| s.as_str()).collect();
            for (api_name, &desired_val) in &filtered_stat_changes {
                if rej_stat_set.contains(api_name.as_str()) {
                    continue;
                }
                let Some(def) = schema_stat_map.get(api_name.as_str()) else {
                    continue;
                };
                let confirmed_val = if steam_running {
                    live_readback_stats
                        .get(api_name)
                        .copied()
                        .unwrap_or(desired_val)
                } else {
                    desired_val
                };
                let is_float = matches!(
                    def.stat_type,
                    StatValueType::Float | StatValueType::AverageRate
                );
                let encoded = if is_float {
                    (confirmed_val as f32).to_bits()
                } else {
                    (confirmed_val.round() as i32) as u32
                };
                stat_map.insert(
                    def.stat_id,
                    StatRecord {
                        stat_id: def.stat_id,
                        value: encoded,
                        is_float,
                        manual_override: true,
                        manual_updated_at: next_rev,
                    },
                );
            }
        }

        let mut merged_achs: Vec<AchievementUnlockRecord> = ach_map.into_values().collect();
        merged_achs.sort_by(|a, b| a.id.cmp(&b.id));
        vault_data.achievements = merged_achs;

        let mut merged_stats: Vec<StatRecord> = stat_map.into_values().collect();
        merged_stats.sort_by_key(|s| s.stat_id);
        vault_data.stats = merged_stats;

        if let Some(ref s_bytes) = schema_bytes_opt {
            vault_data.schema_b64 = Some(base64_encode(s_bytes));
        }
        if let Some(ref written) = offline_written_bin {
            vault_data.raw_user_game_stats_b64 = Some(base64_encode(written));
        } else if let (Some(achievements_too), Some(ref schema)) =
            (reset_all_stats, &parsed_schema_opt)
        {
            // Live mode ResetAllStats: generate lossless BKV snapshot in-memory without writing to Steam folder
            let prev_raw = live_on_disk_bin.clone().or_else(|| {
                vault_data
                    .raw_user_game_stats_b64
                    .as_deref()
                    .and_then(base64_decode)
            });
            let exported = apply_reset_all_stats_to_user_game_stats_bin(
                prev_raw.as_deref(),
                schema,
                achievements_too,
            )
            .unwrap_or_else(|_| export_user_game_stats_bin(&vault_data));
            if !exported.is_empty() {
                vault_data.raw_user_game_stats_b64 = Some(base64_encode(&exported));
            }
        } else {
            // Live mode: generate lossless BKV snapshot in-memory without writing to Steam folder (A1)
            let exported = if let Some(ref schema) = parsed_schema_opt {
                let prev_raw = live_on_disk_bin.clone().or_else(|| {
                    vault_data
                        .raw_user_game_stats_b64
                        .as_deref()
                        .and_then(base64_decode)
                });
                let full_achs: HashMap<String, bool> = vault_data
                    .achievements
                    .iter()
                    .map(|a| (a.id.clone(), a.unlocked))
                    .collect();
                let stat_id_to_api: HashMap<u32, (&str, bool)> = schema
                    .stats
                    .iter()
                    .map(|s| {
                        (
                            s.stat_id,
                            (
                                s.api_name.as_str(),
                                matches!(s.stat_type, StatValueType::Float | StatValueType::AverageRate),
                            ),
                        )
                    })
                    .collect();
                let full_stats: HashMap<String, f64> = vault_data
                    .stats
                    .iter()
                    .filter_map(|s| {
                        let (api, is_flt) = stat_id_to_api.get(&s.stat_id)?;
                        let v = if *is_flt || s.is_float {
                            f32::from_bits(s.value) as f64
                        } else {
                            (s.value as i32) as f64
                        };
                        Some(((*api).to_string(), v))
                    })
                    .collect();
                apply_changes_to_user_game_stats_bin(
                    prev_raw.as_deref(),
                    schema,
                    &full_achs,
                    &full_stats,
                    now_ts as u32,
                )
                .unwrap_or_else(|_| export_user_game_stats_bin(&vault_data))
            } else {
                export_user_game_stats_bin(&vault_data)
            };
            if !exported.is_empty() {
                vault_data.raw_user_game_stats_b64 = Some(base64_encode(&exported));
            }
        }

        if let Ok(stats_bytes) = serde_json::to_vec_pretty(&vault_data) {
            if write_file_atomic_with_backup(&stats_path, &stats_bytes).is_ok() {
                vault_synced = true;

                // Push to Google Drive (via injectable syncer)
                match cloud_syncer(account_id, app_id, &vault_data, &stats_bytes) {
                    Ok(Some(remote_merged)) => {
                        // Persist merged metadata (e.g. remote playtime) while keeping our authoritative overrides
                        if let Ok(final_bytes) = serde_json::to_vec_pretty(&remote_merged) {
                            let _ = write_file_atomic_with_backup(&stats_path, &final_bytes);
                        }
                        cloud_sync_status = "synced".to_string();
                    }
                    Ok(None) => {
                        cloud_sync_status = "not_connected".to_string();
                    }
                    Err(err_msg) => {
                        // Local & Vault remain successful; report cloud sync failure clearly
                        cloud_sync_status = "failed".to_string();
                        cloud_sync_error = Some(err_msg);
                    }
                }
            }
        }
    }

    // Build refreshed achievements & stats lists to return synchronized UI state
    let (updated_achievements, updated_stats) = if let Some(ref schema) = parsed_schema_opt {
        let mut ach_states: HashMap<String, (bool, u64)> = HashMap::new();
        let mut stat_values: HashMap<String, f64> = HashMap::new();

        if steam_running {
            for (k, v) in &live_readback_achs {
                ach_states.insert(k.clone(), (v.unlocked, v.unlock_time as u64));
            }
            stat_values = live_readback_stats;
        } else if let Some(ref bytes) = offline_written_bin {
            if let Ok(state) = read_user_game_stats_bin(bytes, schema) {
                for (k, (u, ts)) in state.achievements {
                    ach_states.insert(k, (u, ts as u64));
                }
                stat_values = state.stats;
            }
        } else {
            let bin_path = user_game_stats_bin_path(steam_path, account_id, app_id);
            if let Ok(bytes) = fs::read(&bin_path) {
                if let Ok(state) = read_user_game_stats_bin(&bytes, schema) {
                    for (k, (u, ts)) in state.achievements {
                        ach_states.insert(k, (u, ts as u64));
                    }
                    stat_values = state.stats;
                }
            }
        }

        build_managed_items_from_schema(app_id, schema, &ach_states, &stat_values)
    } else if steam_running && !live_readback_achs.is_empty() {
        // Direct Live fallback without local schema .bin (A3): return live achievements readback
        let mut achievements: Vec<ManagedAchievementItemDto> = live_readback_achs
            .iter()
            .map(|(api_name, st)| {
                let display_name = if st.display_name.trim().is_empty() {
                    api_name.clone()
                } else {
                    st.display_name.clone()
                };
                let unlock_time = if st.unlocked && st.unlock_time > 0 {
                    Some(st.unlock_time as u64)
                } else {
                    None
                };
                ManagedAchievementItemDto {
                    name: api_name.clone(),
                    display_name,
                    description: st.description.clone(),
                    icon: String::new(),
                    icon_gray: String::new(),
                    unlocked: st.unlocked,
                    unlock_time,
                    hidden: st.hidden,
                    protected: false,
                    permission: 0,
                    stat_id: 0,
                    bit: 0,
                    progress: None,
                }
            })
            .collect();
        achievements.sort_by(|a, b| {
            b.unlocked
                .cmp(&a.unlocked)
                .then_with(|| b.unlock_time.unwrap_or(0).cmp(&a.unlock_time.unwrap_or(0)))
                .then_with(|| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });
        (achievements, Vec::new())
    } else {
        (Vec::new(), Vec::new())
    };

    let message = match outcome.as_str() {
        "SavedLive" => {
            if let Some(achievements_too) = reset_all_stats {
                if achievements_too {
                    if is_pt {
                        "Estatísticas e conquistas redefinidas ao vivo na Steam com sucesso!".to_string()
                    } else {
                        "Stats and achievements reset live on Steam successfully!".to_string()
                    }
                } else if is_pt {
                    "Estatísticas redefinidas ao vivo na Steam com sucesso! As conquistas foram preservadas.".to_string()
                } else {
                    "Stats reset live on Steam successfully! Achievements were preserved.".to_string()
                }
            } else if is_stats_op {
                if is_pt {
                    "Estatísticas aplicadas ao vivo na Steam com sucesso!".to_string()
                } else {
                    "Stats applied live on Steam successfully!".to_string()
                }
            } else if is_pt {
                "Alterações aplicadas ao vivo na Steam com sucesso!".to_string()
            } else {
                "Changes applied live on Steam successfully!".to_string()
            }
        }
        "LivePartialReject" => {
            let rej_achs_n = rejected_achievements.len();
            let rej_stats_n = rejected_stats.len();
            if rej_stats_n > 0 && rej_achs_n == 0 {
                if is_pt {
                    format!(
                        "{} estatística(s) aplicada(s) ao vivo, mas {} estatística(s) foram recusadas pela Steam.",
                        applied_count, rej_stats_n
                    )
                } else {
                    format!(
                        "{} stat(s) applied live, but {} stat(s) were rejected by Steam.",
                        applied_count, rej_stats_n
                    )
                }
            } else if rej_stats_n > 0 && rej_achs_n > 0 {
                if is_pt {
                    format!(
                        "{} alteração(ões) aplicadas ao vivo, mas {} conquista(s) e {} estatística(s) foram recusadas pela Steam.",
                        applied_count, rej_achs_n, rej_stats_n
                    )
                } else {
                    format!(
                        "{} change(s) applied live, but {} achievement(s) and {} stat(s) were rejected by Steam.",
                        applied_count, rej_achs_n, rej_stats_n
                    )
                }
            } else if is_pt {
                format!(
                    "{} alteração(ões) aplicadas ao vivo, mas {} conquista(s) foram recusadas pela Steam.",
                    applied_count, rej_achs_n
                )
            } else {
                format!(
                    "{} change(s) applied live, but {} achievement(s) were rejected by Steam.",
                    applied_count, rej_achs_n
                )
            }
        }
        "LiveRejected" => {
            if is_reset_op {
                if is_pt {
                    "A Steam recusou a redefinição de estatísticas (ResetAllStats) ao vivo.".to_string()
                } else {
                    "Steam rejected the live stats reset (ResetAllStats).".to_string()
                }
            } else if is_stats_op {
                if is_pt {
                    "A Steam recusou a aplicação ao vivo das estatísticas selecionadas.".to_string()
                } else {
                    "Steam rejected the live stats update.".to_string()
                }
            } else if is_pt {
                "A Steam recusou a aplicação ao vivo das conquistas selecionadas.".to_string()
            } else {
                "Steam rejected the live achievements update.".to_string()
            }
        }
        "SavedToFile" => {
            if let Some(achievements_too) = reset_all_stats {
                if achievements_too {
                    if is_pt {
                        "Estatísticas e conquistas redefinidas localmente em Modo Offline com backup de segurança (.bak).".to_string()
                    } else {
                        "Stats and achievements reset locally in Offline Mode with safety backup (.bak).".to_string()
                    }
                } else if is_pt {
                    "Estatísticas redefinidas localmente em Modo Offline com backup de segurança (.bak). As conquistas foram preservadas.".to_string()
                } else {
                    "Stats reset locally in Offline Mode with safety backup (.bak). Achievements were preserved.".to_string()
                }
            } else if is_stats_op {
                if is_pt {
                    "Estatísticas salvas localmente em Modo Offline com backup de segurança (.bak).".to_string()
                } else {
                    "Stats saved locally in Offline Mode with safety backup (.bak).".to_string()
                }
            } else if is_pt {
                "Alterações salvas localmente em Modo Offline com backup de segurança (.bak).".to_string()
            } else {
                "Changes saved locally in Offline Mode with safety backup (.bak).".to_string()
            }
        }
        _ => op_error.clone().unwrap_or_else(|| {
            if is_reset_op {
                if is_pt {
                    "Falha ao redefinir estatísticas do jogo.".to_string()
                } else {
                    "Failed to reset game stats.".to_string()
                }
            } else if is_stats_op {
                if is_pt {
                    "Falha ao aplicar alterações de estatísticas.".to_string()
                } else {
                    "Failed to apply stat changes.".to_string()
                }
            } else if is_pt {
                "Falha ao aplicar alterações de conquistas.".to_string()
            } else {
                "Failed to apply achievement changes.".to_string()
            }
        }),
    };

    ApplyAchievementsResultDto {
        ok,
        outcome,
        mode_used,
        is_official,
        is_game_running,
        applied_count,
        rejected_achievements,
        rejected_stats,
        vault_synced,
        cloud_sync_status,
        cloud_sync_error,
        updated_achievements,
        updated_stats,
        message,
        error: if ok { None } else { op_error },
    }
}

fn cloud_upload_error_message(is_pt: bool) -> String {
    if is_pt {
        "Falha ao enviar stats.json para o Google Drive.".to_string()
    } else {
        "Failed to upload stats.json to Google Drive.".to_string()
    }
}

fn rebuild_merged_raw_bkv(merged: &mut GameStatsData) {
    let existing_raw = merged
        .raw_user_game_stats_b64
        .as_deref()
        .and_then(base64_decode);
    let now_u32 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32;
    let rebuilt = merged
        .schema_b64
        .as_deref()
        .and_then(base64_decode)
        .and_then(|sb| parse_user_game_stats_schema(&sb, "english").ok())
        .and_then(|schema| {
            let full_achs: HashMap<String, bool> = merged
                .achievements
                .iter()
                .map(|a| (a.id.clone(), a.unlocked))
                .collect();
            let stat_id_to_api: HashMap<u32, (&str, bool)> = schema
                .stats
                .iter()
                .map(|s| {
                    (
                        s.stat_id,
                        (
                            s.api_name.as_str(),
                            matches!(s.stat_type, StatValueType::Float | StatValueType::AverageRate),
                        ),
                    )
                })
                .collect();
            let full_stats: HashMap<String, f64> = merged
                .stats
                .iter()
                .filter_map(|s| {
                    let (api, is_flt) = stat_id_to_api.get(&s.stat_id)?;
                    let v = if *is_flt || s.is_float {
                        f32::from_bits(s.value) as f64
                    } else {
                        (s.value as i32) as f64
                    };
                    Some(((*api).to_string(), v))
                })
                .collect();
            apply_changes_to_user_game_stats_bin(
                existing_raw.as_deref(),
                &schema,
                &full_achs,
                &full_stats,
                now_u32,
            )
            .ok()
        })
        .unwrap_or_else(|| export_user_game_stats_bin(merged));
    if !rebuilt.is_empty() {
        merged.raw_user_game_stats_b64 = Some(base64_encode(&rebuilt));
    }
}

fn default_cloud_syncer(
    steam_path: &Path,
    account_id: u32,
    app_id: u32,
    authoritative: &GameStatsData,
    _initial_bytes: &[u8],
    is_pt: bool,
) -> Result<Option<GameStatsData>, String> {
    let Some(token_path) = crate::orphans::find_or_create_gdrive_token_file(steam_path) else {
        return Ok(None);
    };
    let Some(token) = refresh_access_token(&token_path) else {
        return Err(if is_pt {
            "Falha ao autenticar no Google Drive (token expirado ou sem conexão).".to_string()
        } else {
            "Failed to authenticate with Google Drive (expired token or no connection).".to_string()
        });
    };

    let mut merged = authoritative.clone();
    let mut merged_from_cloud = false;
    // Pull existing remote stats.json (if any) to preserve playtime, keeping our newer manual overrides
    if let Some(root_id) = find_or_create_drive_folder(&token, "ChronoKeep", None) {
        if let Some(acct_id) =
            find_or_create_drive_folder(&token, &account_id.to_string(), Some(&root_id))
        {
            if let Some(app_folder_id) =
                find_or_create_drive_folder(&token, &app_id.to_string(), Some(&acct_id))
            {
                if let DriveLookup::Found((meta, _)) =
                    find_drive_file_meta(&token, &app_folder_id, "stats.json")
                {
                    if let Some(cloud_bytes) = download_drive_file(&token, &meta.id) {
                        if let Ok(cloud_stats) =
                            serde_json::from_slice::<GameStatsData>(&cloud_bytes)
                        {
                            merged.merge_with(&cloud_stats);
                            merged_from_cloud = true;
                        }
                    }
                }
            }
        }
    }
    if merged_from_cloud {
        rebuild_merged_raw_bkv(&mut merged);
    }

    let upload_bytes = serde_json::to_vec_pretty(&merged).map_err(|e| {
        if is_pt {
            format!("Falha ao serializar stats.json para o Google Drive: {}", e)
        } else {
            format!("Failed to serialize stats.json for Google Drive: {}", e)
        }
    })?;

    let ok = crate::orphans::sync_orphan_file_to_drive_with_retry(
        &token,
        account_id,
        app_id,
        "stats.json",
        &upload_bytes,
    );
    if ok {
        Ok(Some(merged))
    } else {
        Err(cloud_upload_error_message(is_pt))
    }
}

#[tauri::command]
pub async fn get_game_achievements_manager(
    app_id: u32,
    steam_dir: Option<String>,
    vault_dir: Option<String>,
    lang: Option<String>,
    force_live_fetch: Option<bool>,
) -> GameAchievementsManagerDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        let steam_path = Path::new(&s_dir);
        let vault_path = Path::new(&v_dir);
        let steam_running = crate::service_mgr::is_process_running("steam.exe");
        let running_app_id = if steam_running {
            get_running_steam_app_id()
        } else {
            None
        };

        load_game_achievements_manager_with_runner_and_poll(
            app_id,
            steam_path,
            vault_path,
            lang.as_deref(),
            steam_running,
            running_app_id,
            force_live_fetch.unwrap_or(false),
            2_500,
            100,
            invoke_stats_helper,
        )
    })
    .await
    .unwrap_or_else(|e| GameAchievementsManagerDto {
        app_id,
        account_id: 0,
        is_official: false,
        origin: "tools".to_string(),
        steam_running: false,
        is_game_running: false,
        data_source: "none".to_string(),
        schema_status: "error".to_string(),
        total: 0,
        unlocked: 0,
        achievements: Vec::new(),
        stats: Vec::new(),
        error: Some(e.to_string()),
        read_only: false,
        cloud_only: false,
        cloud_backup_kind: None,
        from_cache: false,
        rate_limited: false,
        retry_after_ms: None,
        stats_updated_at: None,
    })
}

#[tauri::command]
pub async fn apply_game_achievements(
    req: ApplyAchievementsRequestDto,
) -> ApplyAchievementsResultDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = req
            .steam_dir
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(load_preferred_steam_dir);
        let v_dir = req
            .vault_dir
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        let steam_path = PathBuf::from(&s_dir);
        let vault_path = PathBuf::from(&v_dir);
        let steam_running = crate::service_mgr::is_process_running("steam.exe");
        let running_app_id = if steam_running {
            get_running_steam_app_id()
        } else {
            None
        };

        let sp_for_cloud = steam_path.clone();
        let is_pt_for_cloud = resolve_is_pt(&steam_path, req.lang.as_deref());
        apply_game_stats_and_achievements_with_cloud_flag(
            req.app_id,
            &req.changes,
            &HashMap::new(),
            None,
            req.official_confirmed,
            req.cloud_only,
            &steam_path,
            &vault_path,
            req.lang.as_deref(),
            steam_running,
            running_app_id,
            invoke_stats_helper,
            move |acct, aid, data, bytes| {
                default_cloud_syncer(&sp_for_cloud, acct, aid, data, bytes, is_pt_for_cloud)
            },
        )
    })
    .await
    .unwrap_or_else(|e| ApplyAchievementsResultDto {
        ok: false,
        outcome: "Failed".to_string(),
        mode_used: "none".to_string(),
        is_official: false,
        is_game_running: false,
        applied_count: 0,
        rejected_achievements: Vec::new(),
        rejected_stats: Vec::new(),
        vault_synced: false,
        cloud_sync_status: "skipped".to_string(),
        cloud_sync_error: None,
        updated_achievements: Vec::new(),
        updated_stats: Vec::new(),
        message: e.to_string(),
        error: Some(e.to_string()),
    })
}

#[tauri::command]
pub async fn apply_game_stats(req: ApplyStatsRequestDto) -> ApplyAchievementsResultDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = req
            .steam_dir
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(load_preferred_steam_dir);
        let v_dir = req
            .vault_dir
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        let steam_path = PathBuf::from(&s_dir);
        let vault_path = PathBuf::from(&v_dir);
        let steam_running = crate::service_mgr::is_process_running("steam.exe");
        let running_app_id = if steam_running {
            get_running_steam_app_id()
        } else {
            None
        };

        let sp_for_cloud = steam_path.clone();
        let is_pt_for_cloud = resolve_is_pt(&steam_path, req.lang.as_deref());
        apply_game_stats_and_achievements_with_cloud_flag(
            req.app_id,
            &HashMap::new(),
            &req.changes,
            None,
            req.official_confirmed,
            req.cloud_only,
            &steam_path,
            &vault_path,
            req.lang.as_deref(),
            steam_running,
            running_app_id,
            invoke_stats_helper,
            move |acct, aid, data, bytes| {
                default_cloud_syncer(&sp_for_cloud, acct, aid, data, bytes, is_pt_for_cloud)
            },
        )
    })
    .await
    .unwrap_or_else(|e| ApplyAchievementsResultDto {
        ok: false,
        outcome: "Failed".to_string(),
        mode_used: "none".to_string(),
        is_official: false,
        is_game_running: false,
        applied_count: 0,
        rejected_achievements: Vec::new(),
        rejected_stats: Vec::new(),
        vault_synced: false,
        cloud_sync_status: "skipped".to_string(),
        cloud_sync_error: None,
        updated_achievements: Vec::new(),
        updated_stats: Vec::new(),
        message: e.to_string(),
        error: Some(e.to_string()),
    })
}

#[tauri::command]
pub async fn reset_game_stats(req: ResetAllStatsRequestDto) -> ApplyAchievementsResultDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = req
            .steam_dir
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(load_preferred_steam_dir);
        let v_dir = req
            .vault_dir
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        let steam_path = PathBuf::from(&s_dir);
        let vault_path = PathBuf::from(&v_dir);
        let steam_running = crate::service_mgr::is_process_running("steam.exe");
        let running_app_id = if steam_running {
            get_running_steam_app_id()
        } else {
            None
        };

        let sp_for_cloud = steam_path.clone();
        let is_pt_for_cloud = resolve_is_pt(&steam_path, req.lang.as_deref());
        apply_game_stats_and_achievements_with_cloud_flag(
            req.app_id,
            &HashMap::new(),
            &HashMap::new(),
            Some(req.achievements_too),
            req.official_confirmed,
            req.cloud_only,
            &steam_path,
            &vault_path,
            req.lang.as_deref(),
            steam_running,
            running_app_id,
            invoke_stats_helper,
            move |acct, aid, data, bytes| {
                default_cloud_syncer(&sp_for_cloud, acct, aid, data, bytes, is_pt_for_cloud)
            },
        )
    })
    .await
    .unwrap_or_else(|e| ApplyAchievementsResultDto {
        ok: false,
        outcome: "Failed".to_string(),
        mode_used: "none".to_string(),
        is_official: false,
        is_game_running: false,
        applied_count: 0,
        rejected_achievements: Vec::new(),
        rejected_stats: Vec::new(),
        vault_synced: false,
        cloud_sync_status: "skipped".to_string(),
        cloud_sync_error: None,
        updated_achievements: Vec::new(),
        updated_stats: Vec::new(),
        message: e.to_string(),
        error: Some(e.to_string()),
    })
}

const CLOUD_STATS_CACHE_SCHEMA_VERSION: u32 = 1;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct CachedCloudStatsEntry {
    pub schema_version: u32,
    pub account_fingerprint: String,
    pub account_id: u32,
    pub app_id: u32,
    pub stats_file_id: String,
    #[serde(default)]
    pub stats_md5: Option<String>,
    #[serde(default)]
    pub stats_modified_ts: Option<u64>,
    pub cached_at_ts: u64,
    pub raw_stats_json: String,
}

pub(crate) fn get_cloud_stats_cache_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(appdata)
            .join("ChronoKeep")
            .join("cloud_stats_cache");
        let _ = fs::create_dir_all(&p);
        return p;
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            let p = parent.join("cloud_stats_cache");
            let _ = fs::create_dir_all(&p);
            return p;
        }
    }
    let p = PathBuf::from("cloud_stats_cache");
    let _ = fs::create_dir_all(&p);
    p
}

fn cloud_stats_cache_file_path(cache_dir: &Path, account_id: u32, app_id: u32) -> PathBuf {
    cache_dir.join(format!("{}_{}.json", account_id, app_id))
}

pub(crate) fn load_cached_cloud_stats_at_dir(
    cache_dir: &Path,
    fingerprint: &str,
    descriptor: &CloudStatsDescriptor,
) -> Option<CachedCloudStatsEntry> {
    if fingerprint.trim().is_empty()
        || descriptor.account_id == 0
        || is_system_app_id(descriptor.app_id)
    {
        return None;
    }
    let expected_file_id = descriptor.stats_file_id.as_deref()?.trim();
    if expected_file_id.is_empty() {
        return None;
    }
    let path = cloud_stats_cache_file_path(cache_dir, descriptor.account_id, descriptor.app_id);
    let content = fs::read_to_string(&path).ok()?;
    let entry: CachedCloudStatsEntry = serde_json::from_str(&content).ok()?;

    if entry.schema_version != CLOUD_STATS_CACHE_SCHEMA_VERSION {
        return None;
    }
    if entry.account_fingerprint != fingerprint
        || entry.account_id != descriptor.account_id
        || entry.app_id != descriptor.app_id
        || entry.stats_file_id != expected_file_id
    {
        return None;
    }

    if descriptor.stats_md5.is_some() {
        if entry.stats_md5 != descriptor.stats_md5 {
            return None;
        }
    } else if entry.stats_modified_ts != descriptor.stats_modified_ts {
        return None;
    }

    Some(entry)
}

pub(crate) fn save_cached_cloud_stats_at_dir(cache_dir: &Path, entry: &CachedCloudStatsEntry) {
    if entry.account_fingerprint.trim().is_empty()
        || entry.account_id == 0
        || is_system_app_id(entry.app_id)
    {
        return;
    }
    let _ = fs::create_dir_all(cache_dir);
    let path = cloud_stats_cache_file_path(cache_dir, entry.account_id, entry.app_id);
    let Ok(json) = serde_json::to_string_pretty(entry) else {
        return;
    };
    let tmp_path = path.with_extension("json.tmp");
    if fs::write(&tmp_path, json.as_bytes()).is_ok() {
        if fs::rename(&tmp_path, &path).is_err() {
            let _ = fs::remove_file(&path);
            if fs::rename(&tmp_path, &path).is_err() {
                let _ = fs::remove_file(&tmp_path);
                let _ = fs::write(&path, json.as_bytes());
            }
        }
    } else {
        let _ = fs::write(&path, json.as_bytes());
    }
}

fn cloud_only_saves_only_dto(
    app_id: u32,
    account_id: u32,
    from_cache: bool,
    stats_updated_at: Option<u64>,
) -> GameAchievementsManagerDto {
    GameAchievementsManagerDto {
        app_id,
        account_id,
        is_official: false,
        origin: "cloud".to_string(),
        steam_running: false,
        is_game_running: false,
        data_source: "cloud_stats_json".to_string(),
        schema_status: "cloud_saves_only".to_string(),
        total: 0,
        unlocked: 0,
        achievements: Vec::new(),
        stats: Vec::new(),
        error: None,
        read_only: true,
        cloud_only: true,
        cloud_backup_kind: Some("saves_only".to_string()),
        from_cache,
        rate_limited: false,
        retry_after_ms: None,
        stats_updated_at,
    }
}

fn cloud_only_rate_limited_dto(
    app_id: u32,
    account_id: u32,
    rem_ms: u64,
    is_pt: bool,
) -> GameAchievementsManagerDto {
    GameAchievementsManagerDto {
        app_id,
        account_id,
        is_official: false,
        origin: "cloud".to_string(),
        steam_running: false,
        is_game_running: false,
        data_source: "cloud_stats_json".to_string(),
        schema_status: "rate_limited".to_string(),
        total: 0,
        unlocked: 0,
        achievements: Vec::new(),
        stats: Vec::new(),
        error: Some(rate_limit_pause_message(is_pt, rem_ms)),
        read_only: true,
        cloud_only: true,
        cloud_backup_kind: None,
        from_cache: false,
        rate_limited: true,
        retry_after_ms: Some(rem_ms),
        stats_updated_at: None,
    }
}

fn cloud_only_error_dto(
    app_id: u32,
    account_id: u32,
    error_msg: String,
) -> GameAchievementsManagerDto {
    GameAchievementsManagerDto {
        app_id,
        account_id,
        is_official: false,
        origin: "cloud".to_string(),
        steam_running: false,
        is_game_running: false,
        data_source: "cloud_stats_json".to_string(),
        schema_status: "error".to_string(),
        total: 0,
        unlocked: 0,
        achievements: Vec::new(),
        stats: Vec::new(),
        error: Some(error_msg),
        read_only: true,
        cloud_only: true,
        cloud_backup_kind: None,
        from_cache: false,
        rate_limited: false,
        retry_after_ms: None,
        stats_updated_at: None,
    }
}

fn friendly_cloud_stats_error(is_pt: bool, detail: &str) -> String {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("auth_expired") || lower.contains("unauthorized") || lower.contains("401") {
        if is_pt {
            "Sua sessão do Google Drive expirou. Reconecte o Google Drive nas Configurações para consultar backups na nuvem.".to_string()
        } else {
            "Your Google Drive session has expired. Reconnect Google Drive in Settings to view cloud backups.".to_string()
        }
    } else if lower.contains("invalid_json") || lower.contains("corrupt") || lower.contains("utf8")
    {
        if is_pt {
            "O arquivo de conquistas/estatísticas deste backup na nuvem está ilegível ou corrompido.".to_string()
        } else {
            "The achievements/stats file in this cloud backup is unreadable or corrupted.".to_string()
        }
    } else if is_pt {
        "Não foi possível baixar os dados de conquistas e estatísticas do Google Drive. Verifique sua conexão e tente novamente.".to_string()
    } else {
        "Could not download achievements and stats data from Google Drive. Check your connection and try again.".to_string()
    }
}

pub(crate) fn build_cloud_only_dto_from_stats_data(
    app_id: u32,
    account_id: u32,
    stats_data: &GameStatsData,
    lang_param: &str,
    from_cache: bool,
) -> GameAchievementsManagerDto {
    let stats_updated_at = (stats_data.updated_at > 0).then_some(stats_data.updated_at);

    let parsed_schema_opt = stats_data
        .schema_b64
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .and_then(base64_decode)
        .and_then(|bytes| parse_user_game_stats_schema(&bytes, lang_param).ok())
        .filter(|s| !s.achievements.is_empty() || !s.stats.is_empty());

    let parsed_lc_opt = stats_data
        .librarycache_achievements_b64
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .and_then(base64_decode)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|s| parse_local_librarycache_achievements(&s));

    // Level 1: Complete backup (valid schema_b64)
    if let Some(schema) = parsed_schema_opt {
        let mut ach_states: HashMap<String, (bool, u64)> = HashMap::new();
        let mut stat_values: HashMap<String, f64> = HashMap::new();

        if let Some(raw_b64) = stats_data
            .raw_user_game_stats_b64
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            if let Some(bin_bytes) = base64_decode(raw_b64) {
                if let Ok(user_state) = read_user_game_stats_bin(&bin_bytes, &schema) {
                    for (k, (u, ts)) in user_state.achievements {
                        ach_states.insert(k, (u, ts as u64));
                    }
                    for (k, v) in user_state.stats {
                        stat_values.insert(k, v);
                    }
                }
            }
        }

        // Merge stats_data.achievements (respecting manual_override and keeping highest unlock_time)
        for rec in &stats_data.achievements {
            if rec.id.trim().is_empty() {
                continue;
            }
            if rec.manual_override {
                ach_states.insert(
                    rec.id.clone(),
                    (rec.unlocked, if rec.unlocked { rec.unlock_time } else { 0 }),
                );
            } else {
                match ach_states.get_mut(&rec.id) {
                    Some(existing) => {
                        if rec.unlocked {
                            existing.0 = true;
                            existing.1 = existing.1.max(rec.unlock_time);
                        }
                    }
                    None => {
                        ach_states.insert(
                            rec.id.clone(),
                            (rec.unlocked, if rec.unlocked { rec.unlock_time } else { 0 }),
                        );
                    }
                }
            }
        }

        // Merge stats_data.stats mapped by stat_id -> schema api_name
        let stat_def_by_id: HashMap<u32, &StatDefinition> =
            schema.stats.iter().map(|s| (s.stat_id, s)).collect();
        for rec in &stats_data.stats {
            if let Some(def) = stat_def_by_id.get(&rec.stat_id) {
                let val = if rec.is_float || def.stat_type != StatValueType::Integer {
                    f32::from_bits(rec.value) as f64
                } else {
                    (rec.value as i32) as f64
                };
                if val.is_finite() {
                    stat_values.insert(def.api_name.clone(), val);
                }
            }
        }

        // Complement missing unlock_time via librarycache_achievements_b64
        if let Some((ref lc_map, _)) = parsed_lc_opt {
            for (api_name, &(lc_unlocked, lc_ts, _hidden)) in lc_map {
                if !lc_unlocked {
                    continue;
                }
                match ach_states.get_mut(api_name) {
                    Some(existing) => {
                        if existing.0 && existing.1 == 0 {
                            if let Some(t) = lc_ts.filter(|&t| t > 0) {
                                existing.1 = t;
                            }
                        }
                    }
                    None => {
                        ach_states.insert(api_name.clone(), (true, lc_ts.unwrap_or(0)));
                    }
                }
            }
        }

        let (achievements, stats) =
            build_managed_items_from_schema(app_id, &schema, &ach_states, &stat_values);
        let total = achievements.len();
        let unlocked = achievements.iter().filter(|a| a.unlocked).count();

        return GameAchievementsManagerDto {
            app_id,
            account_id,
            is_official: false,
            origin: "cloud".to_string(),
            steam_running: false,
            is_game_running: false,
            data_source: "cloud_stats_json".to_string(),
            schema_status: "ok".to_string(),
            total,
            unlocked,
            achievements,
            stats,
            error: None,
            read_only: true,
            cloud_only: true,
            cloud_backup_kind: Some("complete".to_string()),
            from_cache,
            rate_limited: false,
            retry_after_ms: None,
            stats_updated_at,
        };
    }

    // Level 2: Partial backup (librarycache and/or raw achievements/stats without valid schema_b64)
    let mut ach_by_id: HashMap<String, ManagedAchievementItemDto> = HashMap::new();
    if let Some((_, lc_entries)) = parsed_lc_opt {
        for entry in lc_entries {
            if entry.strID.trim().is_empty() {
                continue;
            }
            let is_unlocked = entry.bAchieved.unwrap_or(false);
            let raw_icon = entry.get_icon_raw().unwrap_or_default();
            let raw_gray = entry
                .get_icon_gray_raw()
                .unwrap_or_else(|| raw_icon.clone());
            let display_name = entry
                .strName
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| entry.strID.clone());
            ach_by_id.insert(
                entry.strID.clone(),
                ManagedAchievementItemDto {
                    name: entry.strID,
                    display_name,
                    description: entry.strDescription.unwrap_or_default(),
                    icon: canonicalize_steam_icon_url(app_id, &raw_icon),
                    icon_gray: canonicalize_steam_icon_url(app_id, &raw_gray),
                    unlocked: is_unlocked,
                    unlock_time: if is_unlocked {
                        entry.rtUnlocked.filter(|&t| t > 0)
                    } else {
                        None
                    },
                    hidden: entry.bHidden.unwrap_or(false),
                    protected: false,
                    permission: 0,
                    stat_id: 0,
                    bit: 0,
                    progress: None,
                },
            );
        }
    }

    for rec in &stats_data.achievements {
        if rec.id.trim().is_empty() {
            continue;
        }
        match ach_by_id.get_mut(&rec.id) {
            Some(existing) => {
                if existing.stat_id == 0 {
                    existing.stat_id = rec.stat_id;
                    existing.bit = rec.bit;
                }
                if rec.manual_override {
                    existing.unlocked = rec.unlocked;
                    existing.unlock_time = if rec.unlocked && rec.unlock_time > 0 {
                        Some(rec.unlock_time)
                    } else {
                        None
                    };
                } else if rec.unlocked {
                    existing.unlocked = true;
                    let best_ts = existing.unlock_time.unwrap_or(0).max(rec.unlock_time);
                    existing.unlock_time = (best_ts > 0).then_some(best_ts);
                }
            }
            None => {
                ach_by_id.insert(
                    rec.id.clone(),
                    ManagedAchievementItemDto {
                        name: rec.id.clone(),
                        display_name: rec.id.clone(),
                        description: String::new(),
                        icon: String::new(),
                        icon_gray: String::new(),
                        unlocked: rec.unlocked,
                        unlock_time: if rec.unlocked && rec.unlock_time > 0 {
                            Some(rec.unlock_time)
                        } else {
                            None
                        },
                        hidden: false,
                        protected: false,
                        permission: 0,
                        stat_id: rec.stat_id,
                        bit: rec.bit,
                        progress: None,
                    },
                );
            }
        }
    }

    let mut achievements: Vec<ManagedAchievementItemDto> = ach_by_id.into_values().collect();
    achievements.sort_by(|a, b| {
        b.unlocked
            .cmp(&a.unlocked)
            .then_with(|| b.unlock_time.unwrap_or(0).cmp(&a.unlock_time.unwrap_or(0)))
            .then_with(|| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut stats_by_id: HashMap<u32, ManagedStatItemDto> = HashMap::new();
    for rec in &stats_data.stats {
        let raw_val = if rec.is_float {
            f32::from_bits(rec.value) as f64
        } else {
            (rec.value as i32) as f64
        };
        let current_value = if raw_val.is_finite() { raw_val } else { 0.0 };
        stats_by_id.insert(
            rec.stat_id,
            ManagedStatItemDto {
                stat_id: rec.stat_id,
                api_name: format!("stat_{}", rec.stat_id),
                display_name: format!("Stat #{}", rec.stat_id),
                stat_type: if rec.is_float {
                    StatValueType::Float
                } else {
                    StatValueType::Integer
                },
                current_value,
                min_val: None,
                max_val: None,
                default_val: 0.0,
                increment_only: false,
                protected: false,
                permission: 0,
            },
        );
    }
    let mut stats: Vec<ManagedStatItemDto> = stats_by_id.into_values().collect();
    stats.sort_by_key(|s| s.stat_id);

    if !achievements.is_empty() || !stats.is_empty() {
        let total = achievements.len();
        let unlocked = achievements.iter().filter(|a| a.unlocked).count();
        return GameAchievementsManagerDto {
            app_id,
            account_id,
            is_official: false,
            origin: "cloud".to_string(),
            steam_running: false,
            is_game_running: false,
            data_source: "cloud_stats_json".to_string(),
            schema_status: "cloud_partial".to_string(),
            total,
            unlocked,
            achievements,
            stats,
            error: None,
            read_only: true,
            cloud_only: true,
            cloud_backup_kind: Some("partial".to_string()),
            from_cache,
            rate_limited: false,
            retry_after_ms: None,
            stats_updated_at,
        };
    }

    // Level 3: Saves-only backup
    cloud_only_saves_only_dto(app_id, account_id, from_cache, stats_updated_at)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn load_cloud_only_achievements_with_ops<FDownload, FRefreshDesc>(
    app_id: u32,
    account_id: u32,
    steam_path: &Path,
    cache_dir: &Path,
    account_fingerprint: &str,
    lang: Option<&str>,
    force_refresh: bool,
    initial_descriptor: Option<CloudStatsDescriptor>,
    rate_limit_remaining_ms: Option<u64>,
    mut refresh_descriptor: FRefreshDesc,
    mut download_file: FDownload,
) -> GameAchievementsManagerDto
where
    FDownload: FnMut(&str) -> DriveListStatus<Vec<u8>>,
    FRefreshDesc: FnMut() -> Result<Option<CloudStatsDescriptor>, (bool, Option<u64>, String)>,
{
    let is_pt = resolve_is_pt(steam_path, lang);
    let lang_param = if is_pt { "brazilian" } else { "english" };

    if is_system_app_id(app_id) {
        let msg = if is_pt {
            format!(
                "O AppID {} é um AppID interno protegido da Steam/Valve e não pode ser consultado.",
                app_id
            )
        } else {
            format!(
                "AppID {} is a protected Steam/Valve system AppID and cannot be inspected.",
                app_id
            )
        };
        return cloud_only_error_dto(app_id, account_id, msg);
    }

    if account_id == 0 {
        let msg = if is_pt {
            "Conta Steam não identificada para consultar o backup na nuvem.".to_string()
        } else {
            "Steam account not identified to inspect the cloud backup.".to_string()
        };
        return cloud_only_error_dto(app_id, 0, msg);
    }

    let need_descriptor_refresh = !matches!(
        initial_descriptor,
        Some(ref desc) if desc.stats_meta_checked && !force_refresh
    );

    let descriptor = if !need_descriptor_refresh {
        initial_descriptor
    } else if let Some(rem_ms) = rate_limit_remaining_ms {
        if initial_descriptor
            .as_ref()
            .map(|d| d.stats_meta_checked)
            .unwrap_or(false)
        {
            initial_descriptor
        } else {
            return cloud_only_rate_limited_dto(app_id, account_id, rem_ms, is_pt);
        }
    } else {
        match refresh_descriptor() {
            Ok(desc_opt) => desc_opt,
            Err((true, rem_opt, _detail)) => {
                let rem_ms = rem_opt.unwrap_or(15_000);
                return cloud_only_rate_limited_dto(app_id, account_id, rem_ms, is_pt);
            }
            Err((false, _, detail)) => {
                return cloud_only_error_dto(
                    app_id,
                    account_id,
                    friendly_cloud_stats_error(is_pt, &detail),
                );
            }
        }
    };

    let Some(desc) = descriptor else {
        return cloud_only_saves_only_dto(app_id, account_id, false, None);
    };

    let stats_file_id = match desc.stats_file_id.as_deref().map(str::trim) {
        Some(fid) if desc.has_stats && !fid.is_empty() => fid.to_string(),
        _ => return cloud_only_saves_only_dto(app_id, account_id, false, None),
    };

    // Cache hit check (also works during rate-limit pause!)
    if !force_refresh || rate_limit_remaining_ms.is_some() {
        if let Some(cached) =
            load_cached_cloud_stats_at_dir(cache_dir, account_fingerprint, &desc)
        {
            if let Ok(stats_data) = serde_json::from_str::<GameStatsData>(&cached.raw_stats_json) {
                return build_cloud_only_dto_from_stats_data(
                    app_id,
                    account_id,
                    &stats_data,
                    lang_param,
                    true,
                );
            }
        }
    }

    if let Some(rem_ms) = rate_limit_remaining_ms {
        return cloud_only_rate_limited_dto(app_id, account_id, rem_ms, is_pt);
    }

    match download_file(&stats_file_id) {
        DriveListStatus::Ok(bytes) => {
            let Ok(raw_json) = String::from_utf8(bytes) else {
                return cloud_only_error_dto(
                    app_id,
                    account_id,
                    friendly_cloud_stats_error(is_pt, "utf8"),
                );
            };
            let Ok(stats_data) = serde_json::from_str::<GameStatsData>(&raw_json) else {
                return cloud_only_error_dto(
                    app_id,
                    account_id,
                    friendly_cloud_stats_error(is_pt, "invalid_json"),
                );
            };
            let now_ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let entry = CachedCloudStatsEntry {
                schema_version: CLOUD_STATS_CACHE_SCHEMA_VERSION,
                account_fingerprint: account_fingerprint.to_string(),
                account_id,
                app_id,
                stats_file_id,
                stats_md5: desc.stats_md5.clone(),
                stats_modified_ts: desc.stats_modified_ts,
                cached_at_ts: now_ts,
                raw_stats_json: raw_json,
            };
            save_cached_cloud_stats_at_dir(cache_dir, &entry);
            build_cloud_only_dto_from_stats_data(app_id, account_id, &stats_data, lang_param, false)
        }
        DriveListStatus::AuthExpired => cloud_only_error_dto(
            app_id,
            account_id,
            friendly_cloud_stats_error(is_pt, "auth_expired"),
        ),
        DriveListStatus::Error(detail) => {
            if is_rate_limited_diagnostic(&detail) {
                let rem_ms = current_global_rate_limit_ms().unwrap_or(15_000);
                cloud_only_rate_limited_dto(app_id, account_id, rem_ms, is_pt)
            } else {
                cloud_only_error_dto(
                    app_id,
                    account_id,
                    friendly_cloud_stats_error(is_pt, &detail),
                )
            }
        }
    }
}

#[tauri::command]
pub async fn get_cloud_only_achievements(
    app_id: u32,
    account_id: Option<u32>,
    steam_dir: Option<String>,
    vault_dir: Option<String>,
    lang: Option<String>,
    force_refresh: Option<bool>,
) -> GameAchievementsManagerDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        let steam_path = Path::new(&s_dir);
        let vault_path = Path::new(&v_dir);
        let is_pt = resolve_is_pt(steam_path, lang.as_deref());

        let effective_account = account_id
            .filter(|&a| a > 0)
            .unwrap_or_else(|| resolve_target_steam_account(steam_path, vault_path, None));

        if is_system_app_id(app_id) {
            return load_cloud_only_achievements_with_ops(
                app_id,
                effective_account,
                steam_path,
                &get_cloud_stats_cache_dir(),
                "",
                lang.as_deref(),
                false,
                None,
                None,
                || Ok(None),
                |_| DriveListStatus::Error("unreachable".to_string()),
            );
        }

        let Some(token_path) = crate::orphans::find_or_create_gdrive_token_file(steam_path) else {
            let msg = if is_pt {
                "Google Drive não conectado.".to_string()
            } else {
                "Google Drive not connected.".to_string()
            };
            return cloud_only_error_dto(app_id, effective_account, msg);
        };

        let fp = compute_account_fingerprint(&token_path).unwrap_or_default();
        let initial_descriptor =
            lookup_cloud_stats_descriptor(steam_path, effective_account, app_id);
        let cache_dir = get_cloud_stats_cache_dir();
        let rl_rem = current_global_rate_limit_ms();
        let opts = DriveRequestOptions::interactive();

        let token_path_ref = &token_path;
        let fp_ref = fp.as_str();

        let force_refresh_flag = force_refresh.unwrap_or(false);
        load_cloud_only_achievements_with_ops(
            app_id,
            effective_account,
            steam_path,
            &cache_dir,
            fp_ref,
            lang.as_deref(),
            force_refresh_flag,
            initial_descriptor,
            rl_rem,
            || {
                let _gate = gui_cloud_inspect_gate()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(rem) = current_global_rate_limit_ms() {
                    return Err((true, Some(rem), "rate_limit_cooldown".to_string()));
                }
                let access_token = match get_access_token_checked_with_options(token_path_ref, opts)
                {
                    DriveTokenStatus::Valid(tok) => tok,
                    DriveTokenStatus::AuthExpired => {
                        return Err((false, None, "auth_expired".to_string()));
                    }
                    DriveTokenStatus::NotConfigured => {
                        return Err((false, None, "not_connected".to_string()));
                    }
                    DriveTokenStatus::NetworkError => {
                        let is_rl = current_global_rate_limit_ms().is_some();
                        let rem = if is_rl {
                            Some(current_global_rate_limit_ms().unwrap_or(15_000))
                        } else {
                            None
                        };
                        return Err((is_rl, rem, "network_error".to_string()));
                    }
                };
                refresh_cloud_stats_descriptor_from_snapshot(
                    steam_path,
                    vault_path,
                    &access_token,
                    (!fp_ref.is_empty()).then_some(fp_ref),
                    effective_account,
                    app_id,
                    force_refresh_flag,
                )
            },
            |file_id| {
                let _gate = gui_cloud_inspect_gate()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(rem) = current_global_rate_limit_ms() {
                    return DriveListStatus::Error(format!(
                        "rate_limit_cooldown retry_after={}s",
                        rem.div_ceil(1_000).max(1)
                    ));
                }
                let access_token = match get_access_token_checked_with_options(token_path_ref, opts)
                {
                    DriveTokenStatus::Valid(tok) => tok,
                    DriveTokenStatus::AuthExpired => return DriveListStatus::AuthExpired,
                    DriveTokenStatus::NotConfigured => {
                        return DriveListStatus::Error("not_connected".to_string());
                    }
                    DriveTokenStatus::NetworkError => {
                        if let Some(rem) = current_global_rate_limit_ms() {
                            return DriveListStatus::Error(format!(
                                "rate_limit_cooldown retry_after={}s",
                                rem.div_ceil(1_000).max(1)
                            ));
                        }
                        return DriveListStatus::Error("network_error".to_string());
                    }
                };
                download_drive_file_status_with_options(&access_token, file_id, opts)
            },
        )
    })
    .await
    .unwrap_or_else(|e| cloud_only_error_dto(app_id, account_id.unwrap_or(0), e.to_string()))
}

#[tauri::command]
pub async fn check_achievements_runtime_status(app_id: u32) -> AchievementsRuntimeStatusDto {
    tauri::async_runtime::spawn_blocking(move || {
        let steam_running = crate::service_mgr::is_process_running("steam.exe");
        let running_app_id = if steam_running {
            get_running_steam_app_id()
        } else {
            None
        };
        AchievementsRuntimeStatusDto {
            steam_running,
            running_app_id,
            is_game_running: steam_running && running_app_id == Some(app_id),
        }
    })
    .await
    .unwrap_or(AchievementsRuntimeStatusDto {
        steam_running: false,
        running_app_id: None,
        is_game_running: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cr_common::stats::{serialize_kv1_tree, KvNode, KvValue};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn kv_obj(name: &str, children: Vec<KvNode>) -> KvNode {
        KvNode {
            name: name.to_string(),
            value: KvValue::Object(children),
        }
    }

    fn kv_str(name: &str, val: &str) -> KvNode {
        KvNode {
            name: name.to_string(),
            value: KvValue::Str(val.to_string()),
        }
    }

    fn kv_int(name: &str, val: i32) -> KvNode {
        KvNode {
            name: name.to_string(),
            value: KvValue::Int32(val),
        }
    }

    fn make_temp_env(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "chronokeep_ach_{}_{}_{}",
            tag,
            std::process::id(),
            nanos
        ));
        let steam = root.join("steam");
        let vault = root.join("vault");
        fs::create_dir_all(steam.join("appcache").join("stats")).unwrap();
        fs::create_dir_all(steam.join("userdata").join("12345").join("config")).unwrap();
        fs::write(
            steam
                .join("userdata")
                .join("12345")
                .join("config")
                .join("localconfig.vdf"),
            "\"UserLocalConfigStore\"\n{}\n",
        )
        .unwrap();
        fs::create_dir_all(&vault).unwrap();
        (root, steam, vault)
    }

    fn build_schema_with_progress_hidden_protected(app_id: u32) -> Vec<u8> {
        let tree = vec![kv_obj(
            &app_id.to_string(),
            vec![kv_obj(
                "stats",
                vec![
                    kv_obj(
                        "1",
                        vec![
                            kv_str("type", "INT"),
                            kv_str("name", "STAT_GEMS"),
                            kv_int("min", 0),
                            kv_int("max", 50),
                            kv_int("default", 0),
                        ],
                    ),
                    kv_obj(
                        "80",
                        vec![
                            kv_str("type", "ACHIEVEMENTS"),
                            kv_obj(
                                "bits",
                                vec![
                                    kv_obj(
                                        "0",
                                        vec![
                                            kv_str("name", "ACH_OPEN"),
                                            kv_obj(
                                                "display",
                                                vec![
                                                    kv_obj(
                                                        "name",
                                                        vec![
                                                            kv_str("english", "Collector"),
                                                            kv_str("brazilian", "Colecionador"),
                                                        ],
                                                    ),
                                                    kv_obj(
                                                        "desc",
                                                        vec![kv_str("english", "Find 50 gems")],
                                                    ),
                                                    kv_int("hidden", 0),
                                                    kv_str("icon", "open.jpg"),
                                                ],
                                            ),
                                            kv_obj(
                                                "progress",
                                                vec![
                                                    kv_int("min_val", 0),
                                                    kv_int("max_val", 50),
                                                    kv_obj(
                                                        "value",
                                                        vec![
                                                            kv_str("operation", "statvalue"),
                                                            kv_str("operand1", "STAT_GEMS"),
                                                        ],
                                                    ),
                                                ],
                                            ),
                                        ],
                                    ),
                                    kv_obj(
                                        "1",
                                        vec![
                                            kv_str("name", "ACH_SECRET"),
                                            kv_obj(
                                                "display",
                                                vec![
                                                    kv_obj(
                                                        "name",
                                                        vec![kv_str("english", "Hidden Ending")],
                                                    ),
                                                    kv_obj(
                                                        "desc",
                                                        vec![kv_str("english", "True ending")],
                                                    ),
                                                    kv_int("hidden", 1),
                                                ],
                                            ),
                                        ],
                                    ),
                                    kv_obj(
                                        "2",
                                        vec![
                                            kv_str("name", "ACH_PROTECTED"),
                                            kv_int("permission", 2),
                                            kv_obj(
                                                "display",
                                                vec![
                                                    kv_obj(
                                                        "name",
                                                        vec![kv_str("english", "Server Only")],
                                                    ),
                                                    kv_obj(
                                                        "desc",
                                                        vec![kv_str("english", "Granted by server")],
                                                    ),
                                                    kv_int("hidden", 0),
                                                ],
                                            ),
                                        ],
                                    ),
                                ],
                            ),
                        ],
                    ),
                ],
            )],
        )];
        serialize_kv1_tree(&tree)
    }

    fn write_tool_marker(steam: &Path, app_id: u32) {
        let dir = steam.join("config").join("stplug-in");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{}.lua", app_id)), "-- tool game").unwrap();
    }

    fn write_installed_official_manifest(steam: &Path, app_id: u32) {
        let dir = steam.join("steamapps");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("appmanifest_{}.acf", app_id)),
            format!("\"AppState\"\n{{\n\t\"appid\"\t\t\"{}\"\n\t\"name\"\t\t\"Official Test\"\n}}\n", app_id),
        )
        .unwrap();
    }

    // S-15: classify_game_origin distinguishes Tools, Official, and rejects Valve system IDs
    #[test]
    fn test_classify_game_origin_tools_official_and_valve_system_ids() {
        let (root, steam, vault) = make_temp_env("s15");

        // 1. stplug-in lua -> Tools (false)
        write_tool_marker(&steam, 232090);
        assert_eq!(classify_game_origin(&steam, &vault, 12345, 232090), Ok(false));

        // 2. AppList -> Tools (false)
        let applist = steam.join("AppList");
        fs::create_dir_all(&applist).unwrap();
        fs::write(applist.join("0.txt"), "3010850\n").unwrap();
        assert_eq!(classify_game_origin(&steam, &vault, 12345, 3010850), Ok(false));

        // 3. Vault-only (not installed official) -> Tools (false)
        let vault_app = vault.join("12345").join("555001");
        fs::create_dir_all(&vault_app).unwrap();
        fs::write(vault_app.join("stats.json"), "{}").unwrap();
        assert_eq!(classify_game_origin(&steam, &vault, 12345, 555001), Ok(false));

        // 4. Installed official game -> Official (true)
        write_installed_official_manifest(&steam, 730);
        assert_eq!(classify_game_origin(&steam, &vault, 12345, 730), Ok(true));

        // 5. Valve system AppIDs -> Err (localized in both pt-BR and en-US per R10)
        for sys_id in [0u32, 7, 760, 241100, 241300] {
            assert!(
                classify_game_origin(&steam, &vault, 12345, sys_id).is_err(),
                "System AppID {} must be rejected",
                sys_id
            );
        }
        let err_pt = classify_game_origin_localized(&steam, &vault, 12345, 760, true).unwrap_err();
        let err_en = classify_game_origin_localized(&steam, &vault, 12345, 760, false).unwrap_err();
        assert!(err_pt.contains("não pode ser gerenciado"));
        assert!(err_en.contains("cannot be managed"));
        assert!(cloud_upload_error_message(true).contains("Falha ao enviar"));
        assert!(cloud_upload_error_message(false).contains("Failed to upload"));

        let _ = fs::remove_dir_all(&root);
    }

    // S-16: Official game offline is blocked and never touches .bin, Vault, or Google Drive
    #[test]
    fn test_official_game_offline_blocked_and_never_touches_vault_or_drive() {
        let (root, steam, vault) = make_temp_env("s16");
        let app_id = 730u32;
        write_installed_official_manifest(&steam, app_id);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", app_id)),
            build_schema_with_progress_hidden_protected(app_id),
        )
        .unwrap();

        let drive_calls = Arc::new(AtomicUsize::new(0));
        let drive_calls_clone = drive_calls.clone();

        let res = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::from([("ACH_OPEN".to_string(), true)]),
            &HashMap::new(),
            None,
            true,
            &steam,
            &vault,
            Some("en-US"),
            false, // Steam closed
            None,
            |_sp, _req| panic!("live runner must not be called when Steam is closed"),
            move |_acct, _aid, _data, _bytes| {
                drive_calls_clone.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            },
        );

        assert!(!res.ok);
        assert_eq!(res.outcome, "OfficialOfflineBlocked");
        assert_eq!(res.mode_used, "none");
        assert!(res.is_official);
        assert!(!res.vault_synced);
        assert_eq!(res.cloud_sync_status, "skipped_official");
        assert_eq!(drive_calls.load(Ordering::SeqCst), 0);
        assert!(!user_game_stats_bin_path(&steam, 12345, app_id).exists());
        assert!(!vault.join("12345").join(app_id.to_string()).join("stats.json").exists());

        let _ = fs::remove_dir_all(&root);
    }

    // S-17: Load achievements populates progress current_value, hidden, and protected metadata
    #[test]
    fn test_load_achievements_populates_progress_hidden_and_protected() {
        let (root, steam, vault) = make_temp_env("s17");
        let app_id = 232090u32;
        write_tool_marker(&steam, app_id);
        let schema_bytes = build_schema_with_progress_hidden_protected(app_id);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", app_id)),
            &schema_bytes,
        )
        .unwrap();

        let schema = parse_user_game_stats_schema(&schema_bytes, "brazilian").unwrap();
        let user_bin = apply_changes_to_user_game_stats_bin(
            None,
            &schema,
            &HashMap::from([("ACH_SECRET".to_string(), true)]),
            &HashMap::from([("STAT_GEMS".to_string(), 27.0)]),
            1750000123,
        )
        .unwrap();
        fs::write(user_game_stats_bin_path(&steam, 12345, app_id), user_bin).unwrap();

        let dto = load_game_achievements_manager_with_runner(
            app_id,
            &steam,
            &vault,
            Some("pt-BR"),
            false,
            None,
            false,
            |_sp, _req| panic!("live runner not called offline"),
        );

        assert_eq!(dto.schema_status, "ok");
        assert_eq!(dto.data_source, "offline_bkv");
        assert!(!dto.is_official);
        assert_eq!(dto.total, 3);
        assert_eq!(dto.unlocked, 1);

        let open = dto.achievements.iter().find(|a| a.name == "ACH_OPEN").unwrap();
        assert_eq!(open.display_name, "Colecionador");
        assert!(!open.hidden);
        assert!(!open.protected);
        let prog = open.progress.as_ref().expect("progress expected");
        assert_eq!(prog.stat_name, "STAT_GEMS");
        assert_eq!(prog.min, 0.0);
        assert_eq!(prog.max, 50.0);
        assert_eq!(prog.current_value, 27.0);

        let secret = dto.achievements.iter().find(|a| a.name == "ACH_SECRET").unwrap();
        assert!(secret.hidden);
        assert!(secret.unlocked);
        assert_eq!(secret.unlock_time, Some(1750000123));

        let prot = dto.achievements.iter().find(|a| a.name == "ACH_PROTECTED").unwrap();
        assert!(prot.protected);
        assert_eq!(prot.permission, 2);

        let _ = fs::remove_dir_all(&root);
    }

    // S-18: Missing schema auto-fetches live without API key, offline guidance when closed, empty schema => no_achievements
    #[test]
    fn test_load_achievements_missing_schema_live_auto_fetch_and_offline_guidance() {
        let (root, steam, vault) = make_temp_env("s18");
        let app_id = 440100u32;
        write_tool_marker(&steam, app_id);

        // 1. Steam closed + no schema -> missing_steam_closed
        let dto_closed = load_game_achievements_manager_with_runner(
            app_id,
            &steam,
            &vault,
            Some("pt-BR"),
            false,
            None,
            false,
            |_sp, _req| panic!("should not invoke live when Steam closed"),
        );
        assert_eq!(dto_closed.schema_status, "missing_steam_closed");
        assert!(dto_closed.error.is_some());

        // 2. Steam open + no schema -> invokes live fetch_only which downloads schema to disk
        let schema_bytes = build_schema_with_progress_hidden_protected(app_id);
        let dto_live = load_game_achievements_manager_with_runner(
            app_id,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            false,
            |sp, req| {
                assert!(req.fetch_only);
                let p = sp
                    .join("appcache")
                    .join("stats")
                    .join(format!("UserGameStatsSchema_{}.bin", req.app_id));
                fs::write(&p, &schema_bytes).unwrap();
                StatsHelperResponse {
                    ok: true,
                    outcome: "Fetched".to_string(),
                    steam_id64: 76561198000012345,
                    store_result: 1,
                    achievements: HashMap::from([(
                        "ACH_OPEN".to_string(),
                        HelperAchievementState {
                            unlocked: true,
                            unlock_time: 1750000500,
                            ..Default::default()
                        },
                    )]),
                    stats: HashMap::from([("STAT_GEMS".to_string(), 50.0)]),
                    rejected_achievements: Vec::new(),
                    rejected_stats: Vec::new(),
                    error: None,
                }
            },
        );
        assert_eq!(dto_live.schema_status, "ok");
        assert_eq!(dto_live.data_source, "live");
        assert_eq!(dto_live.total, 3);
        assert_eq!(dto_live.unlocked, 1);

        // 3. Schema with 0 achievements -> no_achievements
        let empty_app = 440101u32;
        write_tool_marker(&steam, empty_app);
        let empty_schema = serialize_kv1_tree(&[kv_obj(
            &empty_app.to_string(),
            vec![kv_obj("stats", vec![])],
        )]);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", empty_app)),
            empty_schema,
        )
        .unwrap();
        let dto_empty = load_game_achievements_manager_with_runner(
            empty_app,
            &steam,
            &vault,
            Some("en-US"),
            false,
            None,
            false,
            |_sp, _req| panic!("not called"),
        );
        assert_eq!(dto_empty.schema_status, "no_achievements");
        assert_eq!(dto_empty.total, 0);

        let _ = fs::remove_dir_all(&root);
    }

    // S-19: Official game requires confirmation and blocks protected achievements in backend
    #[test]
    fn test_official_game_requires_confirmation_and_blocks_protected_achievements() {
        let (root, steam, vault) = make_temp_env("s19");
        let app_id = 730u32;
        write_installed_official_manifest(&steam, app_id);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", app_id)),
            build_schema_with_progress_hidden_protected(app_id),
        )
        .unwrap();

        // 1. Without official_confirmed -> OfficialConfirmationRequired
        let r1 = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::from([("ACH_OPEN".to_string(), true)]),
            &HashMap::new(),
            None,
            false,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            |_sp, _req| panic!("must not invoke live runner before confirmation"),
            |_a, _b, _c, _d| panic!("must never sync official game"),
        );
        assert!(!r1.ok);
        assert_eq!(r1.outcome, "OfficialConfirmationRequired");

        // 2. Confirmed + protected achievement only -> blocked in backend without calling helper
        let r2 = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::from([("ACH_PROTECTED".to_string(), true)]),
            &HashMap::new(),
            None,
            true,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            |_sp, _req| panic!("protected-only official request must be blocked before helper"),
            |_a, _b, _c, _d| panic!("must never sync official game"),
        );
        assert!(!r2.ok);
        assert_eq!(r2.rejected_achievements, vec!["ACH_PROTECTED".to_string()]);

        // 3. Confirmed + mixed (ACH_OPEN + ACH_PROTECTED) -> only ACH_OPEN sent to helper
        let r3 = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::from([
                ("ACH_OPEN".to_string(), true),
                ("ACH_PROTECTED".to_string(), true),
            ]),
            &HashMap::new(),
            None,
            true,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            |_sp, req| {
                assert!(req.achievements.contains_key("ACH_OPEN"));
                assert!(
                    !req.achievements.contains_key("ACH_PROTECTED"),
                    "Protected achievement must be stripped before calling Steam for official game"
                );
                StatsHelperResponse {
                    ok: true,
                    outcome: "SavedLive".to_string(),
                    steam_id64: 76561198000012345,
                    store_result: 1,
                    achievements: HashMap::from([(
                        "ACH_OPEN".to_string(),
                        HelperAchievementState {
                            unlocked: true,
                            unlock_time: 1750000888,
                            ..Default::default()
                        },
                    )]),
                    stats: HashMap::new(),
                    rejected_achievements: Vec::new(),
                    rejected_stats: Vec::new(),
                    error: None,
                }
            },
            |_a, _b, _c, _d| panic!("must never sync official game to cloud"),
        );
        assert!(r3.ok);
        assert_eq!(r3.outcome, "SavedLive");
        assert_eq!(r3.cloud_sync_status, "skipped_official");
        assert!(!r3.vault_synced);

        let _ = fs::remove_dir_all(&root);
    }

    // S-20: Live mode never modifies local UserGameStats_*.bin and handles LivePartialReject accurately
    #[test]
    fn test_live_mode_never_modifies_local_bin_and_handles_partial_reject() {
        let (root, steam, vault) = make_temp_env("s20");
        let app_id = 232090u32;
        write_tool_marker(&steam, app_id);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", app_id)),
            build_schema_with_progress_hidden_protected(app_id),
        )
        .unwrap();

        let bin_path = user_game_stats_bin_path(&steam, 12345, app_id);
        let original_bin = b"UNTOUCHED_LOCAL_STEAM_BIN_BYTES";
        fs::write(&bin_path, original_bin).unwrap();

        let res = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::from([
                ("ACH_OPEN".to_string(), true),
                ("ACH_PROTECTED".to_string(), true),
            ]),
            &HashMap::new(),
            None,
            false,
            &steam,
            &vault,
            Some("pt-BR"),
            true, // Steam open -> Live Mode
            Some(app_id),
            |_sp, _req| StatsHelperResponse {
                ok: true,
                outcome: "LivePartialReject".to_string(),
                steam_id64: 76561198000012345,
                store_result: 1,
                achievements: HashMap::from([
                    (
                        "ACH_OPEN".to_string(),
                        HelperAchievementState {
                            unlocked: true,
                            unlock_time: 1750000900,
                            ..Default::default()
                        },
                    ),
                    (
                        "ACH_PROTECTED".to_string(),
                        HelperAchievementState {
                            unlocked: false,
                            unlock_time: 0,
                            ..Default::default()
                        },
                    ),
                ]),
                stats: HashMap::new(),
                rejected_achievements: vec!["ACH_PROTECTED".to_string()],
                rejected_stats: Vec::new(),
                error: None,
            },
            |_acct, _aid, data, _bytes| Ok(Some(data.clone())),
        );

        assert!(res.ok);
        assert_eq!(res.outcome, "LivePartialReject");
        assert_eq!(res.mode_used, "live");
        assert!(res.is_game_running);
        assert_eq!(res.applied_count, 1);
        assert_eq!(res.rejected_achievements, vec!["ACH_PROTECTED".to_string()]);
        assert!(res.vault_synced);
        assert_eq!(res.cloud_sync_status, "synced");

        // Local UserGameStats_*.bin MUST remain byte-for-byte untouched in Live mode (AC-10)
        assert_eq!(fs::read(&bin_path).unwrap(), original_bin);

        // Vault stats.json must record only the confirmed achievement (ACH_OPEN)
        let vault_stats: GameStatsData = serde_json::from_slice(
            &fs::read(vault.join("12345").join(app_id.to_string()).join("stats.json")).unwrap(),
        )
        .unwrap();
        let rec_open = vault_stats.achievements.iter().find(|a| a.id == "ACH_OPEN").unwrap();
        assert!(rec_open.unlocked);
        assert!(rec_open.manual_override);
        assert!(
            !vault_stats.achievements.iter().any(|a| a.id == "ACH_PROTECTED" && a.unlocked),
            "rejected protected achievement must not be marked unlocked in Vault"
        );

        let _ = fs::remove_dir_all(&root);
    }

    // S-21: Offline Tools writes .bak, persists authoritative manual lock, and handles Drive success & failure
    #[test]
    fn test_offline_tools_writes_bak_syncs_authoritative_lock_and_handles_drive_failure() {
        let (root, steam, vault) = make_temp_env("s21");
        let app_id = 232090u32;
        write_tool_marker(&steam, app_id);
        let schema_bytes = build_schema_with_progress_hidden_protected(app_id);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", app_id)),
            &schema_bytes,
        )
        .unwrap();

        let schema = parse_user_game_stats_schema(&schema_bytes, "english").unwrap();
        // Start with ACH_SECRET unlocked and ACH_OPEN locked
        let initial_bin = apply_changes_to_user_game_stats_bin(
            None,
            &schema,
            &HashMap::from([("ACH_SECRET".to_string(), true)]),
            &HashMap::new(),
            1700000000,
        )
        .unwrap();
        let bin_path = user_game_stats_bin_path(&steam, 12345, app_id);
        fs::write(&bin_path, &initial_bin).unwrap();

        // Scenario A: Google Drive sync succeeds
        let res_ok = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::from([
                ("ACH_SECRET".to_string(), false), // manual lock!
                ("ACH_OPEN".to_string(), true),
            ]),
            &HashMap::new(),
            None,
            false,
            &steam,
            &vault,
            Some("en-US"),
            false, // Steam closed -> Offline Mode
            None,
            |_sp, _req| panic!("live runner not called offline"),
            |_acct, _aid, data, _bytes| Ok(Some(data.clone())),
        );

        assert!(res_ok.ok);
        assert_eq!(res_ok.outcome, "SavedToFile");
        assert_eq!(res_ok.mode_used, "offline");
        assert_eq!(res_ok.applied_count, 2);
        assert!(res_ok.vault_synced);
        assert_eq!(res_ok.cloud_sync_status, "synced");

        // .bak file must contain previous BKV bytes
        let bak_path = PathBuf::from(format!("{}.bak", bin_path.display()));
        assert_eq!(fs::read(&bak_path).unwrap(), initial_bin);

        // Updated .bin must have ACH_OPEN unlocked and ACH_SECRET locked
        let updated_state = read_user_game_stats_bin(&fs::read(&bin_path).unwrap(), &schema).unwrap();
        assert!(updated_state.achievements["ACH_OPEN"].0);
        assert!(!updated_state.achievements["ACH_SECRET"].0);

        // Vault stats.json must hold authoritative manual lock that resists older cloud merge (AC-13)
        let vault_stats_path = vault.join("12345").join(app_id.to_string()).join("stats.json");
        let mut vault_stats: GameStatsData =
            serde_json::from_slice(&fs::read(&vault_stats_path).unwrap()).unwrap();
        let old_cloud = GameStatsData {
            app_id,
            account_id: 12345,
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_SECRET".into(),
                stat_id: 80,
                bit: 1,
                unlocked: true,
                unlock_time: 1700000000,
                ..Default::default()
            }],
            ..Default::default()
        };
        vault_stats.merge_with(&old_cloud);
        let secret_after = vault_stats
            .achievements
            .iter()
            .find(|a| a.id == "ACH_SECRET")
            .unwrap();
        assert!(!secret_after.unlocked, "manual lock must survive older cloud merge");
        assert!(secret_after.manual_override);

        // Scenario B: Google Drive upload fails -> local & Vault stay ok=true, cloud_sync_status="failed" (AC-14)
        let res_fail_drive = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::from([("ACH_OPEN".to_string(), false)]),
            &HashMap::new(),
            None,
            false,
            &steam,
            &vault,
            Some("en-US"),
            false,
            None,
            |_sp, _req| panic!("not called"),
            |_acct, _aid, _data, _bytes| Err("Network offline".to_string()),
        );
        assert!(res_fail_drive.ok);
        assert_eq!(res_fail_drive.outcome, "SavedToFile");
        assert!(res_fail_drive.vault_synced);
        assert_eq!(res_fail_drive.cloud_sync_status, "failed");
        assert_eq!(
            res_fail_drive.cloud_sync_error.as_deref(),
            Some("Network offline")
        );

        let _ = fs::remove_dir_all(&root);
    }

    // Bug 1 regression: async schema write polling, direct Live fallback without .bin, and clear Steam refusal message
    #[test]
    fn test_live_schema_async_poll_direct_live_fallback_and_refusal_message() {
        let (root, steam, vault) = make_temp_env("bug1_live_fallback");

        // 1. Async schema write race condition: .bin appears shortly after helper returns -> polling catches it
        let poll_app = 35140u32;
        write_installed_official_manifest(&steam, poll_app);
        let schema_bytes = build_schema_with_progress_hidden_protected(poll_app);
        let steam_for_writer = steam.clone();
        let dto_polled = load_game_achievements_manager_with_runner_and_poll(
            poll_app,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            false,
            500,
            20,
            move |_sp, req| {
                if req.read_achievements.is_empty() {
                    let target = steam_for_writer
                        .join("appcache")
                        .join("stats")
                        .join(format!("UserGameStatsSchema_{}.bin", req.app_id));
                    let bytes_clone = schema_bytes.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(45));
                        let _ = fs::write(&target, &bytes_clone);
                    });
                }
                StatsHelperResponse {
                    ok: true,
                    outcome: "Fetched".to_string(),
                    steam_id64: 76561198000012345,
                    store_result: 1,
                    achievements: HashMap::from([(
                        "ACH_OPEN".to_string(),
                        HelperAchievementState {
                            unlocked: true,
                            unlock_time: 1750000600,
                            display_name: "Collector".to_string(),
                            description: "Find 50 gems".to_string(),
                            hidden: false,
                        },
                    )]),
                    stats: HashMap::from([("STAT_GEMS".to_string(), 30.0)]),
                    rejected_achievements: Vec::new(),
                    rejected_stats: Vec::new(),
                    error: None,
                }
            },
        );
        assert_eq!(dto_polled.schema_status, "ok");
        assert_eq!(dto_polled.data_source, "live");
        assert_eq!(dto_polled.total, 3);

        // 2. Direct Live fallback when .bin never appears on disk, using GetAchievementDisplayAttribute fields
        let direct_app = 431960u32;
        write_installed_official_manifest(&steam, direct_app);
        let dto_direct = load_game_achievements_manager_with_runner_and_poll(
            direct_app,
            &steam,
            &vault,
            Some("pt-BR"),
            true,
            None,
            false,
            0,
            0,
            |_sp, _req| StatsHelperResponse {
                ok: true,
                outcome: "Fetched".to_string(),
                steam_id64: 76561198000012345,
                store_result: 1,
                achievements: HashMap::from([
                    (
                        "ACH_LIVE_1".to_string(),
                        HelperAchievementState {
                            unlocked: true,
                            unlock_time: 1750000700,
                            display_name: "Live Display Name".to_string(),
                            description: "Fetched straight from Steam".to_string(),
                            hidden: false,
                        },
                    ),
                    (
                        "ACH_LIVE_HIDDEN".to_string(),
                        HelperAchievementState {
                            unlocked: false,
                            unlock_time: 0,
                            display_name: String::new(), // fallback to api_name
                            description: "Secret live desc".to_string(),
                            hidden: true,
                        },
                    ),
                ]),
                stats: HashMap::new(),
                rejected_achievements: Vec::new(),
                rejected_stats: Vec::new(),
                error: None,
            },
        );
        assert_eq!(dto_direct.schema_status, "ok");
        assert_eq!(dto_direct.data_source, "live");
        assert_eq!(dto_direct.total, 2);
        assert_eq!(dto_direct.unlocked, 1);
        let live1 = dto_direct.achievements.iter().find(|a| a.name == "ACH_LIVE_1").unwrap();
        assert_eq!(live1.display_name, "Live Display Name");
        assert_eq!(live1.description, "Fetched straight from Steam");
        assert!(!live1.hidden);
        let live_hidden = dto_direct
            .achievements
            .iter()
            .find(|a| a.name == "ACH_LIVE_HIDDEN")
            .unwrap();
        assert_eq!(live_hidden.display_name, "ACH_LIVE_HIDDEN");
        assert!(live_hidden.hidden);

        // 3. Steam refusal message (ConnectToGlobalUser / EResult) in pt-BR and en-US
        let refused_app = 2420110u32;
        let dto_refused_pt = load_game_achievements_manager_with_runner_and_poll(
            refused_app,
            &steam,
            &vault,
            Some("pt-BR"),
            true,
            None,
            false,
            0,
            0,
            |_sp, _req| {
                StatsHelperResponse::failed(
                    "ISteamClient018::ConnectToGlobalUser failed (is Steam running and logged in?)",
                )
            },
        );
        assert_eq!(dto_refused_pt.schema_status, "error");
        let err_pt = dto_refused_pt.error.as_deref().unwrap_or("");
        assert!(
            err_pt.contains("recusou abrir o AppID 2420110") && err_pt.contains("não está instalado"),
            "unexpected PT refusal message: {}",
            err_pt
        );

        let dto_refused_en = load_game_achievements_manager_with_runner_and_poll(
            refused_app,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            false,
            0,
            0,
            |_sp, _req| StatsHelperResponse {
                ok: false,
                outcome: "Failed".to_string(),
                steam_id64: 76561198000012345,
                store_result: 2,
                achievements: HashMap::new(),
                stats: HashMap::new(),
                rejected_achievements: Vec::new(),
                rejected_stats: Vec::new(),
                error: Some("UserStatsReceived_t failed with EResult=2".to_string()),
            },
        );
        assert_eq!(dto_refused_en.schema_status, "error");
        let err_en = dto_refused_en.error.as_deref().unwrap_or("");
        assert!(
            err_en.contains("refused to open AppID 2420110") && err_en.contains("not installed"),
            "unexpected EN refusal message: {}",
            err_en
        );

        let _ = fs::remove_dir_all(&root);
    }

    fn kv_flt(name: &str, val: f32) -> KvNode {
        KvNode {
            name: name.to_string(),
            value: KvValue::Float32(val),
        }
    }

    fn build_rich_stats_schema(app_id: u32, include_achievements: bool) -> Vec<u8> {
        let mut stats_nodes = vec![
            kv_obj(
                "1",
                vec![
                    kv_str("type", "INT"),
                    kv_str("name", "STAT_GEMS"),
                    kv_int("min", 0),
                    kv_int("max", 100),
                    kv_int("default", 0),
                    kv_int("incrementonly", 1),
                    kv_obj(
                        "display",
                        vec![kv_obj(
                            "name",
                            vec![
                                kv_str("english", "Gems Collected"),
                                kv_str("brazilian", "Gemas Coletadas"),
                            ],
                        )],
                    ),
                ],
            ),
            kv_obj(
                "2",
                vec![
                    kv_str("type", "FLOAT"),
                    kv_str("name", "STAT_DISTANCE"),
                    kv_flt("min", 0.0),
                    kv_flt("max", 500.0),
                    kv_flt("default", 2.5),
                    kv_int("permission", 2),
                    kv_obj(
                        "display",
                        vec![kv_obj(
                            "name",
                            vec![
                                kv_str("english", "Distance Traveled"),
                                kv_str("brazilian", "Distância Percorrida"),
                            ],
                        )],
                    ),
                ],
            ),
            kv_obj(
                "3",
                vec![
                    kv_str("type", "AVGRATE"),
                    kv_str("name", "STAT_SCORE_RATE"),
                    kv_flt("min", 0.0),
                    kv_flt("max", 1000.0),
                    kv_flt("default", 0.0),
                ],
            ),
        ];

        if include_achievements {
            stats_nodes.push(kv_obj(
                "80",
                vec![
                    kv_str("type", "ACHIEVEMENTS"),
                    kv_obj(
                        "bits",
                        vec![
                            kv_obj(
                                "0",
                                vec![
                                    kv_str("name", "ACH_GEMS_50"),
                                    kv_obj(
                                        "display",
                                        vec![
                                            kv_obj(
                                                "name",
                                                vec![
                                                    kv_str("english", "Gem Hunter"),
                                                    kv_str("brazilian", "Caçador de Gemas"),
                                                ],
                                            ),
                                            kv_obj(
                                                "desc",
                                                vec![kv_str("english", "Collect 50 gems")],
                                            ),
                                            kv_int("hidden", 0),
                                        ],
                                    ),
                                    kv_obj(
                                        "progress",
                                        vec![
                                            kv_int("min_val", 0),
                                            kv_int("max_val", 50),
                                            kv_obj(
                                                "value",
                                                vec![
                                                    kv_str("operation", "statvalue"),
                                                    kv_str("operand1", "STAT_GEMS"),
                                                ],
                                            ),
                                        ],
                                    ),
                                ],
                            ),
                            kv_obj(
                                "1",
                                vec![
                                    kv_str("name", "ACH_FINISHER"),
                                    kv_obj(
                                        "display",
                                        vec![
                                            kv_obj(
                                                "name",
                                                vec![kv_str("english", "Finisher")],
                                            ),
                                            kv_obj(
                                                "desc",
                                                vec![kv_str("english", "Finish the game")],
                                            ),
                                            kv_int("hidden", 0),
                                        ],
                                    ),
                                ],
                            ),
                        ],
                    ),
                ],
            ));
        }

        serialize_kv1_tree(&[kv_obj(
            &app_id.to_string(),
            vec![kv_obj("stats", stats_nodes)],
        )])
    }

    // E2-S9: Official guards for stats (confirmation, offline block, protected block, overflow/bounds validation)
    #[test]
    fn test_apply_stats_official_guards_confirmation_offline_and_protected() {
        let (root, steam, vault) = make_temp_env("e2s9_official_stats");
        let app_id = 730u32;
        write_installed_official_manifest(&steam, app_id);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", app_id)),
            build_rich_stats_schema(app_id, true),
        )
        .unwrap();

        // 1. Official without confirmation -> OfficialConfirmationRequired
        let r1 = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::new(),
            &HashMap::from([("STAT_GEMS".to_string(), 25.0)]),
            None,
            false,
            &steam,
            &vault,
            Some("pt-BR"),
            true,
            None,
            |_sp, _req| panic!("must not call live runner without confirmation"),
            |_a, _b, _c, _d| panic!("must never sync official game"),
        );
        assert!(!r1.ok);
        assert_eq!(r1.outcome, "OfficialConfirmationRequired");
        assert!(r1.message.contains("estatísticas"));

        // 2. Official offline -> OfficialOfflineBlocked without touching .bin/Vault/Drive
        let r2 = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::new(),
            &HashMap::from([("STAT_GEMS".to_string(), 25.0)]),
            None,
            true,
            &steam,
            &vault,
            Some("en-US"),
            false,
            None,
            |_sp, _req| panic!("must not call live runner offline"),
            |_a, _b, _c, _d| panic!("must never sync official game"),
        );
        assert!(!r2.ok);
        assert_eq!(r2.outcome, "OfficialOfflineBlocked");
        assert_eq!(r2.cloud_sync_status, "skipped_official");
        assert!(!r2.vault_synced);
        assert!(!user_game_stats_bin_path(&steam, 12345, app_id).exists());

        // 3. Official + protected stat + out-of-bounds + overflow -> all blocked before helper
        let r3 = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::new(),
            &HashMap::from([
                ("STAT_DISTANCE".to_string(), 10.0), // protected in Official
                ("STAT_GEMS".to_string(), 999.0),    // above max 100
                ("STAT_SCORE_RATE".to_string(), f64::INFINITY),
            ]),
            None,
            true,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            |_sp, _req| panic!("all invalid/protected stats must be rejected before helper"),
            |_a, _b, _c, _d| panic!("must never sync official game"),
        );
        assert!(!r3.ok);
        assert_eq!(
            r3.rejected_stats,
            vec![
                "STAT_DISTANCE".to_string(),
                "STAT_GEMS".to_string(),
                "STAT_SCORE_RATE".to_string()
            ]
        );

        let _ = fs::remove_dir_all(&root);
    }

    // E2-S10: Stats-only game (0 achievements, 3 stats) returns schema_status == "ok" and full stat metadata
    #[test]
    fn test_load_manager_supports_stats_only_game_without_achievements() {
        let (root, steam, vault) = make_temp_env("e2s10_stats_only");
        let app_id = 440200u32;
        write_tool_marker(&steam, app_id);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", app_id)),
            build_rich_stats_schema(app_id, false),
        )
        .unwrap();

        let dto = load_game_achievements_manager_with_runner(
            app_id,
            &steam,
            &vault,
            Some("pt-BR"),
            false,
            None,
            false,
            |_sp, _req| panic!("live runner not called offline"),
        );

        assert_eq!(dto.schema_status, "ok");
        assert_eq!(dto.total, 0);
        assert!(dto.achievements.is_empty());
        assert_eq!(dto.stats.len(), 3);

        let gems = dto.stats.iter().find(|s| s.api_name == "STAT_GEMS").unwrap();
        assert_eq!(gems.display_name, "Gemas Coletadas");
        assert_eq!(gems.stat_type, StatValueType::Integer);
        assert_eq!(gems.min_val, Some(0.0));
        assert_eq!(gems.max_val, Some(100.0));
        assert_eq!(gems.default_val, 0.0);
        assert!(gems.increment_only);
        assert!(!gems.protected);

        let dist = dto.stats.iter().find(|s| s.api_name == "STAT_DISTANCE").unwrap();
        assert_eq!(dist.stat_type, StatValueType::Float);
        assert_eq!(dist.default_val, 2.5);
        assert!(dist.protected);

        let rate = dto.stats.iter().find(|s| s.api_name == "STAT_SCORE_RATE").unwrap();
        assert_eq!(rate.stat_type, StatValueType::AverageRate);

        let _ = fs::remove_dir_all(&root);
    }

    // E2-S11: Live stat editing updates achievement progress, never touches local .bin, and handles LivePartialReject
    #[test]
    fn test_apply_stats_live_updates_progress_and_handles_partial_reject() {
        let (root, steam, vault) = make_temp_env("e2s11_live_stats");
        let app_id = 232090u32;
        write_tool_marker(&steam, app_id);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", app_id)),
            build_rich_stats_schema(app_id, true),
        )
        .unwrap();

        let bin_path = user_game_stats_bin_path(&steam, 12345, app_id);
        let untouched_bin = b"UNTOUCHED_LIVE_BIN";
        fs::write(&bin_path, untouched_bin).unwrap();

        let res = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::new(),
            &HashMap::from([
                ("STAT_GEMS".to_string(), 50.0),
                ("STAT_DISTANCE".to_string(), 120.5),
                ("STAT_SCORE_RATE".to_string(), 44.25),
            ]),
            None,
            true,
            &steam,
            &vault,
            Some("pt-BR"),
            true,         // Steam open -> Live
            Some(app_id), // Target game running
            |_sp, req| {
                assert_eq!(req.stats.get("STAT_GEMS"), Some(&50.0));
                assert_eq!(req.stat_types.get("STAT_SCORE_RATE").map(|s| s.as_str()), Some("average_rate"));
                StatsHelperResponse {
                    ok: true,
                    outcome: "LivePartialReject".to_string(),
                    steam_id64: 76561198000012345,
                    store_result: 1,
                    achievements: HashMap::from([(
                        "ACH_GEMS_50".to_string(),
                        HelperAchievementState {
                            unlocked: false,
                            unlock_time: 0,
                            ..Default::default()
                        },
                    )]),
                    stats: HashMap::from([
                        ("STAT_GEMS".to_string(), 50.0),
                        ("STAT_DISTANCE".to_string(), 2.5), // protected stat refused by Steam
                        ("STAT_SCORE_RATE".to_string(), 41.0),
                    ]),
                    rejected_achievements: Vec::new(),
                    rejected_stats: vec!["STAT_DISTANCE".to_string()],
                    error: None,
                }
            },
            |_acct, _aid, data, _bytes| Ok(Some(data.clone())),
        );

        assert!(res.ok);
        assert_eq!(res.outcome, "LivePartialReject");
        assert_eq!(res.mode_used, "live");
        assert!(res.is_game_running);
        assert_eq!(res.applied_count, 2);
        assert_eq!(res.rejected_stats, vec!["STAT_DISTANCE".to_string()]);
        assert_eq!(fs::read(&bin_path).unwrap(), untouched_bin);

        // Updated stats & achievement progress reflect live readback
        let gems_stat = res.updated_stats.iter().find(|s| s.api_name == "STAT_GEMS").unwrap();
        assert_eq!(gems_stat.current_value, 50.0);
        let rate_stat = res.updated_stats.iter().find(|s| s.api_name == "STAT_SCORE_RATE").unwrap();
        assert_eq!(rate_stat.current_value, 41.0);
        let ach = res.updated_achievements.iter().find(|a| a.name == "ACH_GEMS_50").unwrap();
        assert_eq!(ach.progress.as_ref().unwrap().current_value, 50.0);

        let _ = fs::remove_dir_all(&root);
    }

    // E2-S12: Offline ResetAllStats (achievements_too = false) in Tools creates .bak, resets stats, keeps achievements & librarycache intact
    #[test]
    fn test_reset_all_stats_offline_tools_stats_only_preserves_achievements() {
        let (root, steam, vault) = make_temp_env("e2s12_reset_stats_only");
        let app_id = 232090u32;
        write_tool_marker(&steam, app_id);
        let schema_bytes = build_rich_stats_schema(app_id, true);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", app_id)),
            &schema_bytes,
        )
        .unwrap();

        let schema = parse_user_game_stats_schema(&schema_bytes, "english").unwrap();
        let initial_bin = apply_changes_to_user_game_stats_bin(
            None,
            &schema,
            &HashMap::from([("ACH_FINISHER".to_string(), true)]),
            &HashMap::from([
                ("STAT_GEMS".to_string(), 80.0),
                ("STAT_DISTANCE".to_string(), 200.0),
            ]),
            1700000500,
        )
        .unwrap();
        let bin_path = user_game_stats_bin_path(&steam, 12345, app_id);
        fs::write(&bin_path, &initial_bin).unwrap();

        let lc_path = librarycache_json_path(&steam, 12345, app_id);
        fs::create_dir_all(lc_path.parent().unwrap()).unwrap();
        let initial_lc = r#"[["achievements",{"data":{"vecHighlight":[{"strID":"ACH_FINISHER","bAchieved":true,"rtUnlocked":1700000500}],"vecAchievedHidden":[],"vecUnachieved":[],"nAchieved":1}}]]"#;
        fs::write(&lc_path, initial_lc).unwrap();

        let res = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::new(),
            &HashMap::new(),
            Some(false),
            true,
            &steam,
            &vault,
            Some("en-US"),
            false,
            None,
            |_sp, _req| panic!("live runner must not run offline"),
            |_acct, _aid, data, _bytes| Ok(Some(data.clone())),
        );

        assert!(res.ok);
        assert_eq!(res.outcome, "SavedToFile");
        assert_eq!(res.mode_used, "offline");
        assert!(res.vault_synced);
        assert_eq!(res.cloud_sync_status, "synced");

        let bak_path = PathBuf::from(format!("{}.bak", bin_path.display()));
        assert_eq!(fs::read(&bak_path).unwrap(), initial_bin);

        // Stats back to schema defaults, achievement still unlocked
        assert_eq!(
            res.updated_stats.iter().find(|s| s.api_name == "STAT_GEMS").unwrap().current_value,
            0.0
        );
        assert!(
            (res.updated_stats.iter().find(|s| s.api_name == "STAT_DISTANCE").unwrap().current_value - 2.5).abs() < 1e-4
        );
        assert!(res.updated_achievements.iter().find(|a| a.name == "ACH_FINISHER").unwrap().unlocked);
        // librarycache untouched
        assert_eq!(fs::read_to_string(&lc_path).unwrap(), initial_lc);

        let _ = fs::remove_dir_all(&root);
    }

    // E2-S13: Offline ResetAllStats (achievements_too = true) in Tools resets stats, locks all achievements in BKV & librarycache
    #[test]
    fn test_reset_all_stats_offline_tools_with_achievements_clears_all() {
        let (root, steam, vault) = make_temp_env("e2s13_reset_all");
        let app_id = 232090u32;
        write_tool_marker(&steam, app_id);
        let schema_bytes = build_rich_stats_schema(app_id, true);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", app_id)),
            &schema_bytes,
        )
        .unwrap();

        let schema = parse_user_game_stats_schema(&schema_bytes, "english").unwrap();
        let initial_bin = apply_changes_to_user_game_stats_bin(
            None,
            &schema,
            &HashMap::from([
                ("ACH_GEMS_50".to_string(), true),
                ("ACH_FINISHER".to_string(), true),
            ]),
            &HashMap::from([("STAT_GEMS".to_string(), 90.0)]),
            1700000900,
        )
        .unwrap();
        let bin_path = user_game_stats_bin_path(&steam, 12345, app_id);
        fs::write(&bin_path, &initial_bin).unwrap();

        let lc_path = librarycache_json_path(&steam, 12345, app_id);
        fs::create_dir_all(lc_path.parent().unwrap()).unwrap();
        let initial_lc = r#"[["achievements",{"data":{"vecHighlight":[{"strID":"ACH_GEMS_50","bAchieved":true,"rtUnlocked":1700000900},{"strID":"ACH_FINISHER","bAchieved":true,"rtUnlocked":1700000900}],"vecAchievedHidden":[],"vecUnachieved":[],"nAchieved":2}}]]"#;
        fs::write(&lc_path, initial_lc).unwrap();

        let res = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::new(),
            &HashMap::new(),
            Some(true),
            true,
            &steam,
            &vault,
            Some("pt-BR"),
            false,
            None,
            |_sp, _req| panic!("live runner must not run offline"),
            |_acct, _aid, data, _bytes| Ok(Some(data.clone())),
        );

        assert!(res.ok);
        assert_eq!(res.outcome, "SavedToFile");
        assert!(res.vault_synced);

        let bak_path = PathBuf::from(format!("{}.bak", bin_path.display()));
        assert_eq!(fs::read(&bak_path).unwrap(), initial_bin);

        assert!(res.updated_achievements.iter().all(|a| !a.unlocked));
        assert_eq!(
            res.updated_stats.iter().find(|s| s.api_name == "STAT_GEMS").unwrap().current_value,
            0.0
        );

        let updated_lc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&lc_path).unwrap()).unwrap();
        assert_eq!(updated_lc[0][1]["data"]["nAchieved"].as_u64(), Some(0));

        let _ = fs::remove_dir_all(&root);
    }

    // E2-S14: Live ResetAllStats isolation for Official vs Tools games
    #[test]
    fn test_reset_all_stats_live_official_and_tools_isolation() {
        let (root, steam, vault) = make_temp_env("e2s14_reset_isolation");

        // 1. Official game
        let official_app = 730u32;
        write_installed_official_manifest(&steam, official_app);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", official_app)),
            build_rich_stats_schema(official_app, true),
        )
        .unwrap();

        // Official without confirmation -> OfficialConfirmationRequired
        let r_unconf = apply_game_stats_and_achievements_with_deps(
            official_app,
            &HashMap::new(),
            &HashMap::new(),
            Some(false),
            false,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            |_sp, _req| panic!("must not call live runner without confirmation"),
            |_a, _b, _c, _d| panic!("must never sync official game"),
        );
        assert_eq!(r_unconf.outcome, "OfficialConfirmationRequired");

        // Official offline -> OfficialOfflineBlocked
        let r_off = apply_game_stats_and_achievements_with_deps(
            official_app,
            &HashMap::new(),
            &HashMap::new(),
            Some(true),
            true,
            &steam,
            &vault,
            Some("en-US"),
            false,
            None,
            |_sp, _req| panic!("must not call live runner offline"),
            |_a, _b, _c, _d| panic!("must never sync official game"),
        );
        assert_eq!(r_off.outcome, "OfficialOfflineBlocked");

        // Official live confirmed -> succeeds, never touches .bin, Vault, or Drive
        let r_live_off = apply_game_stats_and_achievements_with_deps(
            official_app,
            &HashMap::new(),
            &HashMap::new(),
            Some(false),
            true,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            |_sp, req| {
                assert_eq!(req.reset_all_stats, Some(false));
                StatsHelperResponse {
                    ok: true,
                    outcome: "SavedLive".to_string(),
                    steam_id64: 76561198000012345,
                    store_result: 1,
                    achievements: HashMap::new(),
                    stats: HashMap::from([("STAT_GEMS".to_string(), 0.0)]),
                    rejected_achievements: Vec::new(),
                    rejected_stats: Vec::new(),
                    error: None,
                }
            },
            |_a, _b, _c, _d| panic!("must never sync official game to drive"),
        );
        assert!(r_live_off.ok);
        assert_eq!(r_live_off.outcome, "SavedLive");
        assert!(!r_live_off.vault_synced);
        assert_eq!(r_live_off.cloud_sync_status, "skipped_official");
        assert!(!vault.join("12345").join(official_app.to_string()).join("stats.json").exists());

        // 2. Tools game live -> never touches local .bin, DOES sync Vault & Drive
        let tools_app = 232090u32;
        write_tool_marker(&steam, tools_app);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", tools_app)),
            build_rich_stats_schema(tools_app, true),
        )
        .unwrap();
        let bin_path = user_game_stats_bin_path(&steam, 12345, tools_app);
        fs::write(&bin_path, b"UNTOUCHED_TOOLS_BIN").unwrap();

        let r_live_tools = apply_game_stats_and_achievements_with_deps(
            tools_app,
            &HashMap::new(),
            &HashMap::new(),
            Some(true),
            true,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            |_sp, req| {
                assert_eq!(req.reset_all_stats, Some(true));
                StatsHelperResponse {
                    ok: true,
                    outcome: "SavedLive".to_string(),
                    steam_id64: 76561198000012345,
                    store_result: 1,
                    achievements: HashMap::new(),
                    stats: HashMap::from([("STAT_GEMS".to_string(), 0.0)]),
                    rejected_achievements: Vec::new(),
                    rejected_stats: Vec::new(),
                    error: None,
                }
            },
            |_acct, _aid, data, _bytes| Ok(Some(data.clone())),
        );
        assert!(r_live_tools.ok);
        assert_eq!(r_live_tools.outcome, "SavedLive");
        assert!(r_live_tools.vault_synced);
        assert_eq!(r_live_tools.cloud_sync_status, "synced");
        assert_eq!(fs::read(&bin_path).unwrap(), b"UNTOUCHED_TOOLS_BIN");

        let _ = fs::remove_dir_all(&root);
    }

    // E2-S15: Authoritative manual stat reduction & ResetAllStats resist older cloud merge, and Drive failure keeps ok=true + vault_synced=true
    #[test]
    fn test_apply_stats_and_reset_tools_authoritative_sync_and_drive_failure() {
        let (root, steam, vault) = make_temp_env("e2s15_auth_sync");
        let app_id = 232090u32;
        write_tool_marker(&steam, app_id);
        let schema_bytes = build_rich_stats_schema(app_id, true);
        fs::write(
            steam
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{}.bin", app_id)),
            &schema_bytes,
        )
        .unwrap();

        // 1. Live manual reduction (STAT_DISTANCE: 200.0 -> 15.25) with Drive failure
        let res_reduce = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::new(),
            &HashMap::from([("STAT_DISTANCE".to_string(), 15.25)]),
            None,
            true,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            |_sp, _req| StatsHelperResponse {
                ok: true,
                outcome: "SavedLive".to_string(),
                steam_id64: 76561198000012345,
                store_result: 1,
                achievements: HashMap::new(),
                stats: HashMap::from([("STAT_DISTANCE".to_string(), 15.25)]),
                rejected_achievements: Vec::new(),
                rejected_stats: Vec::new(),
                error: None,
            },
            |_acct, _aid, _data, _bytes| Err("Drive timeout".to_string()),
        );
        assert!(res_reduce.ok);
        assert!(res_reduce.vault_synced);
        assert_eq!(res_reduce.cloud_sync_status, "failed");
        assert_eq!(res_reduce.cloud_sync_error.as_deref(), Some("Drive timeout"));

        let stats_path = vault.join("12345").join(app_id.to_string()).join("stats.json");
        let mut saved: GameStatsData =
            serde_json::from_slice(&fs::read(&stats_path).unwrap()).unwrap();
        let dist_rec = saved.stats.iter().find(|s| s.stat_id == 2).unwrap();
        assert!(dist_rec.manual_override);
        assert!(dist_rec.is_float);
        assert!((f32::from_bits(dist_rec.value) - 15.25).abs() < 1e-4);

        // Merge with stale cloud containing higher value (400.0) -> reduced manual value survives
        let stale_cloud = GameStatsData {
            app_id,
            account_id: 12345,
            stats: vec![StatRecord {
                stat_id: 2,
                value: 400.0_f32.to_bits(),
                is_float: true,
                manual_override: false,
                manual_updated_at: 0,
            }],
            ..Default::default()
        };
        saved.merge_with(&stale_cloud);
        assert!((f32::from_bits(saved.stats.iter().find(|s| s.stat_id == 2).unwrap().value) - 15.25).abs() < 1e-4);

        // 2. Subsequent ResetAllStats bumps manual_revision monotonically and persists default_val authoritatively
        let prev_rev = saved.manual_revision;
        let res_reset = apply_game_stats_and_achievements_with_deps(
            app_id,
            &HashMap::new(),
            &HashMap::new(),
            Some(false),
            true,
            &steam,
            &vault,
            Some("en-US"),
            false,
            None,
            |_sp, _req| panic!("offline"),
            |_acct, _aid, data, _bytes| Ok(Some(data.clone())),
        );
        assert!(res_reset.ok);
        assert!(res_reset.vault_synced);
        assert_eq!(res_reset.cloud_sync_status, "synced");

        let mut after_reset: GameStatsData =
            serde_json::from_slice(&fs::read(&stats_path).unwrap()).unwrap();
        assert!(after_reset.manual_revision > prev_rev);
        after_reset.merge_with(&stale_cloud);
        assert!(
            (f32::from_bits(after_reset.stats.iter().find(|s| s.stat_id == 2).unwrap().value) - 2.5).abs() < 1e-4
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_a1_live_mode_preserves_untouched_achievements_and_stats_in_bkv() {
        let root = std::env::temp_dir().join(format!(
            "chronokeep_ach_a1_live_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let steam = root.join("steam");
        let vault = root.join("vault");
        let acct = 12345u32;
        let app_id = 232090u32;
        let stats_dir = steam.join("appcache").join("stats");
        fs::create_dir_all(&stats_dir).unwrap();
        fs::create_dir_all(steam.join("config").join("stplug-in")).unwrap();
        fs::write(
            steam.join("config").join("stplug-in").join(format!("{}.lua", app_id)),
            format!("addappid({})", app_id),
        )
        .unwrap();
        fs::create_dir_all(steam.join("userdata").join(acct.to_string())).unwrap();

        let schema_bytes = build_rich_stats_schema(app_id, true);
        fs::write(
            stats_dir.join(format!("UserGameStatsSchema_{}.bin", app_id)),
            &schema_bytes,
        )
        .unwrap();
        let schema = parse_user_game_stats_schema(&schema_bytes, "english").unwrap();

        // Seed existing on-disk BKV with STAT_GEMS = 42 and STAT_DISTANCE = 125.5
        let mut init_stat = HashMap::new();
        init_stat.insert("STAT_GEMS".to_string(), 42.0);
        init_stat.insert("STAT_DISTANCE".to_string(), 125.5);
        let init_bin = apply_changes_to_user_game_stats_bin(
            None,
            &schema,
            &HashMap::new(),
            &init_stat,
            1_700_000_000,
        )
        .unwrap();
        fs::write(
            stats_dir.join(format!("UserGameStats_{}_{}.bin", acct, app_id)),
            &init_bin,
        )
        .unwrap();

        // Live edit ONLY unlocks ACH_GEMS_50; untouched STAT_GEMS=42 and STAT_DISTANCE=125.5 must survive!
        let mut ach_changes = HashMap::new();
        ach_changes.insert("ACH_GEMS_50".to_string(), true);
        let res = apply_game_stats_and_achievements_with_deps(
            app_id,
            &ach_changes,
            &HashMap::new(),
            None,
            true,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            |_sp, _req| {
                let mut achs = HashMap::new();
                achs.insert(
                    "ACH_GEMS_50".to_string(),
                    HelperAchievementState {
                        unlocked: true,
                        unlock_time: 1_700_000_500,
                        display_name: "Gem Hunter".into(),
                        description: String::new(),
                        hidden: false,
                    },
                );
                let mut stats = HashMap::new();
                stats.insert("STAT_GEMS".to_string(), 42.0);
                stats.insert("STAT_DISTANCE".to_string(), 125.5);
                StatsHelperResponse {
                    ok: true,
                    outcome: "SavedLive".to_string(),
                    steam_id64: 76561197960265728 + acct as u64,
                    store_result: 1,
                    achievements: achs,
                    stats,
                    rejected_achievements: Vec::new(),
                    rejected_stats: Vec::new(),
                    error: None,
                }
            },
            |_acct, _aid, data, _bytes| Ok(Some(data.clone())),
        );
        assert!(res.ok);
        let saved: GameStatsData = serde_json::from_slice(
            &fs::read(
                vault
                    .join(acct.to_string())
                    .join(app_id.to_string())
                    .join("stats.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let raw_bkv = base64_decode(saved.raw_user_game_stats_b64.as_deref().unwrap()).unwrap();
        let decoded = read_user_game_stats_bin(&raw_bkv, &schema).unwrap();
        assert!(
            decoded
                .achievements
                .get("ACH_GEMS_50")
                .copied()
                .unwrap_or((false, 0))
                .0,
            "newly unlocked ACH_GEMS_50 must be in Live Mode BKV snapshot"
        );
        assert!(
            (*decoded.stats.get("STAT_GEMS").unwrap_or(&0.0) - 42.0).abs() < 1e-4,
            "untouched STAT_GEMS must survive in Live Mode BKV snapshot"
        );
        assert!(
            (*decoded.stats.get("STAT_DISTANCE").unwrap_or(&0.0) - 125.5).abs() < 1e-4,
            "untouched STAT_DISTANCE must survive in Live Mode BKV snapshot"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_a3_live_fallback_without_schema_returns_updated_achievements() {
        let root = std::env::temp_dir().join(format!(
            "chronokeep_ach_a3_live_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let steam = root.join("steam");
        let vault = root.join("vault");
        let acct = 12345u32;
        let app_id = 232091u32;
        fs::create_dir_all(steam.join("config").join("stplug-in")).unwrap();
        fs::write(
            steam.join("config").join("stplug-in").join(format!("{}.lua", app_id)),
            format!("addappid({})", app_id),
        )
        .unwrap();
        fs::create_dir_all(steam.join("userdata").join(acct.to_string())).unwrap();

        let mut ach_changes = HashMap::new();
        ach_changes.insert("ACH_DIRECT".to_string(), true);
        let res = apply_game_stats_and_achievements_with_deps(
            app_id,
            &ach_changes,
            &HashMap::new(),
            None,
            true,
            &steam,
            &vault,
            Some("en-US"),
            true,
            None,
            |_sp, _req| {
                let mut achs = HashMap::new();
                achs.insert(
                    "ACH_DIRECT".to_string(),
                    HelperAchievementState {
                        unlocked: true,
                        unlock_time: 1_700_000_999,
                        display_name: "Direct Live Ach".into(),
                        description: "Unlocked without local schema bin".into(),
                        hidden: false,
                    },
                );
                StatsHelperResponse {
                    ok: true,
                    outcome: "SavedLive".to_string(),
                    steam_id64: 76561197960265728 + acct as u64,
                    store_result: 1,
                    achievements: achs,
                    stats: HashMap::new(),
                    rejected_achievements: Vec::new(),
                    rejected_stats: Vec::new(),
                    error: None,
                }
            },
            |_acct, _aid, data, _bytes| Ok(Some(data.clone())),
        );
        assert!(res.ok);
        assert_eq!(res.updated_achievements.len(), 1);
        assert_eq!(res.updated_achievements[0].name, "ACH_DIRECT");
        assert!(res.updated_achievements[0].unlocked);

        let _ = fs::remove_dir_all(&root);
    }

    // S-02 (N9): Complete cloud backup parses translated names (pt-BR/en-US), icons, spoilers,
    // unlock_time, progress bar, and stats in strict read-only mode.
    #[test]
    fn test_n9_complete_backup_parses_translated_names_icons_spoilers_progress_and_stats() {
        let app_id = 555100u32;
        let account_id = 12345u32;
        let schema_bytes = build_schema_with_progress_hidden_protected(app_id);

        let base_stats_for_bin = GameStatsData {
            app_id,
            account_id,
            stats: vec![StatRecord {
                stat_id: 1,
                value: 32,
                is_float: false,
                manual_override: false,
                manual_updated_at: 0,
            }],
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_OPEN".to_string(),
                stat_id: 80,
                bit: 0,
                unlocked: true,
                unlock_time: 1_710_000_123,
                manual_override: false,
                manual_updated_at: 0,
            }],
            ..Default::default()
        };
        let base_bin = export_user_game_stats_bin(&base_stats_for_bin);

        let stats_data = GameStatsData {
            app_id,
            account_id,
            playtime_minutes: 240,
            playtime_windows: 240,
            last_played_ts: 1_710_000_500,
            stats: vec![StatRecord {
                stat_id: 1,
                value: 35,
                is_float: false,
                manual_override: false,
                manual_updated_at: 0,
            }],
            achievements: vec![
                AchievementUnlockRecord {
                    id: "ACH_OPEN".to_string(),
                    stat_id: 80,
                    bit: 0,
                    unlocked: true,
                    unlock_time: 1_710_000_200,
                    manual_override: false,
                    manual_updated_at: 0,
                },
                AchievementUnlockRecord {
                    id: "ACH_SECRET".to_string(),
                    stat_id: 80,
                    bit: 1,
                    unlocked: false,
                    unlock_time: 0,
                    manual_override: false,
                    manual_updated_at: 0,
                },
            ],
            schema_b64: Some(base64_encode(&schema_bytes)),
            raw_user_game_stats_b64: Some(base64_encode(&base_bin)),
            librarycache_achievements_b64: None,
            updated_at: 1_710_000_999,
            manual_revision: 0,
            stats_bin_mtime: 1_710_000_500,
        };

        let dto_pt =
            build_cloud_only_dto_from_stats_data(app_id, account_id, &stats_data, "brazilian", false);
        assert!(dto_pt.read_only);
        assert!(dto_pt.cloud_only);
        assert!(!dto_pt.is_official);
        assert_eq!(dto_pt.origin, "cloud");
        assert_eq!(dto_pt.schema_status, "ok");
        assert_eq!(dto_pt.cloud_backup_kind.as_deref(), Some("complete"));
        assert_eq!(dto_pt.stats_updated_at, Some(1_710_000_999));
        assert!(!dto_pt.from_cache);
        assert!(dto_pt.error.is_none());
        assert_eq!(dto_pt.total, 3);
        assert_eq!(dto_pt.unlocked, 1);

        let open_pt = dto_pt
            .achievements
            .iter()
            .find(|a| a.name == "ACH_OPEN")
            .expect("ACH_OPEN");
        assert_eq!(open_pt.display_name, "Colecionador");
        assert!(open_pt.unlocked);
        assert_eq!(open_pt.unlock_time, Some(1_710_000_200));
        assert!(open_pt.icon.contains("open.jpg"));
        let prog = open_pt.progress.as_ref().expect("progress bar");
        assert_eq!(prog.stat_name, "STAT_GEMS");
        assert_eq!(prog.max, 50.0);
        assert_eq!(prog.current_value, 35.0);

        let secret_pt = dto_pt
            .achievements
            .iter()
            .find(|a| a.name == "ACH_SECRET")
            .expect("ACH_SECRET");
        assert!(secret_pt.hidden);
        assert!(!secret_pt.unlocked);

        assert_eq!(dto_pt.stats.len(), 1);
        assert_eq!(dto_pt.stats[0].api_name, "STAT_GEMS");
        assert_eq!(dto_pt.stats[0].current_value, 35.0);

        // Same stats_data re-parsed in en-US must produce English names
        let dto_en =
            build_cloud_only_dto_from_stats_data(app_id, account_id, &stats_data, "english", true);
        assert!(dto_en.from_cache);
        let open_en = dto_en
            .achievements
            .iter()
            .find(|a| a.name == "ACH_OPEN")
            .unwrap();
        assert_eq!(open_en.display_name, "Collector");
    }

    // S-03 (N9): Partial backup without schema_b64 degrades gracefully with librarycache and raw records.
    #[test]
    fn test_n9_partial_backup_degrades_gracefully_with_librarycache_and_raw_records() {
        let app_id = 555200u32;
        let account_id = 12345u32;

        // Case A: librarycache_achievements_b64 present, schema_b64 absent
        let lc_json = serde_json::json!([
            ["achievements", {
                "data": {
                    "vecHighlight": [
                        {
                            "strID": "ACH_LC_1",
                            "strName": "First Steps",
                            "strDescription": "Finish the tutorial",
                            "strImage": "lc1.jpg",
                            "bAchieved": true,
                            "rtUnlocked": 1700001111u64,
                            "bHidden": false
                        }
                    ],
                    "vecUnachieved": [
                        {
                            "strID": "ACH_LC_2",
                            "strName": "Hidden Boss",
                            "strDescription": "Defeat the secret boss",
                            "bAchieved": false,
                            "bHidden": true
                        }
                    ]
                }
            }]
        ]);
        let stats_lc = GameStatsData {
            app_id,
            account_id,
            librarycache_achievements_b64: Some(base64_encode(lc_json.to_string().as_bytes())),
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_RAW_EXTRA".to_string(),
                stat_id: 80,
                bit: 5,
                unlocked: true,
                unlock_time: 1_700_002_222,
                manual_override: false,
                manual_updated_at: 0,
            }],
            stats: vec![StatRecord {
                stat_id: 7,
                value: 42,
                is_float: false,
                manual_override: false,
                manual_updated_at: 0,
            }],
            ..Default::default()
        };

        let dto_lc =
            build_cloud_only_dto_from_stats_data(app_id, account_id, &stats_lc, "english", false);
        assert!(dto_lc.read_only);
        assert!(dto_lc.cloud_only);
        assert_eq!(dto_lc.schema_status, "cloud_partial");
        assert_eq!(dto_lc.cloud_backup_kind.as_deref(), Some("partial"));
        assert_eq!(dto_lc.total, 3);
        assert_eq!(dto_lc.unlocked, 2);
        let lc1 = dto_lc.achievements.iter().find(|a| a.name == "ACH_LC_1").unwrap();
        assert_eq!(lc1.display_name, "First Steps");
        assert!(lc1.unlocked);
        assert_eq!(lc1.unlock_time, Some(1_700_001_111));
        let extra = dto_lc
            .achievements
            .iter()
            .find(|a| a.name == "ACH_RAW_EXTRA")
            .unwrap();
        assert_eq!(extra.display_name, "ACH_RAW_EXTRA");
        assert!(extra.unlocked);
        assert_eq!(dto_lc.stats.len(), 1);
        assert_eq!(dto_lc.stats[0].api_name, "stat_7");
        assert_eq!(dto_lc.stats[0].display_name, "Stat #7");
        assert_eq!(dto_lc.stats[0].current_value, 42.0);

        // Case B: only raw achievements & float stat (no schema, no librarycache)
        let stats_raw = GameStatsData {
            app_id,
            account_id,
            achievements: vec![AchievementUnlockRecord {
                id: "RAW_ACH_0".to_string(),
                stat_id: 10,
                bit: 0,
                unlocked: true,
                unlock_time: 1_705_000_000,
                manual_override: false,
                manual_updated_at: 0,
            }],
            stats: vec![StatRecord {
                stat_id: 3,
                value: 12.5f32.to_bits(),
                is_float: true,
                manual_override: false,
                manual_updated_at: 0,
            }],
            ..Default::default()
        };
        let dto_raw =
            build_cloud_only_dto_from_stats_data(app_id, account_id, &stats_raw, "brazilian", false);
        assert!(dto_raw.read_only);
        assert_eq!(dto_raw.schema_status, "cloud_partial");
        assert_eq!(dto_raw.cloud_backup_kind.as_deref(), Some("partial"));
        assert_eq!(dto_raw.total, 1);
        assert_eq!(dto_raw.unlocked, 1);
        assert_eq!(dto_raw.stats[0].stat_type, StatValueType::Float);
        assert!((dto_raw.stats[0].current_value - 12.5).abs() < 1e-5);
    }

    // S-04 (N9): Saves-only backup returns informative empty state with 0 downloads and no error.
    #[test]
    fn test_n9_saves_only_backup_returns_informative_empty_state_with_zero_downloads() {
        let (root, steam, _vault) = make_temp_env("n9_s04");
        let cache_dir = root.join("cloud_stats_cache");
        let app_id = 555300u32;
        let account_id = 12345u32;

        // 1) Descriptor already confirms has_stats=false, stats_meta_checked=true -> 0 downloads
        let desc = CloudStatsDescriptor {
            account_id,
            app_id,
            folder_id: "f_555300".to_string(),
            has_stats: false,
            stats_file_id: None,
            stats_md5: None,
            stats_modified_ts: None,
            stats_meta_checked: true,
        };
        let mut dl_calls = 0usize;
        let dto = load_cloud_only_achievements_with_ops(
            app_id,
            account_id,
            &steam,
            &cache_dir,
            "fp_s04",
            Some("pt-BR"),
            false,
            Some(desc),
            None,
            || panic!("must not refresh when stats_meta_checked is true"),
            |_| {
                dl_calls += 1;
                DriveListStatus::Ok(Vec::new())
            },
        );
        assert_eq!(dl_calls, 0);
        assert!(dto.read_only);
        assert!(dto.cloud_only);
        assert_eq!(dto.schema_status, "cloud_saves_only");
        assert_eq!(dto.cloud_backup_kind.as_deref(), Some("saves_only"));
        assert!(dto.error.is_none());

        // 2) stats.json containing only playtime (no schema/achievements/stats) -> saves_only
        let playtime_only = GameStatsData {
            app_id,
            account_id,
            playtime_minutes: 90,
            ..Default::default()
        };
        let dto_pt_only = build_cloud_only_dto_from_stats_data(
            app_id,
            account_id,
            &playtime_only,
            "english",
            false,
        );
        assert_eq!(dto_pt_only.schema_status, "cloud_saves_only");
        assert_eq!(dto_pt_only.cloud_backup_kind.as_deref(), Some("saves_only"));
        assert!(dto_pt_only.error.is_none());

        let _ = fs::remove_dir_all(&root);
    }

    // S-05 (N9): On-demand cache hit, offline language re-parse (0 HTTP), MD5 invalidation,
    // vault isolation, and cache preservation on corrupt/network errors.
    #[test]
    fn test_n9_on_demand_cache_hit_invalidation_on_md5_change_and_vault_isolation() {
        let (root, steam, vault) = make_temp_env("n9_s05");
        let cache_dir = root.join("cloud_stats_cache");
        let app_id = 555400u32;
        let account_id = 12345u32;
        let fp = "fp_s05_account";
        let schema_bytes = build_schema_with_progress_hidden_protected(app_id);

        let v1_data = GameStatsData {
            app_id,
            account_id,
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_OPEN".to_string(),
                stat_id: 80,
                bit: 0,
                unlocked: true,
                unlock_time: 1_710_000_100,
                manual_override: false,
                manual_updated_at: 0,
            }],
            schema_b64: Some(base64_encode(&schema_bytes)),
            updated_at: 1_710_000_100,
            ..Default::default()
        };
        let v1_bytes = serde_json::to_vec(&v1_data).unwrap();

        let v2_data = GameStatsData {
            app_id,
            account_id,
            achievements: vec![
                AchievementUnlockRecord {
                    id: "ACH_OPEN".to_string(),
                    stat_id: 80,
                    bit: 0,
                    unlocked: true,
                    unlock_time: 1_710_000_100,
                    manual_override: false,
                    manual_updated_at: 0,
                },
                AchievementUnlockRecord {
                    id: "ACH_SECRET".to_string(),
                    stat_id: 80,
                    bit: 1,
                    unlocked: true,
                    unlock_time: 1_710_000_900,
                    manual_override: false,
                    manual_updated_at: 0,
                },
            ],
            schema_b64: Some(base64_encode(&schema_bytes)),
            updated_at: 1_710_000_900,
            ..Default::default()
        };
        let v2_bytes = serde_json::to_vec(&v2_data).unwrap();

        let desc_v1 = CloudStatsDescriptor {
            account_id,
            app_id,
            folder_id: "f_555400".to_string(),
            has_stats: true,
            stats_file_id: Some("file_v1".to_string()),
            stats_md5: Some("md5_v1".to_string()),
            stats_modified_ts: Some(1_710_000_100),
            stats_meta_checked: true,
        };

        // 1st open -> downloads once and caches in cloud_stats_cache/
        let mut downloads = 0usize;
        let first = load_cloud_only_achievements_with_ops(
            app_id,
            account_id,
            &steam,
            &cache_dir,
            fp,
            Some("pt-BR"),
            false,
            Some(desc_v1.clone()),
            None,
            || panic!("no refresh needed"),
            |_| {
                downloads += 1;
                DriveListStatus::Ok(v1_bytes.clone())
            },
        );
        assert_eq!(downloads, 1);
        assert!(!first.from_cache);
        assert_eq!(first.unlocked, 1);
        assert_eq!(
            first.achievements.iter().find(|a| a.name == "ACH_OPEN").unwrap().display_name,
            "Colecionador"
        );
        assert!(cache_dir.join(format!("{}_{}.json", account_id, app_id)).is_file());
        // Vault MUST remain completely untouched!
        assert!(
            fs::read_dir(&vault).unwrap().next().is_none(),
            "ChronoKeepVault must remain 100% untouched"
        );

        // 2nd open with same MD5 and different language (pt-BR -> en-US) -> 0 downloads, re-translated!
        let second = load_cloud_only_achievements_with_ops(
            app_id,
            account_id,
            &steam,
            &cache_dir,
            fp,
            Some("en-US"),
            false,
            Some(desc_v1.clone()),
            None,
            || panic!("no refresh needed"),
            |_| {
                downloads += 1;
                DriveListStatus::Ok(v1_bytes.clone())
            },
        );
        assert_eq!(downloads, 1, "cache hit must make 0 downloads");
        assert!(second.from_cache);
        assert_eq!(
            second.achievements.iter().find(|a| a.name == "ACH_OPEN").unwrap().display_name,
            "Collector"
        );

        // Transient error / corrupt JSON on forced refresh must NOT destroy valid cache
        let mut corrupt_refresh_calls = 0usize;
        let corrupt = load_cloud_only_achievements_with_ops(
            app_id,
            account_id,
            &steam,
            &cache_dir,
            fp,
            Some("en-US"),
            true,
            Some(desc_v1.clone()),
            None,
            || {
                corrupt_refresh_calls += 1;
                Ok(Some(desc_v1.clone()))
            },
            |_| DriveListStatus::Ok(b"{not valid json".to_vec()),
        );
        assert_eq!(
            corrupt_refresh_calls, 1,
            "force_refresh=true must refresh descriptor from snapshot even when stats_meta_checked=true"
        );
        assert_eq!(corrupt.schema_status, "error");
        let after_corrupt = load_cached_cloud_stats_at_dir(&cache_dir, fp, &desc_v1);
        assert!(after_corrupt.is_some(), "valid cache must survive corrupt download");

        // force_refresh=true on a game previously cached as saves_only must discover new stats.json
        let desc_saves_only = CloudStatsDescriptor {
            account_id,
            app_id,
            folder_id: "f_555400".to_string(),
            has_stats: false,
            stats_file_id: None,
            stats_md5: None,
            stats_modified_ts: None,
            stats_meta_checked: true,
        };
        let mut saves_to_complete_refreshes = 0usize;
        let upgraded = load_cloud_only_achievements_with_ops(
            app_id,
            account_id,
            &steam,
            &cache_dir,
            fp,
            Some("en-US"),
            true,
            Some(desc_saves_only),
            None,
            || {
                saves_to_complete_refreshes += 1;
                Ok(Some(desc_v1.clone()))
            },
            |_| {
                downloads += 1;
                DriveListStatus::Ok(v1_bytes.clone())
            },
        );
        assert_eq!(saves_to_complete_refreshes, 1);
        assert_eq!(upgraded.schema_status, "ok");
        assert_eq!(upgraded.cloud_backup_kind.as_deref(), Some("complete"));
        assert_eq!(downloads, 2);

        // MD5 changes -> invalidates cache and triggers next download
        let desc_v2 = CloudStatsDescriptor {
            stats_md5: Some("md5_v2".to_string()),
            stats_modified_ts: Some(1_710_000_900),
            ..desc_v1
        };
        let third = load_cloud_only_achievements_with_ops(
            app_id,
            account_id,
            &steam,
            &cache_dir,
            fp,
            Some("en-US"),
            false,
            Some(desc_v2),
            None,
            || panic!("no refresh needed"),
            |_| {
                downloads += 1;
                DriveListStatus::Ok(v2_bytes.clone())
            },
        );
        assert_eq!(downloads, 3, "MD5 change must trigger new download");
        assert!(!third.from_cache);
        assert_eq!(third.unlocked, 2);
        assert!(
            fs::read_dir(&vault).unwrap().next().is_none(),
            "ChronoKeepVault must still be untouched"
        );

        let _ = fs::remove_dir_all(&root);
    }

    // S-06 (N9): Rate limit blocks uncached downloads with 0 HTTP calls, while cached games still open.
    #[test]
    fn test_n9_rate_limit_blocks_uncached_download_and_allows_cached_read() {
        let (root, steam, _vault) = make_temp_env("n9_s06");
        let cache_dir = root.join("cloud_stats_cache");
        let app_uncached = 555501u32;
        let app_cached = 555502u32;
        let account_id = 12345u32;
        let fp = "fp_s06";

        let desc_uncached = CloudStatsDescriptor {
            account_id,
            app_id: app_uncached,
            folder_id: "f_uncached".to_string(),
            has_stats: true,
            stats_file_id: Some("fid_uncached".to_string()),
            stats_md5: Some("md5_u".to_string()),
            stats_modified_ts: Some(1_700_000_000),
            stats_meta_checked: true,
        };

        let http_calls = AtomicUsize::new(0);
        let blocked = load_cloud_only_achievements_with_ops(
            app_uncached,
            account_id,
            &steam,
            &cache_dir,
            fp,
            Some("pt-BR"),
            false,
            Some(desc_uncached),
            Some(25_000),
            || {
                http_calls.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            },
            |_| {
                http_calls.fetch_add(1, Ordering::SeqCst);
                DriveListStatus::Ok(Vec::new())
            },
        );
        assert_eq!(http_calls.load(Ordering::SeqCst), 0);
        assert_eq!(blocked.schema_status, "rate_limited");
        assert!(blocked.rate_limited);
        assert_eq!(blocked.retry_after_ms, Some(25_000));
        assert!(blocked.error.as_deref().unwrap_or("").contains("25s"));

        // Seed cache for app_cached and open it DURING rate-limit pause
        let schema_bytes = build_schema_with_progress_hidden_protected(app_cached);
        let cached_stats = GameStatsData {
            app_id: app_cached,
            account_id,
            schema_b64: Some(base64_encode(&schema_bytes)),
            ..Default::default()
        };
        let desc_cached = CloudStatsDescriptor {
            account_id,
            app_id: app_cached,
            folder_id: "f_cached".to_string(),
            has_stats: true,
            stats_file_id: Some("fid_cached".to_string()),
            stats_md5: Some("md5_c".to_string()),
            stats_modified_ts: Some(1_700_000_000),
            stats_meta_checked: true,
        };
        save_cached_cloud_stats_at_dir(
            &cache_dir,
            &CachedCloudStatsEntry {
                schema_version: CLOUD_STATS_CACHE_SCHEMA_VERSION,
                account_fingerprint: fp.to_string(),
                account_id,
                app_id: app_cached,
                stats_file_id: "fid_cached".to_string(),
                stats_md5: Some("md5_c".to_string()),
                stats_modified_ts: Some(1_700_000_000),
                cached_at_ts: 1_700_000_000,
                raw_stats_json: serde_json::to_string(&cached_stats).unwrap(),
            },
        );

        let served = load_cloud_only_achievements_with_ops(
            app_cached,
            account_id,
            &steam,
            &cache_dir,
            fp,
            Some("en-US"),
            false,
            Some(desc_cached),
            Some(25_000),
            || {
                http_calls.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            },
            |_| {
                http_calls.fetch_add(1, Ordering::SeqCst);
                DriveListStatus::Ok(Vec::new())
            },
        );
        assert_eq!(http_calls.load(Ordering::SeqCst), 0);
        assert_eq!(served.schema_status, "ok");
        assert!(served.from_cache);
        assert!(!served.rate_limited);
        assert!(served.read_only);

        let _ = fs::remove_dir_all(&root);
    }

    // S-07 (N9): Backend blocks all mutations and resets for cloud-only games (pt-BR/en-US,
    // Steam open & closed) with CloudOnlyReadOnly and 0 side effects; rejects Valve system AppIDs.
    #[test]
    fn test_n9_backend_blocks_all_mutations_and_resets_for_cloud_only_games_and_system_app_ids() {
        let (root, steam, vault) = make_temp_env("n9_s07");
        let cache_dir = root.join("cloud_stats_cache");
        let cloud_only_app_id = 555600u32;

        // Verify game has NO local manageable presence
        assert!(!has_local_manageable_game_presence(
            &steam,
            &vault,
            12345,
            cloud_only_app_id
        ));

        for (lang, expected_substr) in [
            ("pt-BR", "Somente leitura"),
            ("en-US", "Read-only"),
        ] {
            for steam_running in [false, true] {
                let live_calls = Arc::new(AtomicUsize::new(0));
                let cloud_calls = Arc::new(AtomicUsize::new(0));

                // 1) apply_game_achievements
                let l1 = live_calls.clone();
                let c1 = cloud_calls.clone();
                let r_ach = apply_game_stats_and_achievements_with_deps(
                    cloud_only_app_id,
                    &HashMap::from([("ACH_1".to_string(), true)]),
                    &HashMap::new(),
                    None,
                    true,
                    &steam,
                    &vault,
                    Some(lang),
                    steam_running,
                    None,
                    move |_, _| {
                        l1.fetch_add(1, Ordering::SeqCst);
                        panic!("live runner must never be called for cloud-only game")
                    },
                    move |_, _, _, _| {
                        c1.fetch_add(1, Ordering::SeqCst);
                        panic!("cloud syncer must never be called for cloud-only game")
                    },
                );
                assert!(!r_ach.ok);
                assert_eq!(r_ach.outcome, "CloudOnlyReadOnly");
                assert!(!r_ach.vault_synced);
                assert_eq!(r_ach.cloud_sync_status, "skipped_cloud_only");
                assert!(r_ach.message.contains(expected_substr));

                // 2) apply_game_stats
                let l2 = live_calls.clone();
                let c2 = cloud_calls.clone();
                let r_stat = apply_game_stats_and_achievements_with_deps(
                    cloud_only_app_id,
                    &HashMap::new(),
                    &HashMap::from([("STAT_1".to_string(), 99.0)]),
                    None,
                    true,
                    &steam,
                    &vault,
                    Some(lang),
                    steam_running,
                    None,
                    move |_, _| {
                        l2.fetch_add(1, Ordering::SeqCst);
                        panic!("live runner must never be called for cloud-only game")
                    },
                    move |_, _, _, _| {
                        c2.fetch_add(1, Ordering::SeqCst);
                        panic!("cloud syncer must never be called for cloud-only game")
                    },
                );
                assert!(!r_stat.ok);
                assert_eq!(r_stat.outcome, "CloudOnlyReadOnly");
                assert!(!r_stat.vault_synced);

                // 3) reset_game_stats
                let l3 = live_calls.clone();
                let c3 = cloud_calls.clone();
                let r_reset = apply_game_stats_and_achievements_with_deps(
                    cloud_only_app_id,
                    &HashMap::new(),
                    &HashMap::new(),
                    Some(true),
                    true,
                    &steam,
                    &vault,
                    Some(lang),
                    steam_running,
                    None,
                    move |_, _| {
                        l3.fetch_add(1, Ordering::SeqCst);
                        panic!("live runner must never be called for cloud-only game")
                    },
                    move |_, _, _, _| {
                        c3.fetch_add(1, Ordering::SeqCst);
                        panic!("cloud syncer must never be called for cloud-only game")
                    },
                );
                assert!(!r_reset.ok);
                assert_eq!(r_reset.outcome, "CloudOnlyReadOnly");
                assert!(!r_reset.vault_synced);
                assert_eq!(live_calls.load(Ordering::SeqCst), 0);
                assert_eq!(cloud_calls.load(Ordering::SeqCst), 0);
            }
        }

        // Vault and stats bin must have 0 writes
        assert!(fs::read_dir(&vault).unwrap().next().is_none());
        assert!(!user_game_stats_bin_path(&steam, 12345, cloud_only_app_id).exists());

        // Valve internal system AppIDs must be rejected by cloud-only loader (R02)
        for sys_id in [0u32, 7, 760, 241100, 241300] {
            let res = load_cloud_only_achievements_with_ops(
                sys_id,
                12345,
                &steam,
                &cache_dir,
                "fp_s07",
                Some("en-US"),
                false,
                None,
                None,
                || panic!("must not refresh system AppID"),
                |_| panic!("must not download system AppID"),
            );
            assert_eq!(res.schema_status, "error");
            assert!(res.error.is_some());
        }

        let _ = fs::remove_dir_all(&root);
    }

    // S-08 (N9): Multi-account isolation caches per account_id without cross-account leakage.
    #[test]
    fn test_n9_multi_account_isolation_caches_per_account_id() {
        let (root, steam, _vault) = make_temp_env("n9_s08");
        let cache_dir = root.join("cloud_stats_cache");
        let app_id = 555700u32;
        let fp = "fp_s08";
        let schema_bytes = build_schema_with_progress_hidden_protected(app_id);

        let acct1_data = GameStatsData {
            app_id,
            account_id: 1001,
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_OPEN".to_string(),
                stat_id: 80,
                bit: 0,
                unlocked: true,
                unlock_time: 1_710_000_001,
                manual_override: false,
                manual_updated_at: 0,
            }],
            schema_b64: Some(base64_encode(&schema_bytes)),
            ..Default::default()
        };
        let acct2_data = GameStatsData {
            app_id,
            account_id: 2002,
            achievements: vec![
                AchievementUnlockRecord {
                    id: "ACH_OPEN".to_string(),
                    stat_id: 80,
                    bit: 0,
                    unlocked: true,
                    unlock_time: 1_710_000_002,
                    manual_override: false,
                    manual_updated_at: 0,
                },
                AchievementUnlockRecord {
                    id: "ACH_SECRET".to_string(),
                    stat_id: 80,
                    bit: 1,
                    unlocked: true,
                    unlock_time: 1_710_000_003,
                    manual_override: false,
                    manual_updated_at: 0,
                },
            ],
            schema_b64: Some(base64_encode(&schema_bytes)),
            ..Default::default()
        };

        let desc1 = CloudStatsDescriptor {
            account_id: 1001,
            app_id,
            folder_id: "f_1001".to_string(),
            has_stats: true,
            stats_file_id: Some("fid_1001".to_string()),
            stats_md5: Some("md5_1001".to_string()),
            stats_modified_ts: Some(1_710_000_001),
            stats_meta_checked: true,
        };
        let desc2 = CloudStatsDescriptor {
            account_id: 2002,
            app_id,
            folder_id: "f_2002".to_string(),
            has_stats: true,
            stats_file_id: Some("fid_2002".to_string()),
            stats_md5: Some("md5_2002".to_string()),
            stats_modified_ts: Some(1_710_000_002),
            stats_meta_checked: true,
        };

        let r1 = load_cloud_only_achievements_with_ops(
            app_id,
            1001,
            &steam,
            &cache_dir,
            fp,
            Some("en-US"),
            false,
            Some(desc1.clone()),
            None,
            || panic!("no refresh"),
            |_| DriveListStatus::Ok(serde_json::to_vec(&acct1_data).unwrap()),
        );
        let r2 = load_cloud_only_achievements_with_ops(
            app_id,
            2002,
            &steam,
            &cache_dir,
            fp,
            Some("en-US"),
            false,
            Some(desc2.clone()),
            None,
            || panic!("no refresh"),
            |_| DriveListStatus::Ok(serde_json::to_vec(&acct2_data).unwrap()),
        );

        assert_eq!(r1.account_id, 1001);
        assert_eq!(r1.unlocked, 1);
        assert_eq!(r2.account_id, 2002);
        assert_eq!(r2.unlocked, 2);

        assert!(cache_dir.join(format!("1001_{}.json", app_id)).is_file());
        assert!(cache_dir.join(format!("2002_{}.json", app_id)).is_file());

        // Re-reading account 1001 from cache must still return 1 unlocked (no bleed from 2002)
        let r1_cached = load_cloud_only_achievements_with_ops(
            app_id,
            1001,
            &steam,
            &cache_dir,
            fp,
            Some("en-US"),
            false,
            Some(desc1),
            None,
            || panic!("no refresh"),
            |_| panic!("must hit cache"),
        );
        assert!(r1_cached.from_cache);
        assert_eq!(r1_cached.unlocked, 1);

        let _ = fs::remove_dir_all(&root);
    }
}
