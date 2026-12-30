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
const STEAM_STORE_ITEM_ASSETS_CDN: &str = "https://shared.fastly.steamstatic.com/store_item_assets/";
const STORE_BROWSE_BATCH_SIZE: usize = 30;
#[allow(dead_code)]
const STORE_BROWSE_TIMEOUT_MS: u32 = 6_000;

static STORE_API_BACKOFF_UNTIL: AtomicU64 = AtomicU64::new(0);
static APP_NAMES_CACHE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static APP_MEDIA_CACHE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static HIDDEN_GAMES_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

const HIDDEN_GAMES_SCHEMA_VERSION: u32 = 1;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct HiddenGameEntryDto {
    pub app_id: u32,
    pub name: Option<String>,
    pub hidden_at_ts: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct HiddenGamesFile {
    version: u32,
    games: Vec<HiddenGameEntryDto>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AppMediaCacheEntry {
    pub app_id: u32,
    pub name: Option<String>,
    pub cover_url: Option<String>,
    pub hero_url: Option<String>,
    pub header_url: Option<String>,
    pub updated_at_ts: u64,
}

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
    #[serde(default)]
    pub original_save_exists: Option<bool>,
    #[serde(default)]
    pub original_save_path: Option<String>,
    #[serde(default)]
    pub original_save_kind: Option<String>,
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

fn write_app_names_cache_to_path_unlocked(cache_path: &Path, cache: &HashMap<u32, String>) {
    let filtered = filter_cache_for_persistence(cache);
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
            if fs::rename(&tmp_path, cache_path).is_err() {
                let _ = fs::remove_file(&tmp_path);
                let _ = fs::write(cache_path, &content);
            }
        } else {
            let _ = fs::write(cache_path, &content);
        }
    }
}

fn write_app_names_cache_unlocked(cache: &HashMap<u32, String>) {
    let cache_path = get_app_names_cache_path();
    write_app_names_cache_to_path_unlocked(&cache_path, cache);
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

pub(crate) fn get_app_media_cache_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(appdata).join("ChronoKeep");
        let _ = fs::create_dir_all(&p);
        return p.join("app_media_cache.json");
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            return parent.join("app_media_cache.json");
        }
    }
    PathBuf::from("app_media_cache.json")
}

pub(crate) fn load_app_media_cache_from_path(path: &Path) -> HashMap<u32, AppMediaCacheEntry> {
    if let Ok(content) = fs::read_to_string(path) {
        if let Ok(map) = serde_json::from_str::<HashMap<u32, AppMediaCacheEntry>>(&content) {
            return map;
        }
    }
    HashMap::new()
}

pub(crate) fn load_app_media_cache() -> HashMap<u32, AppMediaCacheEntry> {
    let path = get_app_media_cache_path();
    load_app_media_cache_from_path(&path)
}

fn clean_opt_url(url: Option<&String>) -> Option<String> {
    url.map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from)
}

pub(crate) fn save_app_media_cache_to_path(
    path: &Path,
    cache: &HashMap<u32, AppMediaCacheEntry>,
) {
    let mut filtered: HashMap<u32, AppMediaCacheEntry> = HashMap::new();
    for (&id, entry) in cache {
        if is_system_app_id(id) {
            continue;
        }
        let clean_name = entry
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !is_placeholder_app_name(id, n))
            .map(String::from);
        let cover_url = clean_opt_url(entry.cover_url.as_ref());
        let hero_url = clean_opt_url(entry.hero_url.as_ref());
        let header_url = clean_opt_url(entry.header_url.as_ref());

        if clean_name.is_none() && cover_url.is_none() && hero_url.is_none() && header_url.is_none()
        {
            continue;
        }

        filtered.insert(
            id,
            AppMediaCacheEntry {
                app_id: id,
                name: clean_name,
                cover_url,
                hero_url,
                header_url,
                updated_at_ts: entry.updated_at_ts,
            },
        );
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }

    if let Ok(content) = serde_json::to_string_pretty(&filtered) {
        let mut tmp_name = path.as_os_str().to_os_string();
        tmp_name.push(".tmp");
        let tmp_path = PathBuf::from(tmp_name);
        if fs::write(&tmp_path, &content).is_ok() {
            if fs::rename(&tmp_path, path).is_err() {
                let _ = fs::remove_file(&tmp_path);
                let _ = fs::write(path, &content);
            }
        } else {
            let _ = fs::write(path, &content);
        }
    }
}

#[allow(dead_code)]
pub(crate) fn save_app_media_cache_safe(cache: &HashMap<u32, AppMediaCacheEntry>) {
    let lock = APP_MEDIA_CACHE_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let path = get_app_media_cache_path();
    save_app_media_cache_to_path(&path, cache);
}

fn persist_resolved_names_batch(
    names_path: Option<&Path>,
    resolved: &HashMap<u32, AppMediaCacheEntry>,
) {
    let mut valid_names: Vec<(u32, String)> = Vec::new();
    for (&id, entry) in resolved {
        if is_system_app_id(id) {
            continue;
        }
        if let Some(name) = entry.name.as_deref().map(str::trim) {
            if !is_placeholder_app_name(id, name) {
                valid_names.push((id, name.to_string()));
            }
        }
    }
    if valid_names.is_empty() {
        return;
    }

    let lock = APP_NAMES_CACHE_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let target_path = names_path
        .map(Path::to_path_buf)
        .unwrap_or_else(get_app_names_cache_path);

    let mut cache: HashMap<u32, String> = fs::read_to_string(&target_path)
        .ok()
        .and_then(|c| serde_json::from_str::<HashMap<u32, String>>(&c).ok())
        .unwrap_or_default();

    let mut changed = false;
    for (id, name) in valid_names {
        let same = cache
            .get(&id)
            .map(|existing| existing == &name)
            .unwrap_or(false);
        if !same {
            cache.insert(id, name);
            changed = true;
        }
    }
    if changed {
        write_app_names_cache_to_path_unlocked(&target_path, &cache);
    }
}

