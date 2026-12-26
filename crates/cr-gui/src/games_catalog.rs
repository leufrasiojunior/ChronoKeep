//! Progressive, non-blocking Games Catalog discovery and per-item enrichment commands.

use crate::commands::{
    find_local_appcache_image, get_app_names_cache_path, get_steam_library_folders,
    is_system_app_id, load_app_names_cache, load_preferred_steam_dir, read_game_name_from_manifest,
    resolve_target_steam_account, scan_local_tool_apps, GameCatalogItemDto,
};
use cr_common::config::{detect_default_vault_dir, load_all_local_playtime};
use cr_common::fs_utils::{collect_files_recursive, format_size};
use cr_common::manifest::parse_manifest;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[allow(dead_code)]
const STORE_API_TIMEOUT_MS: u32 = 4_000;
const STORE_API_BACKOFF_SECS: u64 = 30;

static STORE_API_BACKOFF_UNTIL: AtomicU64 = AtomicU64::new(0);
static APP_NAMES_CACHE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct GamesDiscoveryResultDto {
    pub account_id: u32,
    pub games: Vec<GameCatalogItemDto>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct GameEnrichmentPatchDto {
    pub app_id: u32,
    pub name: Option<String>,
    pub name_resolved: bool,
    pub in_cloud: bool,
    pub cloud_status: String,
    pub last_sync_ts: Option<u64>,
    pub file_count: usize,
    pub total_bytes: u64,
    pub total_size_formatted: String,
    pub cover_url: Option<String>,
    pub header_url: Option<String>,
    pub hero_url: Option<String>,
    pub saves_loaded: bool,
    pub metadata_fallback: bool,
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn is_store_api_in_backoff() -> bool {
    let until = STORE_API_BACKOFF_UNTIL.load(Ordering::Relaxed);
    until > 0 && current_unix_secs() < until
}

pub fn trip_store_api_backoff() {
    let until = current_unix_secs().saturating_add(STORE_API_BACKOFF_SECS);
    STORE_API_BACKOFF_UNTIL.store(until, Ordering::Relaxed);
}

pub fn is_placeholder_app_name(app_id: u32, name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case(&format!("AppID {}", app_id))
}

pub fn filter_cache_for_persistence(cache: &HashMap<u32, String>) -> HashMap<u32, String> {
    cache
        .iter()
        .filter(|(&id, name)| !is_placeholder_app_name(id, name))
        .map(|(&id, name)| (id, name.trim().to_string()))
        .collect()
}

fn write_app_names_cache_unlocked(cache: &HashMap<u32, String>) {
    let filtered = filter_cache_for_persistence(cache);
    let cache_path = get_app_names_cache_path();
    if let Some(parent) = cache_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    if let Ok(content) = serde_json::to_string_pretty(&filtered) {
        let mut tmp_name = cache_path.as_os_str().to_os_string();
        tmp_name.push(".tmp");
        let tmp_path = PathBuf::from(tmp_name);
        if fs::write(&tmp_path, &content).is_ok() {
            if fs::rename(&tmp_path, &cache_path).is_err() {
                let _ = fs::remove_file(&tmp_path);
                let _ = fs::write(&cache_path, &content);
            }
        } else {
            let _ = fs::write(&cache_path, &content);
        }
    }
}

pub fn save_app_names_cache_safe(cache: &HashMap<u32, String>) {
    let lock = APP_NAMES_CACHE_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    write_app_names_cache_unlocked(cache);
}

fn persist_single_resolved_name(app_id: u32, name: &str) {
    if is_placeholder_app_name(app_id, name) {
        return;
    }
    let lock = APP_NAMES_CACHE_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut cache = load_app_names_cache();
    if cache
        .get(&app_id)
        .map(|existing| existing == name)
        .unwrap_or(false)
    {
        return;
    }
    cache.insert(app_id, name.trim().to_string());
    write_app_names_cache_unlocked(&cache);
}

pub fn sort_catalog_items(catalog: &mut [GameCatalogItemDto]) {
    catalog.sort_by(|a, b| {
        let a_is_tool = a.origin == "tools";
        let b_is_tool = b.origin == "tools";
        b_is_tool
            .cmp(&a_is_tool)
            .then_with(|| b.last_played_ts.cmp(&a.last_played_ts))
            .then_with(|| {
                let a_has_saves = a.has_save_hint || a.in_cloud;
                let b_has_saves = b.has_save_hint || b.in_cloud;
                b_has_saves.cmp(&a_has_saves)
            })
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.app_id.cmp(&b.app_id))
    });
}

fn discover_games_fast_impl(
    steam_path: &Path,
    vault_path: &Path,
    account_id: Option<u32>,
) -> GamesDiscoveryResultDto {
    let lang = crate::i18n::current_lang(Some(steam_path));
    let target_account = resolve_target_steam_account(steam_path, vault_path, account_id);

    // 1. Managed tools apps (stplug-in, lua, AppList)
    let tool_apps = scan_local_tool_apps(steam_path);

    // 2. Installed Steam games via appmanifest_*.acf (extracting name in same pass)
    let libraries = get_steam_library_folders(steam_path);
    let mut official_installed: HashSet<u32> = HashSet::new();
    let mut acf_names: HashMap<u32, String> = HashMap::new();
    for lib in &libraries {
        let steamapps = lib.join("steamapps");
        if let Ok(entries) = fs::read_dir(&steamapps) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str.starts_with("appmanifest_") && name_str.ends_with(".acf") {
                    if let Some(id_str) = name_str
                        .strip_prefix("appmanifest_")
                        .and_then(|s| s.strip_suffix(".acf"))
                    {
                        if let Ok(app_id) = id_str.parse::<u32>() {
                            if is_system_app_id(app_id) {
                                continue;
                            }
                            official_installed.insert(app_id);
                            if !acf_names.contains_key(&app_id) {
                                if let Some(game_name) = read_game_name_from_manifest(&entry.path())
                                {
                                    if !is_placeholder_app_name(app_id, &game_name) {
                                        acf_names.insert(app_id, game_name);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. Shallow O(1) save hint scan (first directory level only — no recursive walk)
    let mut save_hint_apps: HashSet<u32> = HashSet::new();
    let mut vault_apps: HashSet<u32> = HashSet::new();
    if target_account > 0 {
        let user_acct_dir = steam_path.join("userdata").join(target_account.to_string());
        if let Ok(apps) = fs::read_dir(&user_acct_dir) {
            for app_entry in apps.flatten() {
                let app_dir = app_entry.path();
                if !app_dir.is_dir() {
                    continue;
                }
                let Some(app_str) = app_dir.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Ok(app_id) = app_str.parse::<u32>() else {
                    continue;
                };
                if is_system_app_id(app_id) {
                    continue;
                }
                let remote_dir = app_dir.join("remote");
                if remote_dir.is_dir()
                    && fs::read_dir(&remote_dir)
                        .ok()
                        .and_then(|mut it| it.next())
                        .is_some()
                {
                    save_hint_apps.insert(app_id);
                }
            }
        }

        let vault_acct_dir = vault_path.join(target_account.to_string());
        if let Ok(apps) = fs::read_dir(&vault_acct_dir) {
            for app_entry in apps.flatten() {
                let app_dir = app_entry.path();
                if !app_dir.is_dir() {
                    continue;
                }
                let Some(app_str) = app_dir.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Ok(app_id) = app_str.parse::<u32>() else {
                    continue;
                };
                if is_system_app_id(app_id) {
                    continue;
                }
                let has_manifest = app_dir.join("manifest.tsv").is_file();
                let has_files = fs::read_dir(app_dir.join("files"))
                    .ok()
                    .and_then(|mut it| it.next())
                    .is_some();
                if has_manifest || has_files {
                    save_hint_apps.insert(app_id);
                    vault_apps.insert(app_id);
                }
            }
        }
    }

    // 4. Local playtime from localconfig.vdf (single linear pass)
    let playtime_map = load_all_local_playtime(
        steam_path,
        if target_account > 0 {
            Some(target_account)
        } else {
            None
        },
    );

    // 5. Merge all non-system AppIDs
    let mut all_app_ids: BTreeSet<u32> = BTreeSet::new();
    for &app_id in tool_apps.keys() {
        if !is_system_app_id(app_id) {
            all_app_ids.insert(app_id);
        }
    }
    for &app_id in &official_installed {
        if !is_system_app_id(app_id) {
            all_app_ids.insert(app_id);
        }
    }
    for &app_id in &save_hint_apps {
        if !is_system_app_id(app_id) {
            all_app_ids.insert(app_id);
        }
    }
    for (&app_id, info) in &playtime_map {
        if !is_system_app_id(app_id) && (info.playtime_minutes > 0 || info.last_played_ts > 0) {
            all_app_ids.insert(app_id);
        }
    }

    // 6. Read name cache once (zero network)
    let cache = load_app_names_cache();

    // 7. Assemble lightweight DTOs (zero Base64 images, zero recursive save scans)
    let mut catalog: Vec<GameCatalogItemDto> = Vec::with_capacity(all_app_ids.len());
    for app_id in all_app_ids {
        let name = acf_names
            .get(&app_id)
            .cloned()
            .or_else(|| {
                cache
                    .get(&app_id)
                    .filter(|n| !is_placeholder_app_name(app_id, n))
                    .cloned()
            })
            .unwrap_or_else(|| format!("AppID {}", app_id));
        let name_resolved = !is_placeholder_app_name(app_id, &name);

        let (origin, origin_label) = if let Some(&tool_name) = tool_apps.get(&app_id) {
            ("tools".to_string(), tool_name.to_string())
        } else if vault_apps.contains(&app_id) && !official_installed.contains(&app_id) {
            (
                "tools".to_string(),
                if lang.is_pt() {
                    "Cofre Local".to_string()
                } else {
                    "Local Vault".to_string()
                },
            )
        } else {
            (
                "official".to_string(),
                if lang.is_pt() {
                    "Steam Oficial".to_string()
                } else {
                    "Official Steam".to_string()
                },
            )
        };

        let (playtime_minutes, last_played_ts) = if let Some(info) = playtime_map.get(&app_id) {
            (info.playtime_minutes, info.last_played_ts)
        } else {
            (0, 0)
        };

        let cover_url = format!(
            "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/library_600x900.jpg",
            app_id
        );
        let hero_url = format!(
            "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/library_hero.jpg",
            app_id
        );
        let header_url = format!(
            "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/header.jpg",
            app_id
        );

        catalog.push(GameCatalogItemDto {
            account_id: target_account,
            app_id,
            name,
            origin,
            origin_label,
            in_cloud: false,
            cloud_status: "loading".to_string(),
            last_sync_ts: None,
            file_count: 0,
            total_bytes: 0,
            total_size_formatted: format_size(0),
            playtime_minutes,
            last_played_ts,
            cover_url,
            hero_url,
            header_url,
            name_resolved,
            saves_loaded: false,
            has_save_hint: save_hint_apps.contains(&app_id),
            sources: vec!["local".to_string()],
        });
    }

    sort_catalog_items(&mut catalog);

    GamesDiscoveryResultDto {
        account_id: target_account,
        games: catalog,
    }
}

fn enrich_game_item_impl(
    app_id: u32,
    account_id: u32,
    resolve_name: bool,
    include_hero: bool,
    steam_path: &Path,
    vault_path: &Path,
) -> GameEnrichmentPatchDto {
    if is_system_app_id(app_id) {
        return GameEnrichmentPatchDto {
            app_id,
            name: None,
            name_resolved: false,
            in_cloud: false,
            cloud_status: "none".to_string(),
            last_sync_ts: None,
            file_count: 0,
            total_bytes: 0,
            total_size_formatted: format_size(0),
            cover_url: None,
            header_url: None,
            hero_url: None,
            saves_loaded: true,
            metadata_fallback: true,
        };
    }

    let effective_account = if account_id > 0 {
        account_id
    } else {
        resolve_target_steam_account(steam_path, vault_path, None)
    };

    // 1. Saves stage (local userdata + Vault)
    let mut u_count: usize = 0;
    let mut u_bytes: u64 = 0;
    let mut v_count: usize = 0;
    let mut v_bytes: u64 = 0;
    let mut in_cloud = false;
    let mut last_sync_ts: Option<u64> = None;

    if effective_account > 0 {
        let remote_dir = steam_path
            .join("userdata")
            .join(effective_account.to_string())
            .join(app_id.to_string())
            .join("remote");
        if remote_dir.exists() {
            let mut files: Vec<(String, PathBuf)> = Vec::new();
            collect_files_recursive(&remote_dir, &remote_dir, &mut files);
            u_count = files.len();
            u_bytes = files
                .iter()
                .map(|(_, p)| fs::metadata(p).map(|m| m.len()).unwrap_or(0))
                .sum();
        }

        let vault_app_dir = vault_path
            .join(effective_account.to_string())
            .join(app_id.to_string());
        if vault_app_dir.exists() {
            let manifest_p = vault_app_dir.join("manifest.tsv");
            if manifest_p.exists() {
                if let Ok(c) = fs::read_to_string(&manifest_p) {
                    let m = parse_manifest(&c);
                    in_cloud = m.change_number > 0 && !m.files.is_empty();
                    let max_file_ts = m.files.values().map(|f| f.timestamp).max().unwrap_or(0);
                    last_sync_ts = if max_file_ts > 0 {
                        Some(max_file_ts)
                    } else if in_cloud {
                        fs::metadata(&manifest_p)
                            .ok()
                            .and_then(|meta| meta.modified().ok())
                            .and_then(|st| st.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                    } else {
                        None
                    };
                }
            }

            let files_dir = vault_app_dir.join("files");
            let scan_target = if files_dir.exists() {
                &files_dir
            } else {
                &vault_app_dir
            };
            let mut files: Vec<(String, PathBuf)> = Vec::new();
            collect_files_recursive(scan_target, scan_target, &mut files);
            files.retain(|(rel, _)| rel != "manifest.tsv");
            v_count = files.len();
            v_bytes = files
                .iter()
                .map(|(_, p)| fs::metadata(p).map(|m| m.len()).unwrap_or(0))
                .sum();
        }
    }

    let file_count = u_count.max(v_count);
    let total_bytes = u_bytes.max(v_bytes);
    let cloud_status = if in_cloud {
        "synced".to_string()
    } else if file_count > 0 {
        "local_only".to_string()
    } else {
        "none".to_string()
    };

    // 2. Official Name stage (only when requested)
    let mut resolved_name: Option<String> = None;
    let mut name_resolved = !resolve_name;
    let mut metadata_fallback = false;

    if resolve_name {
        // 2a. Local appmanifest_<app_id>.acf across Steam libraries
        let libraries = get_steam_library_folders(steam_path);
        for lib in &libraries {
            let acf = lib
                .join("steamapps")
                .join(format!("appmanifest_{}.acf", app_id));
            if let Some(name) = read_game_name_from_manifest(&acf) {
                if !is_placeholder_app_name(app_id, &name) {
                    persist_single_resolved_name(app_id, &name);
                    resolved_name = Some(name);
                    name_resolved = true;
                    break;
                }
            }
        }

        // 2b. Local app_names_cache.json
        if !name_resolved {
            let cache = load_app_names_cache();
            if let Some(cached) = cache.get(&app_id) {
                if !is_placeholder_app_name(app_id, cached) {
                    resolved_name = Some(cached.clone());
                    name_resolved = true;
                }
            }
        }

        // 2c. Steam Store API with short timeout and circuit-breaker (Windows WinHTTP)
        if !name_resolved {
            #[cfg(target_os = "windows")]
            {
                if is_store_api_in_backoff() {
                    metadata_fallback = true;
                } else {
                    let path = format!("/api/appdetails?appids={}&filters=basic", app_id);
                    match cr_common::http::https_request_with_timeout(
                        "GET",
                        "store.steampowered.com",
                        &path,
                        &[],
                        &[],
                        STORE_API_TIMEOUT_MS,
                    ) {
                        Some((200, resp)) => {
                            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&resp) {
                                if let Some(name) = val
                                    .get(&app_id.to_string())
                                    .and_then(|app| app.get("data"))
                                    .and_then(|data| data.get("name"))
                                    .and_then(|n| n.as_str())
                                {
                                    if !is_placeholder_app_name(app_id, name) {
                                        persist_single_resolved_name(app_id, name);
                                        resolved_name = Some(name.to_string());
                                        name_resolved = true;
                                    } else {
                                        metadata_fallback = true;
                                    }
                                } else {
                                    metadata_fallback = true;
                                }
                            } else {
                                metadata_fallback = true;
                            }
                        }
                        Some((429, _)) | None => {
                            trip_store_api_backoff();
                            metadata_fallback = true;
                        }
                        Some(_) => {
                            metadata_fallback = true;
                        }
                    }
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                metadata_fallback = true;
            }
        }
    }

    // 3. Local appcache/librarycache images (hero only when include_hero == true)
    let cover_url = find_local_appcache_image(steam_path, app_id, "library_capsule.jpg")
        .or_else(|| find_local_appcache_image(steam_path, app_id, "library_600x900.jpg"));
    let header_url = find_local_appcache_image(steam_path, app_id, "library_header.jpg")
        .or_else(|| find_local_appcache_image(steam_path, app_id, "header.jpg"));
    let hero_url = if include_hero {
        find_local_appcache_image(steam_path, app_id, "library_hero.jpg")
    } else {
        None
    };

    GameEnrichmentPatchDto {
        app_id,
        name: resolved_name,
        name_resolved,
        in_cloud,
        cloud_status,
        last_sync_ts,
        file_count,
        total_bytes,
        total_size_formatted: format_size(total_bytes),
        cover_url,
        header_url,
        hero_url,
        saves_loaded: true,
        metadata_fallback,
    }
}

#[tauri::command]
pub async fn discover_games_fast(
    steam_dir: Option<String>,
    vault_dir: Option<String>,
    account_id: Option<u32>,
) -> GamesDiscoveryResultDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir.unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        discover_games_fast_impl(Path::new(&s_dir), Path::new(&v_dir), account_id)
    })
    .await
    .unwrap_or(GamesDiscoveryResultDto {
        account_id: 0,
        games: Vec::new(),
    })
}

#[tauri::command]
pub async fn enrich_game_item(
    app_id: u32,
    account_id: u32,
    resolve_name: bool,
    include_hero: bool,
    steam_dir: Option<String>,
    vault_dir: Option<String>,
) -> GameEnrichmentPatchDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir.unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        enrich_game_item_impl(
            app_id,
            account_id,
            resolve_name,
            include_hero,
            Path::new(&s_dir),
            Path::new(&v_dir),
        )
    })
    .await
    .unwrap_or(GameEnrichmentPatchDto {
        app_id,
        name: None,
        name_resolved: false,
        in_cloud: false,
        cloud_status: "none".to_string(),
        last_sync_ts: None,
        file_count: 0,
        total_bytes: 0,
        total_size_formatted: format_size(0),
        cover_url: None,
        header_url: None,
        hero_url: None,
        saves_loaded: true,
        metadata_fallback: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "chronokeep_games_catalog_{}_{}_{}",
            tag,
            std::process::id(),
            nanos
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn make_dto(
        app_id: u32,
        name: &str,
        origin: &str,
        last_played_ts: u64,
        has_save_hint: bool,
        in_cloud: bool,
    ) -> GameCatalogItemDto {
        GameCatalogItemDto {
            account_id: 12345,
            app_id,
            name: name.to_string(),
            origin: origin.to_string(),
            origin_label: if origin == "tools" {
                "SteamTools".to_string()
            } else {
                "Official Steam".to_string()
            },
            in_cloud,
            cloud_status: if in_cloud {
                "synced".to_string()
            } else {
                "loading".to_string()
            },
            last_sync_ts: None,
            file_count: 0,
            total_bytes: 0,
            total_size_formatted: format_size(0),
            playtime_minutes: 0,
            last_played_ts,
            cover_url: String::new(),
            hero_url: String::new(),
            header_url: String::new(),
            name_resolved: !is_placeholder_app_name(app_id, name),
            saves_loaded: false,
            has_save_hint,
            sources: vec!["local".to_string()],
        }
    }

    #[test]
    fn test_placeholder_filtering_excludes_appid_fallbacks() {
        assert!(is_placeholder_app_name(1245620, ""));
        assert!(is_placeholder_app_name(1245620, "   "));
        assert!(is_placeholder_app_name(1245620, "AppID 1245620"));
        assert!(is_placeholder_app_name(1245620, "appid 1245620"));
        assert!(!is_placeholder_app_name(1245620, "ELDEN RING"));
        assert!(!is_placeholder_app_name(1245620, "AppID 999999"));

        let mut cache = HashMap::new();
        cache.insert(1245620, "ELDEN RING".to_string());
        cache.insert(292030, "AppID 292030".to_string());
        cache.insert(1091500, "  appid 1091500  ".to_string());
        cache.insert(570, "   ".to_string());

        let filtered = filter_cache_for_persistence(&cache);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered.get(&1245620).map(String::as_str), Some("ELDEN RING"));
        assert!(!filtered.contains_key(&292030));
        assert!(!filtered.contains_key(&1091500));
        assert!(!filtered.contains_key(&570));
    }

    #[test]
    fn test_discover_games_fast_excludes_system_app_ids_and_classifies_tabs() {
        let root = make_temp_test_dir("discover");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let acct_id: u32 = 123456;

        // Managed tools apps (including system IDs that must be excluded)
        let st_dir = steam_dir.join("config").join("stplug-in");
        fs::create_dir_all(&st_dir).unwrap();
        fs::write(st_dir.join("1245620.lua"), "-- managed").unwrap();
        fs::write(st_dir.join("241100.lua"), "-- system controller").unwrap();
        fs::write(st_dir.join("760.lua"), "-- screenshots").unwrap();

        // Official installed apps via appmanifest_*.acf (including system ID 7)
        let steamapps = steam_dir.join("steamapps");
        fs::create_dir_all(&steamapps).unwrap();
        fs::write(
            steamapps.join("appmanifest_292030.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"292030\"\n\t\"name\"\t\"The Witcher 3\"\n}\n",
        )
        .unwrap();
        fs::write(
            steamapps.join("appmanifest_7.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"7\"\n\t\"name\"\t\"Steam Client\"\n}\n",
        )
        .unwrap();

        // Userdata save hint for managed game + system app 241300
        let remote_managed = steam_dir
            .join("userdata")
            .join(acct_id.to_string())
            .join("1245620")
            .join("remote");
        fs::create_dir_all(&remote_managed).unwrap();
        fs::write(remote_managed.join("save.dat"), b"hello").unwrap();

        let remote_sys = steam_dir
            .join("userdata")
            .join(acct_id.to_string())
            .join("241300")
            .join("remote");
        fs::create_dir_all(&remote_sys).unwrap();
        fs::write(remote_sys.join("cfg.vdf"), b"ctrl").unwrap();

        let res = discover_games_fast_impl(&steam_dir, &vault_dir, Some(acct_id));
        assert_eq!(res.account_id, acct_id);

        let ids: Vec<u32> = res.games.iter().map(|g| g.app_id).collect();
        assert!(ids.contains(&1245620));
        assert!(ids.contains(&292030));
        assert!(!ids.contains(&0));
        assert!(!ids.contains(&7));
        assert!(!ids.contains(&760));
        assert!(!ids.contains(&241100));
        assert!(!ids.contains(&241300));

        let managed = res.games.iter().find(|g| g.app_id == 1245620).unwrap();
        assert_eq!(managed.origin, "tools");
        assert_eq!(managed.cloud_status, "loading");
        assert!(!managed.saves_loaded);
        assert!(managed.has_save_hint);

        let official = res.games.iter().find(|g| g.app_id == 292030).unwrap();
        assert_eq!(official.origin, "official");
        assert_eq!(official.name, "The Witcher 3");
        assert!(official.name_resolved);
        assert!(!official.saves_loaded);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_enrich_game_item_reads_vault_and_userdata_saves() {
        let root = make_temp_test_dir("enrich");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let acct_id: u32 = 98765;
        let app_id: u32 = 1245620;

        // Userdata saves (1 file, 10 bytes)
        let remote_dir = steam_dir
            .join("userdata")
            .join(acct_id.to_string())
            .join(app_id.to_string())
            .join("remote");
        fs::create_dir_all(&remote_dir).unwrap();
        fs::write(remote_dir.join("slot1.sav"), vec![1u8; 10]).unwrap();

        // Vault saves (2 files, 30 bytes total) + valid manifest.tsv with CN > 0
        let vault_app = vault_dir.join(acct_id.to_string()).join(app_id.to_string());
        let vault_files = vault_app.join("files");
        fs::create_dir_all(&vault_files).unwrap();
        fs::write(vault_files.join("slot1.sav"), vec![2u8; 15]).unwrap();
        fs::write(vault_files.join("slot2.sav"), vec![3u8; 15]).unwrap();
        let manifest_content = concat!(
            "# cr-clone vault manifest v1\n",
            "META\t5\t100\t\n",
            "FILE\tslot1.sav\t\t0123456789abcdef0123456789abcdef01234567\t1700000100\t15\t4294967295\n",
            "FILE\tslot2.sav\t\tfedcba9876543210fedcba9876543210fedcba98\t1700000500\t15\t4294967295\n",
        );
        fs::write(vault_app.join("manifest.tsv"), manifest_content).unwrap();

        let patch = enrich_game_item_impl(
            app_id,
            acct_id,
            false,
            false,
            &steam_dir,
            &vault_dir,
        );

        assert_eq!(patch.app_id, app_id);
        assert!(patch.saves_loaded);
        assert!(patch.in_cloud);
        assert_eq!(patch.cloud_status, "synced");
        assert_eq!(patch.last_sync_ts, Some(1700000500));
        assert_eq!(patch.file_count, 2);
        assert_eq!(patch.total_bytes, 30);
        assert!(patch.hero_url.is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_sort_catalog_items_tools_first_then_last_played() {
        let mut items = vec![
            make_dto(300, "Official Recent", "official", 9000, true, true),
            make_dto(200, "Tool Older", "tools", 1000, false, false),
            make_dto(100, "Tool Recent", "tools", 5000, false, false),
            make_dto(400, "Tool No Play With Saves", "tools", 0, true, false),
            make_dto(500, "Tool No Play No Saves", "tools", 0, false, false),
            make_dto(600, "Official Older", "official", 100, false, false),
        ];

        sort_catalog_items(&mut items);

        let ordered_ids: Vec<u32> = items.iter().map(|g| g.app_id).collect();
        assert_eq!(ordered_ids, vec![100, 200, 400, 500, 300, 600]);
    }

    #[test]
    fn test_discover_games_fast_classifies_vault_only_restored_game_as_tools_not_official() {
        let root = make_temp_test_dir("vault_only_origin");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let acct_id: u32 = 543210;

        // 1. Game restored from Google Drive into Local Vault ONLY (no stplug-in/lua/AppList, no appmanifest_*.acf)
        let restored_vault = vault_dir.join(acct_id.to_string()).join("1091500");
        fs::create_dir_all(restored_vault.join("files")).unwrap();
        fs::write(restored_vault.join("files").join("sav.dat"), b"restored").unwrap();
        fs::write(
            restored_vault.join("manifest.tsv"),
            "# cr-clone vault manifest v1\nMETA\t3\t0\t\n",
        )
        .unwrap();

        // 2. Official installed Steam game that also happens to have a Vault backup
        let steamapps = steam_dir.join("steamapps");
        fs::create_dir_all(&steamapps).unwrap();
        fs::write(
            steamapps.join("appmanifest_292030.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"292030\"\n\t\"name\"\t\"The Witcher 3\"\n}\n",
        )
        .unwrap();
        let official_vault = vault_dir.join(acct_id.to_string()).join("292030");
        fs::create_dir_all(official_vault.join("files")).unwrap();
        fs::write(official_vault.join("files").join("witcher.sav"), b"official").unwrap();

        let res = discover_games_fast_impl(&steam_dir, &vault_dir, Some(acct_id));

        let restored = res.games.iter().find(|g| g.app_id == 1091500).unwrap();
        assert_eq!(
            restored.origin, "tools",
            "vault-only restored game must NOT migrate into Official tab"
        );
        assert!(
            restored.origin_label == "Cofre Local" || restored.origin_label == "Local Vault",
            "unexpected origin_label for vault-only game: {}",
            restored.origin_label
        );
        assert!(restored.has_save_hint);

        let official = res.games.iter().find(|g| g.app_id == 292030).unwrap();
        assert_eq!(
            official.origin, "official",
            "installed official Steam game with appmanifest_*.acf must remain official"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