pub(crate) fn build_steam_asset_url(asset_url_format: &str, filename: &str) -> Option<String> {
    let file = filename.trim();
    if file.is_empty() {
        return None;
    }
    if file.starts_with("http://") || file.starts_with("https://") {
        return Some(file.to_string());
    }
    let fmt = asset_url_format.trim();
    let combined = if fmt.contains("${FILENAME}") {
        fmt.replace("${FILENAME}", file)
    } else if !fmt.is_empty() {
        format!("{}/{}", fmt.trim_end_matches('/'), file.trim_start_matches('/'))
    } else {
        file.to_string()
    };
    let trimmed = combined.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Some(trimmed.to_string());
    }
    let rel = trimmed.trim_start_matches('/');
    if rel.is_empty() {
        return None;
    }
    Some(format!("{}{}", STEAM_STORE_ITEM_ASSETS_CDN, rel))
}

pub(crate) fn parse_store_browse_response(
    bytes: &[u8],
    now_ts: u64,
) -> HashMap<u32, AppMediaCacheEntry> {
    let mut out: HashMap<u32, AppMediaCacheEntry> = HashMap::new();
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return out;
    };
    let Some(items) = val
        .get("response")
        .and_then(|r| r.get("store_items"))
        .and_then(|arr| arr.as_array())
    else {
        return out;
    };

    for item in items {
        let Some(raw_id) = item.get("appid").and_then(|v| v.as_u64()) else {
            continue;
        };
        let Ok(app_id) = u32::try_from(raw_id) else {
            continue;
        };
        if is_system_app_id(app_id) {
            continue;
        }

        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|n| !is_placeholder_app_name(app_id, n))
            .map(String::from);

        let assets = item.get("assets");
        let asset_url_format = assets
            .and_then(|a| a.get("asset_url_format"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        // Strictly vertical 2:3 capsule (never fall back to horizontal header)
        let cover_url = assets
            .and_then(|a| {
                a.get("library_capsule_2x")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        a.get("library_capsule")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty())
                    })
            })
            .and_then(|f| build_steam_asset_url(asset_url_format, f));

        let hero_url = assets
            .and_then(|a| {
                a.get("library_hero")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        a.get("library_hero_2x")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty())
                    })
            })
            .and_then(|f| build_steam_asset_url(asset_url_format, f));

        let header_url = assets
            .and_then(|a| {
                a.get("header")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .and_then(|f| build_steam_asset_url(asset_url_format, f));

        if name.is_none() && cover_url.is_none() && hero_url.is_none() && header_url.is_none() {
            continue;
        }

        out.insert(
            app_id,
            AppMediaCacheEntry {
                app_id,
                name,
                cover_url,
                hero_url,
                header_url,
                updated_at_ts: now_ts,
            },
        );
    }

    out
}

fn fetch_steam_store_browse_chunk(app_ids: &[u32]) -> Option<Vec<u8>> {
    #[cfg(target_os = "windows")]
    {
        if app_ids.is_empty() {
            return None;
        }
        let ids_json: Vec<String> = app_ids
            .iter()
            .map(|id| format!("{{\"appid\":{}}}", id))
            .collect();
        let input_json = format!(
            "{{\"ids\":[{}],\"context\":{{\"language\":\"english\",\"country_code\":\"US\"}},\"data_request\":{{\"include_assets\":true}}}}",
            ids_json.join(",")
        );
        let path = format!(
            "/IStoreBrowseService/GetItems/v1/?input_json={}",
            cr_common::http::url_encode(&input_json)
        );
        match cr_common::http::https_request_with_timeout(
            "GET",
            "api.steampowered.com",
            &path,
            &[],
            &[],
            STORE_BROWSE_TIMEOUT_MS,
        ) {
            Some((200, body)) => Some(body),
            Some((429, _)) | None => {
                trip_store_api_backoff();
                None
            }
            Some(_) => None,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = app_ids;
        None
    }
}

pub(crate) fn resolve_steam_media_batch_with_fetcher<F>(
    app_ids: &[u32],
    force_refresh: bool,
    media_cache_path: &Path,
    names_cache_path: Option<&Path>,
    mut fetcher: F,
) -> HashMap<u32, AppMediaCacheEntry>
where
    F: FnMut(&[u32]) -> Option<Vec<u8>>,
{
    let mut seen: HashSet<u32> = HashSet::new();
    let mut valid_ids: Vec<u32> = Vec::new();
    for &id in app_ids {
        if !is_system_app_id(id) && seen.insert(id) {
            valid_ids.push(id);
        }
    }
    if valid_ids.is_empty() {
        return HashMap::new();
    }

    let mut cache = load_app_media_cache_from_path(media_cache_path);

    let missing_ids: Vec<u32> = if force_refresh {
        STORE_API_BACKOFF_UNTIL.store(0, Ordering::Relaxed);
        valid_ids.clone()
    } else {
        valid_ids
            .iter()
            .copied()
            .filter(|id| match cache.get(id) {
                None => true,
                Some(entry) => {
                    entry.cover_url.is_none()
                        && entry.hero_url.is_none()
                        && entry.header_url.is_none()
                }
            })
            .collect()
    };

    if !missing_ids.is_empty() {
        let mut newly_resolved: HashMap<u32, AppMediaCacheEntry> = HashMap::new();
        let mut cache_dirty = false;

        for chunk in missing_ids.chunks(STORE_BROWSE_BATCH_SIZE) {
            if is_store_api_in_backoff() {
                break;
            }
            if let Some(bytes) = fetcher(chunk) {
                let now_ts = current_unix_secs();
                let parsed = parse_store_browse_response(&bytes, now_ts);
                for (id, incoming) in parsed {
                    let merged = if let Some(existing) = cache.get(&id) {
                        AppMediaCacheEntry {
                            app_id: id,
                            name: incoming.name.clone().or_else(|| existing.name.clone()),
                            cover_url: incoming
                                .cover_url
                                .clone()
                                .or_else(|| existing.cover_url.clone()),
                            hero_url: incoming
                                .hero_url
                                .clone()
                                .or_else(|| existing.hero_url.clone()),
                            header_url: incoming
                                .header_url
                                .clone()
                                .or_else(|| existing.header_url.clone()),
                            updated_at_ts: incoming.updated_at_ts,
                        }
                    } else {
                        incoming
                    };
                    newly_resolved.insert(id, merged.clone());
                    cache.insert(id, merged);
                    cache_dirty = true;
                }
            }
        }

        if cache_dirty {
            save_app_media_cache_to_path(media_cache_path, &cache);
            persist_resolved_names_batch(names_cache_path, &newly_resolved);
        }
    }

    let mut result: HashMap<u32, AppMediaCacheEntry> = HashMap::new();
    for id in valid_ids {
        if let Some(entry) = cache.get(&id) {
            result.insert(id, entry.clone());
        }
    }
    result
}

pub(crate) fn resolve_steam_media_batch_impl(
    app_ids: &[u32],
    force_refresh: bool,
) -> HashMap<u32, AppMediaCacheEntry> {
    let lock = APP_MEDIA_CACHE_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let media_path = get_app_media_cache_path();
    resolve_steam_media_batch_with_fetcher(
        app_ids,
        force_refresh,
        &media_path,
        None,
        fetch_steam_store_browse_chunk,
    )
}

pub(crate) fn resolve_single_app_media_url(app_id: u32, kind: &str) -> Option<String> {
    if is_system_app_id(app_id) {
        return None;
    }
    let resolved = resolve_steam_media_batch_impl(&[app_id], false);
    let entry = resolved.get(&app_id)?;
    match kind {
        "vertical" => entry.cover_url.clone(),
        "hero" => entry.hero_url.clone(),
        "horizontal" => entry.header_url.clone(),
        _ => None,
    }
}

pub(crate) fn scan_installed_steam_apps(steam_path: &Path) -> HashMap<u32, Option<String>> {
    let libraries = get_steam_library_folders(steam_path);
    let mut installed: HashMap<u32, Option<String>> = HashMap::new();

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
                            let parsed_name = read_game_name_from_manifest(&entry.path())
                                .map(|n| n.trim().to_string())
                                .filter(|n| !is_placeholder_app_name(app_id, n));

                            installed
                                .entry(app_id)
                                .and_modify(|existing| {
                                    if existing.is_none() && parsed_name.is_some() {
                                        *existing = parsed_name.clone();
                                    }
                                })
                                .or_insert(parsed_name);
                        }
                    }
                }
            }
        }
    }

    installed
}

pub(crate) fn get_hidden_games_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(appdata).join("ChronoKeep");
        let _ = fs::create_dir_all(&p);
        return p.join("hidden_games.json");
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            return parent.join("hidden_games.json");
        }
    }
    PathBuf::from("hidden_games.json")
}

fn clean_hidden_game_name(app_id: u32, name: Option<String>) -> Option<String> {
    name.and_then(|n| {
        let trimmed = n.trim();
        if is_placeholder_app_name(app_id, trimmed) {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn sanitize_hidden_games(games: Vec<HiddenGameEntryDto>) -> Vec<HiddenGameEntryDto> {
    let mut by_id: HashMap<u32, HiddenGameEntryDto> = HashMap::new();
    for entry in games {
        if is_system_app_id(entry.app_id) {
            continue;
        }
        let clean_name = clean_hidden_game_name(entry.app_id, entry.name);
        by_id
            .entry(entry.app_id)
            .and_modify(|existing| {
                if entry.hidden_at_ts >= existing.hidden_at_ts {
                    existing.hidden_at_ts = entry.hidden_at_ts;
                    if clean_name.is_some() {
                        existing.name = clean_name.clone();
                    }
                } else if existing.name.is_none() && clean_name.is_some() {
                    existing.name = clean_name.clone();
                }
            })
            .or_insert(HiddenGameEntryDto {
                app_id: entry.app_id,
                name: clean_name,
                hidden_at_ts: entry.hidden_at_ts,
            });
    }

    let mut list: Vec<HiddenGameEntryDto> = by_id.into_values().collect();
    list.sort_by(|a, b| {
        b.hidden_at_ts
            .cmp(&a.hidden_at_ts)
            .then_with(|| a.app_id.cmp(&b.app_id))
    });
    list
}

pub(crate) fn load_hidden_games_from_path(path: &Path) -> Vec<HiddenGameEntryDto> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    if let Ok(file) = serde_json::from_str::<HiddenGamesFile>(&content) {
        return sanitize_hidden_games(file.games);
    }
    if let Ok(arr) = serde_json::from_str::<Vec<HiddenGameEntryDto>>(&content) {
        return sanitize_hidden_games(arr);
    }
    Vec::new()
}

pub(crate) fn save_hidden_games_to_path(
    path: &Path,
    games: &[HiddenGameEntryDto],
) -> std::io::Result<()> {
    let sanitized = sanitize_hidden_games(games.to_vec());
    let payload = HiddenGamesFile {
        version: HIDDEN_GAMES_SCHEMA_VERSION,
        games: sanitized,
    };

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let content = serde_json::to_string_pretty(&payload)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;

    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let tmp_path = PathBuf::from(tmp_name);

    match fs::write(&tmp_path, &content) {
        Ok(()) => {
            if fs::rename(&tmp_path, path).is_err() {
                let _ = fs::remove_file(&tmp_path);
                fs::write(path, &content)?;
            }
            Ok(())
        }
        Err(_) => {
            let _ = fs::remove_file(&tmp_path);
            fs::write(path, &content)
        }
    }
}

fn format_hidden_games_io_error(err: &std::io::Error) -> String {
    let lang = crate::i18n::current_lang(None);
    if lang.is_pt() {
        format!("Falha ao salvar a lista de jogos ignorados: {}", err)
    } else {
        format!("Failed to save hidden games list: {}", err)
    }
}

pub(crate) fn hide_game_in_path(
    path: &Path,
    app_id: u32,
    name: Option<String>,
    now_ts: u64,
) -> Result<Vec<HiddenGameEntryDto>, String> {
    if is_system_app_id(app_id) {
        let lang = crate::i18n::current_lang(None);
        return Err(if lang.is_pt() {
            format!(
                "Não é possível ocultar o AppID de sistema da Steam ({}).",
                app_id
            )
        } else {
            format!("Cannot hide internal Steam system AppID ({}).", app_id)
        });
    }

    let mut games = load_hidden_games_from_path(path);
    let clean_name = clean_hidden_game_name(app_id, name);

    if let Some(existing) = games.iter_mut().find(|g| g.app_id == app_id) {
        if let Some(valid) = clean_name {
            existing.name = Some(valid);
        }
        if now_ts > existing.hidden_at_ts {
            existing.hidden_at_ts = now_ts;
        }
    } else {
        games.push(HiddenGameEntryDto {
            app_id,
            name: clean_name,
            hidden_at_ts: now_ts,
        });
    }

    let sanitized = sanitize_hidden_games(games);
    save_hidden_games_to_path(path, &sanitized).map_err(|e| format_hidden_games_io_error(&e))?;
    Ok(sanitized)
}

pub(crate) fn unhide_game_in_path(
    path: &Path,
    app_id: u32,
) -> Result<Vec<HiddenGameEntryDto>, String> {
    let mut games = load_hidden_games_from_path(path);
    games.retain(|g| g.app_id != app_id);
    let sanitized = sanitize_hidden_games(games);
    save_hidden_games_to_path(path, &sanitized).map_err(|e| format_hidden_games_io_error(&e))?;
    Ok(sanitized)
}

pub(crate) fn unhide_all_games_in_path(path: &Path) -> Result<Vec<HiddenGameEntryDto>, String> {
    save_hidden_games_to_path(path, &[]).map_err(|e| format_hidden_games_io_error(&e))?;
    Ok(Vec::new())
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

    // 2. Installed Steam games via appmanifest_*.acf across all Steam libraries
    let installed_apps = scan_installed_steam_apps(steam_path);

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
    for &app_id in installed_apps.keys() {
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

    // 6. Read name and media caches once (zero network)
    let cache = load_app_names_cache();
    let media_cache = load_app_media_cache();

    // 7. Assemble lightweight DTOs (zero Base64 images, zero recursive save scans)
    let mut catalog: Vec<GameCatalogItemDto> = Vec::with_capacity(all_app_ids.len());
    for app_id in all_app_ids {
        let media_entry = media_cache.get(&app_id);
        let is_installed = installed_apps.contains_key(&app_id);
        let name = installed_apps
            .get(&app_id)
            .and_then(|n| n.as_ref())
            .cloned()
            .or_else(|| {
                cache
                    .get(&app_id)
                    .filter(|n| !is_placeholder_app_name(app_id, n))
                    .cloned()
            })
            .or_else(|| {
                media_entry
                    .and_then(|m| m.name.as_ref())
                    .filter(|n| !is_placeholder_app_name(app_id, n))
                    .cloned()
            })
            .unwrap_or_else(|| format!("AppID {}", app_id));
        let name_resolved = !is_placeholder_app_name(app_id, &name);

        let (origin, origin_label) = if let Some(&tool_name) = tool_apps.get(&app_id) {
            ("tools".to_string(), tool_name.to_string())
        } else if vault_apps.contains(&app_id) && !is_installed {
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

        let cover_url = media_entry
            .and_then(|m| m.cover_url.clone())
            .unwrap_or_else(|| {
                format!(
                    "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/library_600x900.jpg",
                    app_id
                )
            });
        let hero_url = media_entry
            .and_then(|m| m.hero_url.clone())
            .unwrap_or_else(|| {
                format!(
                    "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/library_hero.jpg",
                    app_id
                )
            });
        let header_url = media_entry
            .and_then(|m| m.header_url.clone())
            .unwrap_or_else(|| {
                format!(
                    "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/header.jpg",
                    app_id
                )
            });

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
            is_installed,
            original_save_exists: None,
            original_save_path: None,
            original_save_kind: None,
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
            original_save_exists: Some(false),
            original_save_path: None,
            original_save_kind: Some("unknown".to_string()),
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
    let media_cache = load_app_media_cache();
    let media_entry = media_cache.get(&app_id);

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

        // 2b-bis. Local app_media_cache.json
        if !name_resolved {
            if let Some(cached_media_name) = media_entry
                .and_then(|m| m.name.as_deref())
                .filter(|n| !is_placeholder_app_name(app_id, n))
            {
                persist_single_resolved_name(app_id, cached_media_name);
                resolved_name = Some(cached_media_name.to_string());
                name_resolved = true;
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

    // 3. Local appcache/librarycache images with app_media_cache fallback (hero only when include_hero == true)
    let cover_url = find_local_appcache_image(steam_path, app_id, "library_600x900.jpg")
        .or_else(|| find_local_appcache_image(steam_path, app_id, "library_600x900_2x.jpg"))
        .or_else(|| find_local_appcache_image(steam_path, app_id, "library_capsule.jpg"))
        .or_else(|| media_entry.and_then(|m| m.cover_url.clone()));
    let header_url = find_local_appcache_image(steam_path, app_id, "library_header.jpg")
        .or_else(|| find_local_appcache_image(steam_path, app_id, "header.jpg"))
        .or_else(|| media_entry.and_then(|m| m.header_url.clone()));
    let hero_url = if include_hero {
        find_local_appcache_image(steam_path, app_id, "library_hero.jpg")
            .or_else(|| media_entry.and_then(|m| m.hero_url.clone()))
    } else {
        None
    };

    let orig_loc = crate::save_location::resolve_original_save_location_with_env(
        app_id,
        if effective_account > 0 {
            Some(effective_account)
        } else {
            None
        },
        steam_path,
        vault_path,
        &crate::save_location::OsFolderEnv::from_system(),
        false,
    );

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
        original_save_exists: Some(orig_loc.exists),
        original_save_path: orig_loc.path,
        original_save_kind: Some(orig_loc.kind),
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
        original_save_exists: Some(false),
        original_save_path: None,
        original_save_kind: Some("unknown".to_string()),
    })
}

#[tauri::command]
pub async fn resolve_steam_media_batch(
    app_ids: Vec<u32>,
    force_refresh: Option<bool>,
) -> HashMap<u32, AppMediaCacheEntry> {
    tauri::async_runtime::spawn_blocking(move || {
        resolve_steam_media_batch_impl(&app_ids, force_refresh.unwrap_or(false))
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
pub async fn get_hidden_games() -> Vec<HiddenGameEntryDto> {
    tauri::async_runtime::spawn_blocking(|| {
        let lock = HIDDEN_GAMES_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let path = get_hidden_games_path();
        load_hidden_games_from_path(&path)
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
pub async fn hide_game(
    app_id: u32,
    name: Option<String>,
) -> Result<Vec<HiddenGameEntryDto>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let lock = HIDDEN_GAMES_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let path = get_hidden_games_path();
        hide_game_in_path(&path, app_id, name, current_unix_secs())
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()))
}

#[tauri::command]
pub async fn unhide_game(app_id: u32) -> Result<Vec<HiddenGameEntryDto>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let lock = HIDDEN_GAMES_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let path = get_hidden_games_path();
        unhide_game_in_path(&path, app_id)
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()))
}

#[tauri::command]
pub async fn unhide_all_games() -> Result<Vec<HiddenGameEntryDto>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let lock = HIDDEN_GAMES_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let path = get_hidden_games_path();
        unhide_all_games_in_path(&path)
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()))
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
            is_installed: true,
            original_save_exists: None,
            original_save_path: None,
            original_save_kind: None,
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
        assert!(!managed.is_installed);

        let official = res.games.iter().find(|g| g.app_id == 292030).unwrap();
        assert_eq!(official.origin, "official");
        assert_eq!(official.name, "The Witcher 3");
        assert!(official.name_resolved);
        assert!(!official.saves_loaded);
        assert!(official.is_installed);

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
        assert!(!restored.is_installed);

        let official = res.games.iter().find(|g| g.app_id == 292030).unwrap();
        assert_eq!(
            official.origin, "official",
            "installed official Steam game with appmanifest_*.acf must remain official"
        );
        assert!(official.is_installed);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_parse_store_browse_response_extracts_hashed_assets_and_filters_system_ids() {
        let payload = br#"{
            "response": {
                "store_items": [
                    {
                        "appid": 3669870,
                        "name": "CONTROL Resonant",
                        "assets": {
                            "asset_url_format": "steam/apps/3669870/${FILENAME}",
                            "library_capsule": "a1b2c3d4/library_capsule.jpg",
                            "library_capsule_2x": "a1b2c3d4/library_capsule_2x.jpg",
                            "library_hero": "e5f60718/library_hero.jpg",
                            "library_hero_2x": "e5f60718/library_hero_2x.jpg",
                            "header": "99887766/header.jpg"
                        }
                    },
                    {
                        "appid": 1245620,
                        "name": "ELDEN RING",
                        "assets": {
                            "asset_url_format": "steam/apps/1245620/${FILENAME}",
                            "library_capsule": "library_capsule.jpg",
                            "library_hero_2x": "library_hero_2x.jpg",
                            "header": "header.jpg"
                        }
                    },
                    {
                        "appid": 241100,
                        "name": "Steam Controller Configs",
                        "assets": {
                            "asset_url_format": "steam/apps/241100/${FILENAME}",
                            "library_capsule_2x": "sys/library_capsule_2x.jpg"
                        }
                    }
                ]
            }
        }"#;

        let parsed = parse_store_browse_response(payload, 1766800000);
        assert!(
            !parsed.contains_key(&241100),
            "system AppID 241100 must be filtered out"
        );
        assert_eq!(parsed.len(), 2);

        let control = parsed
            .get(&3669870)
            .expect("CONTROL Resonant (3669870) must be parsed");
        assert_eq!(control.name.as_deref(), Some("CONTROL Resonant"));
        assert_eq!(
            control.cover_url.as_deref(),
            Some("https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/3669870/a1b2c3d4/library_capsule_2x.jpg")
        );
        assert_eq!(
            control.hero_url.as_deref(),
            Some("https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/3669870/e5f60718/library_hero.jpg")
        );
        assert_eq!(
            control.header_url.as_deref(),
            Some("https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/3669870/99887766/header.jpg")
        );
        assert_eq!(control.updated_at_ts, 1766800000);

        let elden = parsed
            .get(&1245620)
            .expect("ELDEN RING (1245620) must be parsed");
        assert_eq!(
            elden.cover_url.as_deref(),
            Some("https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/1245620/library_capsule.jpg")
        );
        assert_eq!(
            elden.hero_url.as_deref(),
            Some("https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/1245620/library_hero_2x.jpg")
        );
    }

    #[test]
    fn test_resolve_steam_media_batch_uses_cache_chunks_30_and_syncs_names_cache() {
        let root = make_temp_test_dir("media_batch");
        let media_path = root.join("app_media_cache.json");
        let names_path = root.join("app_names_cache.json");

        // Create 35 valid AppIDs + 1 system AppID (241100) + 1 duplicate
        let mut req_ids: Vec<u32> = (100001..=100035).collect();
        req_ids.push(241100);
        req_ids.push(100001);

        let mut chunk_sizes: Vec<usize> = Vec::new();
        let make_response_for_chunk = |ids: &[u32], suffix: &str| -> Vec<u8> {
            let items: Vec<serde_json::Value> = ids
                .iter()
                .map(|&id| {
                    serde_json::json!({
                        "appid": id,
                        "name": format!("Game {} {}", id, suffix),
                        "assets": {
                            "asset_url_format": format!("steam/apps/{}/${{FILENAME}}", id),
                            "library_capsule_2x": format!("h{}/library_capsule_2x.jpg", suffix),
                            "library_hero": format!("h{}/library_hero.jpg", suffix),
                            "header": format!("h{}/header.jpg", suffix),
                        }
                    })
                })
                .collect();
            serde_json::to_vec(&serde_json::json!({
                "response": { "store_items": items }
            }))
            .unwrap()
        };

        // 1. Cold fetch: 35 IDs -> 2 chunks (30 + 5), writes media cache & syncs names cache
        let first = resolve_steam_media_batch_with_fetcher(
            &req_ids,
            false,
            &media_path,
            Some(&names_path),
            |chunk| {
                chunk_sizes.push(chunk.len());
                Some(make_response_for_chunk(chunk, "v1"))
            },
        );
        assert_eq!(chunk_sizes, vec![30, 5], "must batch in chunks of 30");
        assert_eq!(first.len(), 35);
        assert!(!first.contains_key(&241100));
        assert!(media_path.is_file(), "app_media_cache.json must be persisted");
        assert!(names_path.is_file(), "app_names_cache.json must be synced");

        let persisted_names: HashMap<u32, String> =
            serde_json::from_str(&fs::read_to_string(&names_path).unwrap()).unwrap();
        assert_eq!(
            persisted_names.get(&100001).map(String::as_str),
            Some("Game 100001 v1")
        );
        assert_eq!(persisted_names.len(), 35);

        // 2. Warm fetch (force_refresh = false): 0 fetcher calls
        let mut warm_calls = 0usize;
        let second = resolve_steam_media_batch_with_fetcher(
            &req_ids,
            false,
            &media_path,
            Some(&names_path),
            |_chunk| {
                warm_calls += 1;
                None
            },
        );
        assert_eq!(warm_calls, 0, "cache hit must perform 0 network fetches");
        assert_eq!(second.len(), 35);
        assert_eq!(
            second.get(&100035).and_then(|e| e.name.as_deref()),
            Some("Game 100035 v1")
        );

        // 3. Forced refresh (force_refresh = true): re-queries all valid IDs and updates caches
        let mut forced_chunks: Vec<usize> = Vec::new();
        let third = resolve_steam_media_batch_with_fetcher(
            &[100001, 100035],
            true,
            &media_path,
            Some(&names_path),
            |chunk| {
                forced_chunks.push(chunk.len());
                Some(make_response_for_chunk(chunk, "v2"))
            },
        );
        assert_eq!(forced_chunks, vec![2]);
        assert_eq!(
            third.get(&100001).and_then(|e| e.name.as_deref()),
            Some("Game 100001 v2")
        );
        assert!(
            third
                .get(&100001)
                .and_then(|e| e.cover_url.as_deref())
                .unwrap_or("")
                .contains("hv2/library_capsule_2x.jpg")
        );

        let updated_names: HashMap<u32, String> =
            serde_json::from_str(&fs::read_to_string(&names_path).unwrap()).unwrap();
        assert_eq!(
            updated_names.get(&100001).map(String::as_str),
            Some("Game 100001 v2")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_scan_installed_steam_apps_reads_primary_and_secondary_libraries_and_filters_system_ids()
    {
        let root = make_temp_test_dir("scan_installed_libs");
        let steam_dir = root.join("steam");
        let secondary_a = root.join("lib_secondary_a");
        let secondary_b = root.join("lib_secondary_b");

        fs::create_dir_all(steam_dir.join("steamapps")).unwrap();
        fs::create_dir_all(steam_dir.join("config")).unwrap();
        fs::create_dir_all(secondary_a.join("steamapps")).unwrap();
        fs::create_dir_all(secondary_b.join("steamapps")).unwrap();

        let escaped_a = secondary_a.to_string_lossy().replace('\\', "\\\\");
        let escaped_b = secondary_b.to_string_lossy().replace('\\', "\\\\");

        // Primary libraryfolders.vdf in steamapps/
        fs::write(
            steam_dir.join("steamapps").join("libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
                escaped_a
            ),
        )
        .unwrap();

        // Secondary libraryfolders.vdf in config/ (also includes duplicate of secondary_a to verify dedup)
        fs::write(
            steam_dir.join("config").join("libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"2\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
                escaped_a, escaped_b
            ),
        )
        .unwrap();

        // Primary library: valid named game + system AppID 7
        fs::write(
            steam_dir.join("steamapps").join("appmanifest_292030.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"292030\"\n\t\"name\"\t\"The Witcher 3\"\n}\n",
        )
        .unwrap();
        fs::write(
            steam_dir.join("steamapps").join("appmanifest_7.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"7\"\n\t\"name\"\t\"Steam Client\"\n}\n",
        )
        .unwrap();

        // Secondary A: valid named game + system AppID 241100
        fs::write(
            secondary_a.join("steamapps").join("appmanifest_1245620.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"1245620\"\n\t\"name\"\t\"ELDEN RING\"\n}\n",
        )
        .unwrap();
        fs::write(
            secondary_a.join("steamapps").join("appmanifest_241100.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"241100\"\n\t\"name\"\t\"Steam Controller\"\n}\n",
        )
        .unwrap();

        // Secondary B: valid installed .acf WITHOUT "name" field
        fs::write(
            secondary_b.join("steamapps").join("appmanifest_814380.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"814380\"\n\t\"StateFlags\"\t\"4\"\n}\n",
        )
        .unwrap();

        let installed = scan_installed_steam_apps(&steam_dir);

        assert_eq!(installed.len(), 3);
        assert_eq!(
            installed.get(&292030).and_then(|o| o.as_deref()),
            Some("The Witcher 3")
        );
        assert_eq!(
            installed.get(&1245620).and_then(|o| o.as_deref()),
            Some("ELDEN RING")
        );
        assert_eq!(installed.get(&814380), Some(&None));
        assert!(!installed.contains_key(&7));
        assert!(!installed.contains_key(&241100));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_discover_games_fast_sets_is_installed_true_only_for_acf_installed_games() {
        let root = make_temp_test_dir("discover_is_installed");
        let steam_dir = root.join("steam");
        let secondary_lib = root.join("steam_lib_d");
        let vault_dir = root.join("vault");
        let acct_id: u32 = 777888;

        fs::create_dir_all(steam_dir.join("steamapps")).unwrap();
        fs::create_dir_all(secondary_lib.join("steamapps")).unwrap();
        fs::create_dir_all(steam_dir.join("config").join("stplug-in")).unwrap();

        let escaped_lib = secondary_lib.to_string_lossy().replace('\\', "\\\\");
        fs::write(
            steam_dir.join("steamapps").join("libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
                escaped_lib
            ),
        )
        .unwrap();

        // (a) Tools installed (stplug-in/1245620.lua + appmanifest_1245620.acf in secondary library)
        fs::write(
            steam_dir.join("config").join("stplug-in").join("1245620.lua"),
            "-- elden ring",
        )
        .unwrap();
        fs::write(
            secondary_lib
                .join("steamapps")
                .join("appmanifest_1245620.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"1245620\"\n\t\"name\"\t\"ELDEN RING\"\n}\n",
        )
        .unwrap();

        // (b) Tools NOT installed (stplug-in/1091500.lua without .acf)
        fs::write(
            steam_dir.join("config").join("stplug-in").join("1091500.lua"),
            "-- cyberpunk",
        )
        .unwrap();

        // (c) Official installed (appmanifest_292030.acf in primary library)
        fs::write(
            steam_dir.join("steamapps").join("appmanifest_292030.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"292030\"\n\t\"name\"\t\"The Witcher 3\"\n}\n",
        )
        .unwrap();

        // (d) Historical game only in userdata/remote without .acf (570)
        let remote_570 = steam_dir
            .join("userdata")
            .join(acct_id.to_string())
            .join("570")
            .join("remote");
        fs::create_dir_all(&remote_570).unwrap();
        fs::write(remote_570.join("cfg.dat"), b"dota").unwrap();

        // (e) Game only in Vault without .acf (413150)
        let vault_413150 = vault_dir
            .join(acct_id.to_string())
            .join("413150")
            .join("files");
        fs::create_dir_all(&vault_413150).unwrap();
        fs::write(vault_413150.join("farm.sav"), b"stardew").unwrap();

        let res = discover_games_fast_impl(&steam_dir, &vault_dir, Some(acct_id));

        let by_id = |id: u32| {
            res.games
                .iter()
                .find(|g| g.app_id == id)
                .unwrap_or_else(|| panic!("expected app_id {} in catalog", id))
        };

        assert!(by_id(1245620).is_installed);
        assert_eq!(by_id(1245620).origin, "tools");
        assert!(by_id(292030).is_installed);
        assert_eq!(by_id(292030).origin, "official");
        assert!(!by_id(1091500).is_installed);
        assert!(!by_id(570).is_installed);
        assert!(!by_id(413150).is_installed);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_hidden_games_hide_unhide_and_unhide_all_persist_atomically() {
        let root = make_temp_test_dir("hidden_persist");
        let hidden_path = root.join("hidden_games.json");
        let tmp_path = root.join("hidden_games.json.tmp");

        // 1. Hide with placeholder name -> stored with name: None
        let after_first =
            hide_game_in_path(&hidden_path, 1245620, Some("AppID 1245620".to_string()), 1000)
                .unwrap();
        assert_eq!(after_first.len(), 1);
        assert_eq!(after_first[0].app_id, 1245620);
        assert_eq!(after_first[0].name, None);
        assert!(!tmp_path.exists(), "no residual .tmp file must remain");

        // 2. Idempotent hide with real name -> updates name without duplicating entry
        let after_update =
            hide_game_in_path(&hidden_path, 1245620, Some("ELDEN RING".to_string()), 1050).unwrap();
        assert_eq!(after_update.len(), 1);
        assert_eq!(after_update[0].name.as_deref(), Some("ELDEN RING"));

        // 3. Idempotent hide with None -> preserves existing valid name
        let after_keep = hide_game_in_path(&hidden_path, 1245620, None, 1060).unwrap();
        assert_eq!(after_keep.len(), 1);
        assert_eq!(after_keep[0].name.as_deref(), Some("ELDEN RING"));

        // 4. Hide second game & reload from disk
        let _ = hide_game_in_path(&hidden_path, 292030, Some("The Witcher 3".to_string()), 2000)
            .unwrap();
        let reloaded = load_hidden_games_from_path(&hidden_path);
        assert_eq!(reloaded.len(), 2);
        assert_eq!(reloaded[0].app_id, 292030);
        assert_eq!(reloaded[1].app_id, 1245620);
        assert!(!tmp_path.exists());

        // 5. Unhide individual
        let after_unhide = unhide_game_in_path(&hidden_path, 1245620).unwrap();
        assert_eq!(after_unhide.len(), 1);
        assert_eq!(after_unhide[0].app_id, 292030);
        assert_eq!(load_hidden_games_from_path(&hidden_path).len(), 1);
        assert!(!tmp_path.exists());

        // 6. Unhide all
        let after_all = unhide_all_games_in_path(&hidden_path).unwrap();
        assert!(after_all.is_empty());
        assert!(load_hidden_games_from_path(&hidden_path).is_empty());
        assert!(!tmp_path.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_hidden_games_rejects_system_app_ids_and_recovers_from_corrupted_json() {
        let root = make_temp_test_dir("hidden_sys_corrupt");
        let hidden_path = root.join("hidden_games.json");

        // Missing file recovers safely to empty list
        assert!(load_hidden_games_from_path(&hidden_path).is_empty());

        // System AppIDs must be rejected
        for sys_id in [0u32, 7, 760, 241100, 241300] {
            let res = hide_game_in_path(&hidden_path, sys_id, Some("System".to_string()), 1000);
            assert!(
                res.is_err(),
                "system AppID {} must be rejected by hide_game_in_path",
                sys_id
            );
        }

        // Corrupted JSON recovers safely to empty list
        fs::write(&hidden_path, "{ not valid json !!!").unwrap();
        assert!(load_hidden_games_from_path(&hidden_path).is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_hidden_games_persistence_never_touches_chronokeep_ini() {
        let root = make_temp_test_dir("hidden_ini_isolation");
        let ini_path = root.join("chronokeep.ini");
        let hidden_path = root.join("hidden_games.json");
        let original_ini = b"[general]\nlanguage = pt-BR\n[sync]\nenabled = true\n";

        fs::write(&ini_path, original_ini).unwrap();

        let _ = hide_game_in_path(&hidden_path, 1245620, Some("ELDEN RING".to_string()), 1000)
            .unwrap();
        let _ = hide_game_in_path(&hidden_path, 292030, Some("The Witcher 3".to_string()), 2000)
            .unwrap();
        let _ = unhide_game_in_path(&hidden_path, 1245620).unwrap();
        let _ = unhide_all_games_in_path(&hidden_path).unwrap();

        let current_ini = fs::read(&ini_path).unwrap();
        assert_eq!(
            current_ini.as_slice(),
            original_ini,
            "chronokeep.ini must remain byte-for-byte untouched"
        );

        let _ = fs::remove_dir_all(&root);
    }

    // S-11 (AC-05, AC-06, AC-09): enrich_game_item_impl populates original_save_exists / path / kind
    #[test]
    fn test_enrich_game_item_populates_original_save_location() {
        let root = make_temp_test_dir("enrich_orig_save");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let acct = 123456u32;

        // Game with existing userdata/remote folder
        let remote_existing = steam_dir
            .join("userdata")
            .join(acct.to_string())
            .join("550001")
            .join("remote");
        fs::create_dir_all(&remote_existing).unwrap();
        fs::write(remote_existing.join("slot.sav"), b"save_data").unwrap();

        let patch_existing =
            enrich_game_item_impl(550001, acct, false, false, &steam_dir, &vault_dir);
        assert_eq!(patch_existing.original_save_exists, Some(true));
        assert_eq!(
            patch_existing.original_save_path.as_deref(),
            Some(remote_existing.to_string_lossy().as_ref())
        );
        assert_eq!(
            patch_existing.original_save_kind.as_deref(),
            Some("steam_userdata")
        );

        // Game without original save folder on disk
        let patch_missing =
            enrich_game_item_impl(550002, acct, false, false, &steam_dir, &vault_dir);
        assert_eq!(patch_missing.original_save_exists, Some(false));
        assert_eq!(patch_missing.original_save_path, None);

        let _ = fs::remove_dir_all(&root);
    }
}
