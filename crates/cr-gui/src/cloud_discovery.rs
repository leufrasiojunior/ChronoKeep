//! Async Google Drive cloud game & save discovery, detailed cloud-vs-local save inspection,
//! and atomic on-demand restore to the Local Vault.

use crate::commands::{
    is_system_app_id, load_app_names_cache, load_preferred_steam_dir, resolve_target_steam_account,
};
use crate::games_catalog::is_placeholder_app_name;
use cr_common::config::detect_default_vault_dir;
use cr_common::fs_utils::{collect_files_recursive, format_size};
use cr_common::gdrive::{
    clear_folder_cache, download_drive_file_status_with_options,
    get_access_token_checked, get_access_token_checked_with_options,
    hydrate_folder_cache_from_snapshot, is_rate_limited_diagnostic,
    list_all_drive_items_status_with_options, parse_rfc3339_to_unix_secs, DriveFileItem,
    DriveListStatus, DriveRequestOptions, DriveSnapshotItem, DriveTokenStatus,
};
use cr_common::http::extract_json_str;
use cr_common::manifest::{parse_manifest, serialize_manifest, ManifestData, ManifestFileRecord};
use cr_proto::cloud_messages::{sanitize_rel_path, split_root_token};
use cr_proto::sha1::{sha1_digest, to_hex};
use cr_proto::sha256::sha256_hex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[allow(dead_code)]
const MAX_CLOUD_DISCOVERY_WORKERS: usize = 2;
const MAX_CLOUD_RECURSION_DEPTH: usize = 10;

pub(crate) fn current_global_rate_limit_ms() -> Option<u64> {
    let rem = cr_common::gdrive_rate_limit::remaining_pause_ms();
    if rem > 0 {
        Some(rem)
    } else {
        None
    }
}

pub(crate) fn rate_limit_pause_message(is_pt: bool, rem_ms: u64) -> String {
    let secs = rem_ms.div_ceil(1_000).max(1);
    if is_pt {
        format!(
            "O Google Drive solicitou uma pausa temporária por limite de taxa. Retomando automaticamente em {}s.",
            secs
        )
    } else {
        format!(
            "Google Drive requested a temporary rate-limit pause. Resuming automatically in {}s.",
            secs
        )
    }
}
const CLOUD_CACHE_TTL_SECS: u64 = 300;
const CLOUD_DISCOVERY_RESULT_TTL_SECS: u64 = 45;
const CLOUD_CATALOG_CACHE_SCHEMA_VERSION: u32 = 1;
const DRIVE_FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const UI_DRIVE_OPTS: DriveRequestOptions = DriveRequestOptions::interactive();

static CLOUD_CATALOG_CACHE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static GUI_CLOUD_INSPECT_GATE: OnceLock<Mutex<()>> = OnceLock::new();

fn cloud_catalog_cache_lock() -> &'static Mutex<()> {
    CLOUD_CATALOG_CACHE_LOCK.get_or_init(|| Mutex::new(()))
}

pub(crate) fn gui_cloud_inspect_gate() -> &'static Mutex<()> {
    GUI_CLOUD_INSPECT_GATE.get_or_init(|| Mutex::new(()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CloudStatsDescriptor {
    pub account_id: u32,
    pub app_id: u32,
    pub folder_id: String,
    pub has_stats: bool,
    pub stats_file_id: Option<String>,
    pub stats_md5: Option<String>,
    pub stats_modified_ts: Option<u64>,
    pub stats_meta_checked: bool,
}

fn rate_limit_cooldown_diagnostic(rem_ms: u64) -> String {
    format!(
        "rate_limit_cooldown retry_after={}s",
        rem_ms.div_ceil(1_000).max(1)
    )
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PersistedCloudCatalogItem {
    pub account_id: u32,
    pub app_id: u32,
    pub folder_id: String,
    pub details_loaded: bool,
    pub change_number: u64,
    pub has_manifest: bool,
    #[serde(default)]
    pub manifest_md5: Option<String>,
    pub last_sync_ts: Option<u64>,
    pub files: Vec<CloudSaveFileDto>,
    pub inspected_at_ts: Option<u64>,
    #[serde(default)]
    pub has_stats: bool,
    #[serde(default)]
    pub stats_file_id: Option<String>,
    #[serde(default)]
    pub stats_md5: Option<String>,
    #[serde(default)]
    pub stats_modified_ts: Option<u64>,
    #[serde(default)]
    pub stats_meta_checked: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PersistedCloudCatalogCache {
    pub schema_version: u32,
    pub account_fingerprint: String,
    pub updated_at_ts: u64,
    pub active_local_account: u32,
    pub accounts_found: Vec<u32>,
    pub multiple_accounts: bool,
    pub items: Vec<PersistedCloudCatalogItem>,
}

pub(crate) fn get_cloud_catalog_cache_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(appdata).join("ChronoKeep");
        let _ = fs::create_dir_all(&p);
        return p.join("cloud_catalog_cache.json");
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            return parent.join("cloud_catalog_cache.json");
        }
    }
    PathBuf::from("cloud_catalog_cache.json")
}

pub(crate) fn compute_account_fingerprint(token_path: &Path) -> Option<String> {
    let content = fs::read_to_string(token_path).ok()?;
    let refresh_token = extract_json_str(&content, "refresh_token")?;
    let trimmed = refresh_token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digest = sha256_hex(trimmed.as_bytes());
    Some(digest.chars().take(16).collect())
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn load_persisted_cloud_cache_from_path(
    path: &Path,
    expected_fingerprint: &str,
) -> Option<PersistedCloudCatalogCache> {
    if expected_fingerprint.trim().is_empty() {
        return None;
    }
    let content = fs::read_to_string(path).ok()?;
    let mut cache: PersistedCloudCatalogCache = serde_json::from_str(&content).ok()?;
    if cache.schema_version != CLOUD_CATALOG_CACHE_SCHEMA_VERSION {
        return None;
    }
    if cache.account_fingerprint != expected_fingerprint {
        return None;
    }
    cache
        .items
        .retain(|item| item.account_id > 0 && !is_system_app_id(item.app_id));
    Some(cache)
}

pub(crate) fn save_persisted_cloud_cache_to_path(
    path: &Path,
    cache: &PersistedCloudCatalogCache,
) {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let Ok(json) = serde_json::to_string_pretty(cache) else {
        return;
    };
    let tmp_path = path.with_extension("json.tmp");
    if fs::write(&tmp_path, json.as_bytes()).is_ok() {
        if fs::rename(&tmp_path, path).is_err() {
            let _ = fs::remove_file(path);
            if fs::rename(&tmp_path, path).is_err() {
                let _ = fs::remove_file(&tmp_path);
                let _ = fs::write(path, json.as_bytes());
            }
        }
    } else {
        let _ = fs::write(path, json.as_bytes());
    }
}

pub(crate) fn clear_persisted_cloud_cache_at_path(path: &Path) {
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(path.with_extension("json.tmp"));
}

pub(crate) fn upsert_persisted_cloud_folders_at_path(
    path: &Path,
    account_fingerprint: &str,
    active_local_account: u32,
    accounts_found: Vec<u32>,
    discovered_pairs: &[(u32, u32, String)],
) -> PersistedCloudCatalogCache {
    let existing = load_persisted_cloud_cache_from_path(path, account_fingerprint);
    let mut existing_by_key: HashMap<(u32, u32), PersistedCloudCatalogItem> = HashMap::new();
    if let Some(prev) = existing {
        for item in prev.items {
            existing_by_key.insert((item.account_id, item.app_id), item);
        }
    }

    let mut seen: HashSet<(u32, u32)> = HashSet::new();
    let mut items: Vec<PersistedCloudCatalogItem> = Vec::with_capacity(discovered_pairs.len());
    for (acct_id, app_id, folder_id) in discovered_pairs {
        if *acct_id == 0 || is_system_app_id(*app_id) || !seen.insert((*acct_id, *app_id)) {
            continue;
        }
        if let Some(mut prev_item) = existing_by_key.remove(&(*acct_id, *app_id)) {
            prev_item.folder_id = folder_id.clone();
            items.push(prev_item);
        } else {
            items.push(PersistedCloudCatalogItem {
                account_id: *acct_id,
                app_id: *app_id,
                folder_id: folder_id.clone(),
                details_loaded: false,
                change_number: 0,
                has_manifest: false,
                manifest_md5: None,
                last_sync_ts: None,
                files: Vec::new(),
                inspected_at_ts: None,
                has_stats: false,
                stats_file_id: None,
                stats_md5: None,
                stats_modified_ts: None,
                stats_meta_checked: false,
            });
        }
    }

    let mut sorted_accounts = accounts_found;
    sorted_accounts.sort_unstable();
    sorted_accounts.dedup();
    let multiple_accounts = sorted_accounts.len() > 1;

    let cache = PersistedCloudCatalogCache {
        schema_version: CLOUD_CATALOG_CACHE_SCHEMA_VERSION,
        account_fingerprint: account_fingerprint.to_string(),
        updated_at_ts: current_unix_secs(),
        active_local_account,
        accounts_found: sorted_accounts,
        multiple_accounts,
        items,
    };
    save_persisted_cloud_cache_to_path(path, &cache);
    cache
}

pub(crate) fn upsert_persisted_cloud_item_details_at_path(
    path: &Path,
    account_fingerprint: &str,
    active_local_account: u32,
    app: &CachedCloudApp,
) {
    if account_fingerprint.trim().is_empty()
        || app.account_id == 0
        || is_system_app_id(app.app_id)
    {
        return;
    }

    let now = current_unix_secs();
    let mut cache = load_persisted_cloud_cache_from_path(path, account_fingerprint).unwrap_or_else(
        || PersistedCloudCatalogCache {
            schema_version: CLOUD_CATALOG_CACHE_SCHEMA_VERSION,
            account_fingerprint: account_fingerprint.to_string(),
            updated_at_ts: now,
            active_local_account,
            accounts_found: Vec::new(),
            multiple_accounts: false,
            items: Vec::new(),
        },
    );

    let existing_item_ref = cache
        .items
        .iter()
        .find(|it| it.account_id == app.account_id && it.app_id == app.app_id);

    let existing_manifest_md5 = existing_item_ref.and_then(|it| {
        if app.has_manifest {
            it.manifest_md5.clone()
        } else {
            None
        }
    });
    let existing_has_stats = existing_item_ref.map(|it| it.has_stats).unwrap_or(false);
    let existing_stats_file_id = existing_item_ref.and_then(|it| it.stats_file_id.clone());
    let existing_stats_md5 = existing_item_ref.and_then(|it| it.stats_md5.clone());
    let existing_stats_modified_ts = existing_item_ref.and_then(|it| it.stats_modified_ts);
    let existing_stats_meta_checked = existing_item_ref
        .map(|it| it.stats_meta_checked)
        .unwrap_or(false);

    let updated_item = PersistedCloudCatalogItem {
        account_id: app.account_id,
        app_id: app.app_id,
        folder_id: app.app_folder_id.clone(),
        details_loaded: true,
        change_number: app.change_number,
        has_manifest: app.has_manifest,
        manifest_md5: existing_manifest_md5,
        last_sync_ts: app.last_sync_ts,
        files: app.files.clone(),
        inspected_at_ts: Some(now),
        has_stats: existing_has_stats,
        stats_file_id: existing_stats_file_id,
        stats_md5: existing_stats_md5,
        stats_modified_ts: existing_stats_modified_ts,
        stats_meta_checked: existing_stats_meta_checked,
    };

    if let Some(existing) = cache
        .items
        .iter_mut()
        .find(|it| it.account_id == app.account_id && it.app_id == app.app_id)
    {
        *existing = updated_item;
    } else {
        cache.items.push(updated_item);
    }

    if !cache.accounts_found.contains(&app.account_id) {
        cache.accounts_found.push(app.account_id);
        cache.accounts_found.sort_unstable();
    }
    cache.multiple_accounts = cache.accounts_found.len() > 1;
    cache.active_local_account = active_local_account;
    cache.updated_at_ts = now;

    save_persisted_cloud_cache_to_path(path, &cache);
}

fn load_persisted_cloud_cache(expected_fingerprint: &str) -> Option<PersistedCloudCatalogCache> {
    let _guard = cloud_catalog_cache_lock().lock().ok()?;
    let path = get_cloud_catalog_cache_path();
    load_persisted_cloud_cache_from_path(&path, expected_fingerprint)
}

#[allow(dead_code)]
fn upsert_persisted_cloud_folders(
    account_fingerprint: &str,
    active_local_account: u32,
    accounts_found: Vec<u32>,
    discovered_pairs: &[(u32, u32, String)],
) -> Option<PersistedCloudCatalogCache> {
    if account_fingerprint.trim().is_empty() {
        return None;
    }
    let _guard = cloud_catalog_cache_lock().lock().ok()?;
    let path = get_cloud_catalog_cache_path();
    Some(upsert_persisted_cloud_folders_at_path(
        &path,
        account_fingerprint,
        active_local_account,
        accounts_found,
        discovered_pairs,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CloudSnapshotAppEntry {
    pub account_id: u32,
    pub app_id: u32,
    pub folder_id: String,
    pub has_manifest: bool,
    pub manifest_file_id: Option<String>,
    pub manifest_md5: Option<String>,
    pub manifest_modified_ts: Option<u64>,
    pub has_stats: bool,
    pub stats_file_id: Option<String>,
    pub stats_md5: Option<String>,
    pub stats_modified_ts: Option<u64>,
    pub remote_files: Vec<RemoteDriveFile>,
    pub last_sync_ts: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CloudSnapshotTree {
    pub accounts_found: Vec<u32>,
    pub apps: Vec<CloudSnapshotAppEntry>,
}

#[derive(Clone, Debug)]
struct CachedDriveSnapshot {
    fingerprint: String,
    active_local_account: u32,
    #[allow(dead_code)]
    items: Vec<DriveSnapshotItem>,
    tree: CloudSnapshotTree,
    cached_at: Instant,
}

static CLOUD_SNAPSHOT_CACHE: Mutex<Option<Arc<CachedDriveSnapshot>>> = Mutex::new(None);

fn walk_snapshot_app_folder<'a>(
    folder_id: &str,
    children_by_parent: &HashMap<&'a str, Vec<&'a DriveSnapshotItem>>,
    prefix: &str,
    current_root_token: &str,
    depth: usize,
    visited_folders: &mut HashSet<String>,
    dedup_files: &mut HashMap<(String, String), RemoteDriveFile>,
) {
    if depth > MAX_CLOUD_RECURSION_DEPTH {
        return;
    }
    if !visited_folders.insert(folder_id.to_string()) {
        return;
    }
    let Some(children) = children_by_parent.get(folder_id) else {
        return;
    };

    for item in children {
        if item.mime_type == DRIVE_FOLDER_MIME {
            if item.id.trim().is_empty() {
                continue;
            }
            let (next_prefix, next_token) = if is_token_folder_name(&item.name) {
                let tok = if current_root_token.is_empty() {
                    item.name.trim().to_string()
                } else {
                    current_root_token.to_string()
                };
                (prefix.to_string(), tok)
            } else {
                let p = if prefix.is_empty() {
                    item.name.clone()
                } else {
                    format!("{}/{}", prefix, item.name)
                };
                (p, current_root_token.to_string())
            };
            walk_snapshot_app_folder(
                &item.id,
                children_by_parent,
                &next_prefix,
                &next_token,
                depth + 1,
                visited_folders,
                dedup_files,
            );
        } else {
            let raw_rel = if prefix.is_empty() {
                item.name.clone()
            } else {
                format!("{}/{}", prefix, item.name)
            };
            let (tok_from_rel, clean) = split_root_token(&raw_rel);
            let rel = sanitize_rel_path(&clean);
            if is_ignored_save_rel_path(&rel) {
                continue;
            }
            let effective_token = if !current_root_token.is_empty() {
                current_root_token.to_string()
            } else {
                tok_from_rel
            };
            let ts = item
                .modified_time
                .as_deref()
                .and_then(parse_rfc3339_to_unix_secs);
            let key = (effective_token.clone(), rel.clone());
            let candidate = RemoteDriveFile {
                file_id: item.id.clone(),
                rel_path: rel,
                root_token: effective_token,
                size: item.size,
                timestamp: ts,
            };
            match dedup_files.get_mut(&key) {
                Some(existing) => {
                    if candidate.timestamp.unwrap_or(0) > existing.timestamp.unwrap_or(0) {
                        *existing = candidate;
                    }
                }
                None => {
                    dedup_files.insert(key, candidate);
                }
            }
        }
    }
}

/// Reconstructs the complete ChronoKeep cloud tree in memory from a flat `drive.file` snapshot
/// (1–3 paginated `files.list` calls total), preserving:
/// - R02: strict exclusion of Valve system AppIDs (`0`, `7`, `760`, `241100`, `241300`)
/// - R04: AutoCloud `%Token%` subfolders without token duplication
/// - Deterministic merging of duplicate `ChronoKeep` and `<account_id>` folders (oldest canonical)
/// - Legacy `ChronoKeep/<app_id>` folders mapped to `active_local_account`
/// - Cycle protection (`visited_folders`) and depth bound (`MAX_CLOUD_RECURSION_DEPTH`)
pub(crate) fn build_cloud_tree_from_snapshot(
    items: &[DriveSnapshotItem],
    active_local_account: u32,
) -> CloudSnapshotTree {
    let mut folder_ids: HashSet<&str> = HashSet::new();
    let mut children_by_parent: HashMap<&str, Vec<&DriveSnapshotItem>> = HashMap::new();

    for item in items {
        if item.id.trim().is_empty() {
            continue;
        }
        if item.mime_type == DRIVE_FOLDER_MIME {
            folder_ids.insert(item.id.as_str());
        }
        for pid in &item.parents {
            if !pid.trim().is_empty() {
                children_by_parent
                    .entry(pid.as_str())
                    .or_default()
                    .push(item);
            }
        }
    }

    for children in children_by_parent.values_mut() {
        children.sort_by(|a, b| {
            a.created_time
                .as_deref()
                .unwrap_or("")
                .cmp(b.created_time.as_deref().unwrap_or(""))
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    let mut chronokeep_roots: Vec<&DriveSnapshotItem> = items
        .iter()
        .filter(|item| {
            item.mime_type == DRIVE_FOLDER_MIME
                && !item.id.trim().is_empty()
                && item.name == "ChronoKeep"
                && (item.parents.is_empty()
                    || !item
                        .parents
                        .iter()
                        .any(|pid| folder_ids.contains(pid.as_str())))
        })
        .collect();
    chronokeep_roots.sort_by(|a, b| {
        a.created_time
            .as_deref()
            .unwrap_or("")
            .cmp(b.created_time.as_deref().unwrap_or(""))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut seen_root_ids: HashSet<&str> = HashSet::new();
    chronokeep_roots.retain(|r| seen_root_ids.insert(r.id.as_str()));

    // Map (account_id, app_id) -> list of (created_time, folder_id)
    let mut app_folders: HashMap<(u32, u32), Vec<(&str, &str)>> = HashMap::new();

    for root in chronokeep_roots {
        let Some(direct_children) = children_by_parent.get(root.id.as_str()) else {
            continue;
        };
        for child in direct_children {
            if child.mime_type != DRIVE_FOLDER_MIME || child.id.trim().is_empty() {
                continue;
            }
            let Ok(num_id) = child.name.trim().parse::<u32>() else {
                continue;
            };
            if num_id == 0 {
                continue;
            }

            let grand_children = children_by_parent
                .get(child.id.as_str())
                .map(|v| v.as_slice())
                .unwrap_or(&[]);

            let mut has_numeric_subfolder = false;
            let mut has_direct_content_or_non_numeric_subdir = false;

            for gc in grand_children {
                if gc.mime_type == DRIVE_FOLDER_MIME {
                    if let Ok(sub_num) = gc.name.trim().parse::<u32>() {
                        if sub_num > 0 {
                            has_numeric_subfolder = true;
                        } else {
                            has_direct_content_or_non_numeric_subdir = true;
                        }
                    } else {
                        has_direct_content_or_non_numeric_subdir = true;
                    }
                } else {
                    has_direct_content_or_non_numeric_subdir = true;
                }
            }

            if has_numeric_subfolder || !has_direct_content_or_non_numeric_subdir {
                // Standard layout: ChronoKeep/<account_id>/<app_id>
                let acct_id = num_id;
                for gc in grand_children {
                    if gc.mime_type != DRIVE_FOLDER_MIME || gc.id.trim().is_empty() {
                        continue;
                    }
                    if let Ok(app_id) = gc.name.trim().parse::<u32>() {
                        if app_id > 0 && !is_system_app_id(app_id) {
                            let list = app_folders.entry((acct_id, app_id)).or_default();
                            if !list.iter().any(|(_, fid)| *fid == gc.id.as_str()) {
                                list.push((gc.created_time.as_deref().unwrap_or(""), gc.id.as_str()));
                            }
                        }
                    }
                }
            } else {
                // Legacy layout: ChronoKeep/<app_id>/... (contains manifest.tsv, save files, or non-numeric subdirs)
                let app_id = num_id;
                if active_local_account > 0 && !is_system_app_id(app_id) {
                    let list = app_folders.entry((active_local_account, app_id)).or_default();
                    if !list.iter().any(|(_, fid)| *fid == child.id.as_str()) {
                        list.push((
                            child.created_time.as_deref().unwrap_or(""),
                            child.id.as_str(),
                        ));
                    }
                }
            }
        }
    }

    let mut keys: Vec<(u32, u32)> = app_folders.keys().copied().collect();
    keys.sort_unstable();

    let mut accounts_found: Vec<u32> = Vec::new();
    let mut apps: Vec<CloudSnapshotAppEntry> = Vec::with_capacity(keys.len());

    for (acct_id, app_id) in keys {
        let Some(mut folder_entries) = app_folders.remove(&(acct_id, app_id)) else {
            continue;
        };
        if folder_entries.is_empty() {
            continue;
        }
        folder_entries.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));
        let canonical_folder_id = folder_entries[0].1.to_string();

        // Find newest manifest.tsv and stats.json among direct children of all matching app folders
        let mut best_manifest: Option<(&DriveSnapshotItem, Option<u64>)> = None;
        let mut best_stats: Option<(&DriveSnapshotItem, Option<u64>)> = None;
        for &(_, fid) in &folder_entries {
            if let Some(children) = children_by_parent.get(fid) {
                for ch in children {
                    if ch.mime_type == DRIVE_FOLDER_MIME {
                        continue;
                    }
                    if ch.name.eq_ignore_ascii_case("manifest.tsv") {
                        let ts = ch
                            .modified_time
                            .as_deref()
                            .and_then(parse_rfc3339_to_unix_secs);
                        let replace = match best_manifest {
                            None => true,
                            Some((cur_item, cur_ts)) => {
                                (ts.unwrap_or(0), ch.id.as_str())
                                    > (cur_ts.unwrap_or(0), cur_item.id.as_str())
                            }
                        };
                        if replace {
                            best_manifest = Some((ch, ts));
                        }
                    } else if ch.name.eq_ignore_ascii_case("stats.json") {
                        let ts = ch
                            .modified_time
                            .as_deref()
                            .and_then(parse_rfc3339_to_unix_secs);
                        let replace = match best_stats {
                            None => true,
                            Some((cur_item, cur_ts)) => {
                                (ts.unwrap_or(0), ch.id.as_str())
                                    > (cur_ts.unwrap_or(0), cur_item.id.as_str())
                            }
                        };
                        if replace {
                            best_stats = Some((ch, ts));
                        }
                    }
                }
            }
        }

        let (has_manifest, manifest_file_id, manifest_md5, manifest_modified_ts) =
            if let Some((m_item, m_ts)) = best_manifest {
                (
                    true,
                    Some(m_item.id.clone()),
                    m_item.md5_checksum.clone(),
                    m_ts,
                )
            } else {
                (false, None, None, None)
            };

        let (has_stats, stats_file_id, stats_md5, stats_modified_ts) =
            if let Some((s_item, s_ts)) = best_stats {
                (
                    true,
                    Some(s_item.id.clone()),
                    s_item.md5_checksum.clone(),
                    s_ts,
                )
            } else {
                (false, None, None, None)
            };

        let mut visited_folders: HashSet<String> = HashSet::new();
        let mut dedup_files: HashMap<(String, String), RemoteDriveFile> = HashMap::new();
        for &(_, fid) in &folder_entries {
            walk_snapshot_app_folder(
                fid,
                &children_by_parent,
                "",
                "",
                0,
                &mut visited_folders,
                &mut dedup_files,
            );
        }

        let mut remote_files: Vec<RemoteDriveFile> = dedup_files.into_values().collect();
        remote_files.sort_by(|a, b| {
            a.rel_path
                .cmp(&b.rel_path)
                .then_with(|| a.root_token.cmp(&b.root_token))
        });

        let mut last_sync_ts = manifest_modified_ts;
        for rf in &remote_files {
            if let Some(t) = rf.timestamp {
                last_sync_ts = Some(last_sync_ts.map_or(t, |cur| cur.max(t)));
            }
        }

        if !accounts_found.contains(&acct_id) {
            accounts_found.push(acct_id);
        }

        apps.push(CloudSnapshotAppEntry {
            account_id: acct_id,
            app_id,
            folder_id: canonical_folder_id,
            has_manifest,
            manifest_file_id,
            manifest_md5,
            manifest_modified_ts,
            has_stats,
            stats_file_id,
            stats_md5,
            stats_modified_ts,
            remote_files,
            last_sync_ts,
        });
    }

    accounts_found.sort_unstable();
    accounts_found.dedup();

    CloudSnapshotTree {
        accounts_found,
        apps,
    }
}

fn snapshot_entry_to_save_dtos(
    entry: &CloudSnapshotAppEntry,
    prev_item: Option<&PersistedCloudCatalogItem>,
) -> (u64, Vec<CloudSaveFileDto>) {
    let md5_matches = entry.has_manifest
        && entry.manifest_md5.is_some()
        && prev_item
            .and_then(|p| p.manifest_md5.as_ref())
            .map(|m| Some(m) == entry.manifest_md5.as_ref())
            .unwrap_or(false);

    let preserved_cn = if md5_matches {
        prev_item.map(|p| p.change_number).unwrap_or(0)
    } else {
        0
    };

    let mut prev_sha1_by_key: HashMap<(&str, &str), &str> = HashMap::new();
    if md5_matches {
        if let Some(prev) = prev_item {
            for pf in &prev.files {
                if let Some(ref sha1) = pf.sha1_hex {
                    prev_sha1_by_key
                        .insert((pf.root_token.as_str(), pf.filename.as_str()), sha1.as_str());
                }
            }
        }
    }

    let mut files: Vec<CloudSaveFileDto> = entry
        .remote_files
        .iter()
        .map(|rf| {
            let sha1_hex = prev_sha1_by_key
                .get(&(rf.root_token.as_str(), rf.rel_path.as_str()))
                .map(|s| (*s).to_string());
            CloudSaveFileDto {
                filename: rf.rel_path.clone(),
                root_token: rf.root_token.clone(),
                size: rf.size,
                size_formatted: format_size(rf.size),
                timestamp: rf.timestamp,
                sha1_hex,
            }
        })
        .collect();
    files.sort_by(|a, b| a.filename.cmp(&b.filename));
    (preserved_cn, files)
}

pub(crate) fn upsert_persisted_cloud_snapshot_at_path(
    path: &Path,
    account_fingerprint: &str,
    active_local_account: u32,
    tree: &CloudSnapshotTree,
) -> PersistedCloudCatalogCache {
    let existing = load_persisted_cloud_cache_from_path(path, account_fingerprint);
    let mut existing_by_key: HashMap<(u32, u32), PersistedCloudCatalogItem> = HashMap::new();
    if let Some(prev) = existing {
        for item in prev.items {
            existing_by_key.insert((item.account_id, item.app_id), item);
        }
    }

    let now = current_unix_secs();
    let mut seen: HashSet<(u32, u32)> = HashSet::new();
    let mut items: Vec<PersistedCloudCatalogItem> = Vec::with_capacity(tree.apps.len());
    let mut accounts_found: Vec<u32> = Vec::new();

    for entry in &tree.apps {
        if entry.account_id == 0
            || is_system_app_id(entry.app_id)
            || !seen.insert((entry.account_id, entry.app_id))
        {
            continue;
        }
        if !accounts_found.contains(&entry.account_id) {
            accounts_found.push(entry.account_id);
        }
        let prev_item = existing_by_key.get(&(entry.account_id, entry.app_id));
        let (change_number, files) = snapshot_entry_to_save_dtos(entry, prev_item);
        items.push(PersistedCloudCatalogItem {
            account_id: entry.account_id,
            app_id: entry.app_id,
            folder_id: entry.folder_id.clone(),
            details_loaded: true,
            change_number,
            has_manifest: entry.has_manifest,
            manifest_md5: entry.manifest_md5.clone(),
            last_sync_ts: entry.last_sync_ts,
            files,
            inspected_at_ts: Some(now),
            has_stats: entry.has_stats,
            stats_file_id: entry.stats_file_id.clone(),
            stats_md5: entry.stats_md5.clone(),
            stats_modified_ts: entry.stats_modified_ts,
            stats_meta_checked: true,
        });
    }

    accounts_found.sort_unstable();
    accounts_found.dedup();
    let multiple_accounts = accounts_found.len() > 1;

    let cache = PersistedCloudCatalogCache {
        schema_version: CLOUD_CATALOG_CACHE_SCHEMA_VERSION,
        account_fingerprint: account_fingerprint.to_string(),
        updated_at_ts: now,
        active_local_account,
        accounts_found,
        multiple_accounts,
        items,
    };
    save_persisted_cloud_cache_to_path(path, &cache);
    cache
}

fn upsert_persisted_cloud_snapshot(
    account_fingerprint: &str,
    active_local_account: u32,
    tree: &CloudSnapshotTree,
) -> Option<PersistedCloudCatalogCache> {
    if account_fingerprint.trim().is_empty() {
        return None;
    }
    let _guard = cloud_catalog_cache_lock().lock().ok()?;
    let path = get_cloud_catalog_cache_path();
    Some(upsert_persisted_cloud_snapshot_at_path(
        &path,
        account_fingerprint,
        active_local_account,
        tree,
    ))
}

fn cache_get_cloud_snapshot(
    fingerprint: &str,
    active_local_account: u32,
) -> Option<Arc<CachedDriveSnapshot>> {
    let guard = CLOUD_SNAPSHOT_CACHE.lock().ok()?;
    let snap = guard.as_ref()?;
    if snap.fingerprint == fingerprint
        && snap.active_local_account == active_local_account
        && snap.cached_at.elapsed().as_secs() < CLOUD_DISCOVERY_RESULT_TTL_SECS
    {
        Some(Arc::clone(snap))
    } else {
        None
    }
}

fn cache_put_cloud_snapshot(snap: Arc<CachedDriveSnapshot>) {
    if let Ok(mut guard) = CLOUD_SNAPSHOT_CACHE.lock() {
        *guard = Some(snap);
    }
}

fn fetch_or_reuse_cloud_snapshot_with_fetcher<F>(
    fingerprint: &str,
    active_local_account: u32,
    force_refresh: bool,
    mut fetch_items: F,
) -> DriveListStatus<Arc<CachedDriveSnapshot>>
where
    F: FnMut() -> DriveListStatus<Vec<DriveSnapshotItem>>,
{
    if !force_refresh {
        if let Some(cached) = cache_get_cloud_snapshot(fingerprint, active_local_account) {
            return DriveListStatus::Ok(cached);
        }
    }

    match fetch_items() {
        DriveListStatus::Ok(items) => {
            hydrate_folder_cache_from_snapshot(&items);
            let tree = build_cloud_tree_from_snapshot(&items, active_local_account);
            let snap = Arc::new(CachedDriveSnapshot {
                fingerprint: fingerprint.to_string(),
                active_local_account,
                items,
                tree,
                cached_at: Instant::now(),
            });
            cache_put_cloud_snapshot(Arc::clone(&snap));
            DriveListStatus::Ok(snap)
        }
        DriveListStatus::AuthExpired => DriveListStatus::AuthExpired,
        DriveListStatus::Error(detail) => DriveListStatus::Error(detail),
    }
}

fn fetch_or_reuse_cloud_snapshot(
    token: &str,
    fingerprint_opt: Option<&str>,
    active_local_account: u32,
    force_refresh: bool,
    opts: DriveRequestOptions,
) -> DriveListStatus<Arc<CachedDriveSnapshot>> {
    let fp = fingerprint_opt.unwrap_or("");
    fetch_or_reuse_cloud_snapshot_with_fetcher(fp, active_local_account, force_refresh, || {
        list_all_drive_items_status_with_options(token, opts)
    })
}

pub(crate) fn lookup_cloud_stats_descriptor_at_path(
    cache_path: &Path,
    expected_fingerprint: &str,
    account_id: u32,
    app_id: u32,
) -> Option<CloudStatsDescriptor> {
    if account_id == 0 || is_system_app_id(app_id) {
        return None;
    }
    let cache = load_persisted_cloud_cache_from_path(cache_path, expected_fingerprint)?;
    let item = cache
        .items
        .into_iter()
        .find(|it| it.account_id == account_id && it.app_id == app_id)?;
    Some(CloudStatsDescriptor {
        account_id: item.account_id,
        app_id: item.app_id,
        folder_id: item.folder_id,
        has_stats: item.has_stats,
        stats_file_id: item.stats_file_id,
        stats_md5: item.stats_md5,
        stats_modified_ts: item.stats_modified_ts,
        stats_meta_checked: item.stats_meta_checked,
    })
}

pub(crate) fn lookup_cloud_stats_descriptor(
    steam_path: &Path,
    account_id: u32,
    app_id: u32,
) -> Option<CloudStatsDescriptor> {
    if account_id == 0 || is_system_app_id(app_id) {
        return None;
    }
    let token_path = crate::orphans::find_or_create_gdrive_token_file(steam_path)?;
    let fp = compute_account_fingerprint(&token_path)?;

    if let Ok(guard) = CLOUD_SNAPSHOT_CACHE.lock() {
        if let Some(snap) = guard.as_ref() {
            if snap.fingerprint == fp
                && snap.cached_at.elapsed().as_secs() < CLOUD_DISCOVERY_RESULT_TTL_SECS
            {
                if let Some(entry) = snap
                    .tree
                    .apps
                    .iter()
                    .find(|e| e.account_id == account_id && e.app_id == app_id)
                {
                    return Some(CloudStatsDescriptor {
                        account_id: entry.account_id,
                        app_id: entry.app_id,
                        folder_id: entry.folder_id.clone(),
                        has_stats: entry.has_stats,
                        stats_file_id: entry.stats_file_id.clone(),
                        stats_md5: entry.stats_md5.clone(),
                        stats_modified_ts: entry.stats_modified_ts,
                        stats_meta_checked: true,
                    });
                }
            }
        }
    }

    let _guard = cloud_catalog_cache_lock().lock().ok()?;
    let cache_path = get_cloud_catalog_cache_path();
    lookup_cloud_stats_descriptor_at_path(&cache_path, &fp, account_id, app_id)
}

pub(crate) fn refresh_cloud_stats_descriptor_from_snapshot(
    steam_path: &Path,
    vault_path: &Path,
    token: &str,
    fingerprint: Option<&str>,
    account_id: u32,
    app_id: u32,
    force_refresh: bool,
) -> Result<Option<CloudStatsDescriptor>, (bool, Option<u64>, String)> {
    if account_id == 0 || is_system_app_id(app_id) {
        return Ok(None);
    }
    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return Err((
            true,
            Some(rem_ms),
            rate_limit_cooldown_diagnostic(rem_ms),
        ));
    }

    let active_local_account = resolve_target_steam_account(steam_path, vault_path, None);
    match fetch_or_reuse_cloud_snapshot(
        token,
        fingerprint,
        active_local_account,
        force_refresh,
        UI_DRIVE_OPTS,
    ) {
        DriveListStatus::Ok(snap) => {
            if let Some(fp) = fingerprint.filter(|s| !s.trim().is_empty()) {
                let _ = upsert_persisted_cloud_snapshot(fp, active_local_account, &snap.tree);
            }
            let found = snap
                .tree
                .apps
                .iter()
                .find(|e| e.account_id == account_id && e.app_id == app_id)
                .map(|entry| CloudStatsDescriptor {
                    account_id: entry.account_id,
                    app_id: entry.app_id,
                    folder_id: entry.folder_id.clone(),
                    has_stats: entry.has_stats,
                    stats_file_id: entry.stats_file_id.clone(),
                    stats_md5: entry.stats_md5.clone(),
                    stats_modified_ts: entry.stats_modified_ts,
                    stats_meta_checked: true,
                });
            Ok(found)
        }
        DriveListStatus::AuthExpired => Err((false, None, "auth_expired".to_string())),
        DriveListStatus::Error(detail) => {
            let is_rl =
                is_rate_limited_diagnostic(&detail) || current_global_rate_limit_ms().is_some();
            let rem_ms = if is_rl {
                Some(current_global_rate_limit_ms().unwrap_or(15_000))
            } else {
                None
            };
            Err((is_rl, rem_ms, detail))
        }
    }
}

fn upsert_persisted_cloud_item_details(
    account_fingerprint: &str,
    active_local_account: u32,
    app: &CachedCloudApp,
) {
    if account_fingerprint.trim().is_empty() {
        return;
    }
    let Ok(_guard) = cloud_catalog_cache_lock().lock() else {
        return;
    };
    let path = get_cloud_catalog_cache_path();
    upsert_persisted_cloud_item_details_at_path(
        &path,
        account_fingerprint,
        active_local_account,
        app,
    );
}

pub(crate) fn clear_cloud_catalog_cache() {
    clear_cloud_discovery_cache();
    if let Ok(_guard) = cloud_catalog_cache_lock().lock() {
        let path = get_cloud_catalog_cache_path();
        clear_persisted_cloud_cache_at_path(&path);
    }
}

#[derive(Clone, Debug)]
struct CachedCloudDiscoveryResult {
    key: (String, String, Option<u32>, bool),
    result: CloudDiscoveryResultDto,
    cached_at: Instant,
}

static ACTIVE_CLOUD_DISCOVERY_COUNT: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_CLOUD_DOWNLOADS: Mutex<Option<HashSet<(u32, u32)>>> = Mutex::new(None);
static CLOUD_DISCOVERY_CACHE: Mutex<Option<HashMap<(u32, u32), CachedCloudApp>>> = Mutex::new(None);
static CLOUD_DISCOVERY_RESULT_CACHE: Mutex<Option<CachedCloudDiscoveryResult>> = Mutex::new(None);

struct DiscoveryActiveGuard;

impl DiscoveryActiveGuard {
    fn enter() -> (Self, usize) {
        let prev = ACTIVE_CLOUD_DISCOVERY_COUNT.fetch_add(1, Ordering::SeqCst);
        (Self, prev)
    }
}

impl Drop for DiscoveryActiveGuard {
    fn drop(&mut self) {
        ACTIVE_CLOUD_DISCOVERY_COUNT.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) fn format_cloud_error_code(code: &str, detail: &str) -> String {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        code.to_string()
    } else {
        format!("{} [{}]", code, trimmed)
    }
}

#[allow(dead_code)]
pub(crate) struct AccountFolderResolution {
    pub app_folders_by_account: HashMap<u32, Vec<(u32, String)>>,
    pub account_apps_pairs: Vec<(u32, Vec<u32>)>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AccountFolderResolutionError {
    AuthExpired,
    Failed { code: &'static str, detail: String },
}

#[allow(dead_code)]
pub(crate) fn resolve_account_app_folders<FLookup, FList>(
    active_local_account: u32,
    root_folder_id: &str,
    mut find_folder: FLookup,
    mut list_folders: FList,
) -> Result<AccountFolderResolution, AccountFolderResolutionError>
where
    FLookup: FnMut(&str, &str) -> DriveListStatus<Option<String>>,
    FList: FnMut(&str) -> DriveListStatus<Vec<DriveFileItem>>,
{
    let mut app_folders_by_account: HashMap<u32, Vec<(u32, String)>> = HashMap::new();
    let mut account_apps_pairs: Vec<(u32, Vec<u32>)> = Vec::new();
    let mut active_checked_empty = false;

    // Fast path: directly look up active Steam account folder without listing the root ChronoKeep folder
    if active_local_account > 0 {
        let active_name = active_local_account.to_string();
        match find_folder(root_folder_id, &active_name) {
            DriveListStatus::Ok(Some(active_folder_id)) => {
                match list_folders(&active_folder_id) {
                    DriveListStatus::Ok(children) => {
                        let mut apps: Vec<(u32, String)> = Vec::new();
                        let mut ids: Vec<u32> = Vec::new();
                        for ch in children {
                            if ch.mime_type == DRIVE_FOLDER_MIME {
                                if let Ok(app_id) = ch.name.trim().parse::<u32>() {
                                    if !is_system_app_id(app_id) {
                                        ids.push(app_id);
                                        apps.push((app_id, ch.id));
                                    }
                                }
                            }
                        }
                        if !apps.is_empty() {
                            app_folders_by_account.insert(active_local_account, apps);
                            account_apps_pairs.push((active_local_account, ids));
                            return Ok(AccountFolderResolution {
                                app_folders_by_account,
                                account_apps_pairs,
                            });
                        }
                        active_checked_empty = true;
                    }
                    DriveListStatus::AuthExpired => {
                        return Err(AccountFolderResolutionError::AuthExpired);
                    }
                    DriveListStatus::Error(detail) => {
                        return Err(AccountFolderResolutionError::Failed {
                            code: "drive_active_account_list_error",
                            detail,
                        });
                    }
                }
            }
            DriveListStatus::Ok(None) => {}
            DriveListStatus::AuthExpired => {
                return Err(AccountFolderResolutionError::AuthExpired);
            }
            DriveListStatus::Error(detail) => {
                return Err(AccountFolderResolutionError::Failed {
                    code: "drive_active_account_lookup_error",
                    detail,
                });
            }
        }
    }

    // Multi-account fallback (AC-05 / AC-06)
    let root_children = match list_folders(root_folder_id) {
        DriveListStatus::Ok(items) => items,
        DriveListStatus::AuthExpired => {
            return Err(AccountFolderResolutionError::AuthExpired);
        }
        DriveListStatus::Error(detail) => {
            return Err(AccountFolderResolutionError::Failed {
                code: "drive_accounts_list_error",
                detail,
            });
        }
    };

    let mut account_folders: Vec<(u32, String)> = Vec::new();
    for item in root_children {
        if item.mime_type == DRIVE_FOLDER_MIME {
            if let Ok(acct_id) = item.name.trim().parse::<u32>() {
                if acct_id > 0 {
                    account_folders.push((acct_id, item.id));
                }
            }
        }
    }

    if account_folders.is_empty() {
        return Ok(AccountFolderResolution {
            app_folders_by_account,
            account_apps_pairs,
        });
    }

    let mut first_list_error: Option<String> = None;
    for (acct_id, acct_folder_id) in account_folders {
        if active_checked_empty && acct_id == active_local_account {
            account_apps_pairs.push((acct_id, Vec::new()));
            continue;
        }
        match list_folders(&acct_folder_id) {
            DriveListStatus::Ok(children) => {
                let mut apps: Vec<(u32, String)> = Vec::new();
                let mut ids: Vec<u32> = Vec::new();
                for ch in children {
                    if ch.mime_type == DRIVE_FOLDER_MIME {
                        if let Ok(app_id) = ch.name.trim().parse::<u32>() {
                            if !is_system_app_id(app_id) {
                                ids.push(app_id);
                                apps.push((app_id, ch.id));
                            }
                        }
                    }
                }
                app_folders_by_account.insert(acct_id, apps);
                account_apps_pairs.push((acct_id, ids));
            }
            DriveListStatus::AuthExpired => {
                return Err(AccountFolderResolutionError::AuthExpired);
            }
            DriveListStatus::Error(detail) => {
                if first_list_error.is_none() {
                    first_list_error = Some(detail);
                }
            }
        }
    }

    if let Some(detail) = first_list_error {
        if app_folders_by_account.values().all(|v| v.is_empty()) {
            return Err(AccountFolderResolutionError::Failed {
                code: "drive_apps_list_error",
                detail,
            });
        }
    }

    Ok(AccountFolderResolution {
        app_folders_by_account,
        account_apps_pairs,
    })
}

/// Phase 1 complete discovery across ALL `"ChronoKeep"` root folders and ALL valid Steam account
/// folders (including duplicate folders with distinct IDs), excluding Steam system AppIDs (R02).
#[allow(dead_code)]
pub(crate) fn discover_all_cloud_account_app_folders<FList>(
    root_folder_ids: &[String],
    mut list_folders_all: FList,
) -> Result<AccountFolderResolution, AccountFolderResolutionError>
where
    FList: FnMut(&str) -> DriveListStatus<Vec<DriveFileItem>>,
{
    let mut seen_root_ids: HashSet<String> = HashSet::new();
    let mut account_folders: Vec<(u32, String)> = Vec::new();
    let mut seen_acct_folder_ids: HashSet<String> = HashSet::new();
    let mut first_root_error: Option<String> = None;

    for root_id in root_folder_ids {
        if root_id.is_empty() || !seen_root_ids.insert(root_id.clone()) {
            continue;
        }
        match list_folders_all(root_id) {
            DriveListStatus::Ok(children) => {
                for item in children {
                    if item.mime_type == DRIVE_FOLDER_MIME && !item.id.is_empty() {
                        if let Ok(acct_id) = item.name.trim().parse::<u32>() {
                            if acct_id > 0 && seen_acct_folder_ids.insert(item.id.clone()) {
                                account_folders.push((acct_id, item.id));
                            }
                        }
                    }
                }
            }
            DriveListStatus::AuthExpired => {
                return Err(AccountFolderResolutionError::AuthExpired);
            }
            DriveListStatus::Error(detail) => {
                if first_root_error.is_none() {
                    first_root_error = Some(detail);
                }
            }
        }
    }

    if account_folders.is_empty() {
        if let Some(detail) = first_root_error {
            return Err(AccountFolderResolutionError::Failed {
                code: "drive_accounts_list_error",
                detail,
            });
        }
        return Ok(AccountFolderResolution {
            app_folders_by_account: HashMap::new(),
            account_apps_pairs: Vec::new(),
        });
    }

    let mut app_folders_by_account: HashMap<u32, Vec<(u32, String)>> = HashMap::new();
    let mut seen_acct_app: HashSet<(u32, u32)> = HashSet::new();
    let mut first_list_error: Option<String> = None;

    for (acct_id, acct_folder_id) in account_folders {
        match list_folders_all(&acct_folder_id) {
            DriveListStatus::Ok(children) => {
                let entry = app_folders_by_account.entry(acct_id).or_default();
                for ch in children {
                    if ch.mime_type == DRIVE_FOLDER_MIME && !ch.id.is_empty() {
                        if let Ok(app_id) = ch.name.trim().parse::<u32>() {
                            if !is_system_app_id(app_id) && seen_acct_app.insert((acct_id, app_id)) {
                                entry.push((app_id, ch.id));
                            }
                        }
                    }
                }
            }
            DriveListStatus::AuthExpired => {
                return Err(AccountFolderResolutionError::AuthExpired);
            }
            DriveListStatus::Error(detail) => {
                if first_list_error.is_none() {
                    first_list_error = Some(detail);
                }
            }
        }
    }

    if let Some(detail) = first_list_error {
        if app_folders_by_account.values().all(|v| v.is_empty()) {
            return Err(AccountFolderResolutionError::Failed {
                code: "drive_apps_list_error",
                detail,
            });
        }
    }

    let mut acct_ids: Vec<u32> = app_folders_by_account.keys().copied().collect();
    acct_ids.sort_unstable();
    let mut account_apps_pairs: Vec<(u32, Vec<u32>)> = Vec::with_capacity(acct_ids.len());
    for acct_id in acct_ids {
        if let Some(apps) = app_folders_by_account.get(&acct_id) {
            let ids: Vec<u32> = apps.iter().map(|(id, _)| *id).collect();
            account_apps_pairs.push((acct_id, ids));
        }
    }

    Ok(AccountFolderResolution {
        app_folders_by_account,
        account_apps_pairs,
    })
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CloudSaveFileDto {
    pub filename: String,
    pub root_token: String,
    pub size: u64,
    pub size_formatted: String,
    pub timestamp: Option<u64>,
    pub sha1_hex: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CloudFolderGameDto {
    pub account_id: u32,
    pub app_id: u32,
    pub folder_id: String,
    pub name: String,
    pub name_resolved: bool,
    /// "ready" | "pending"
    pub details_state: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub total_size_formatted: String,
    pub last_sync_ts: Option<u64>,
    pub change_number: u64,
    pub has_manifest: bool,
    #[serde(default)]
    pub has_stats: bool,
    pub cover_url: String,
    pub hero_url: String,
    pub header_url: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CloudFoldersDiscoveryResultDto {
    /// "found" | "empty" | "cached" | "miss" | "not_connected" | "auth_expired" | "error"
    pub status: String,
    /// "active_account" | "all_accounts" | "all_accounts_fallback" | "none"
    pub account_mode: String,
    pub active_local_account: u32,
    pub accounts_found: Vec<u32>,
    pub multiple_accounts: bool,
    pub games_count: usize,
    pub ready_count: usize,
    pub pending_count: usize,
    pub saves_count: usize,
    pub total_bytes: u64,
    pub total_size_formatted: String,
    pub from_cache: bool,
    pub rate_limited: bool,
    pub retry_after_ms: Option<u64>,
    pub games: Vec<CloudFolderGameDto>,
    pub message: String,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CloudGameInspectResultDto {
    /// "ready" | "not_connected" | "auth_expired" | "error" | "no_cloud_backup"
    pub status: String,
    pub account_id: u32,
    pub app_id: u32,
    pub folder_id: Option<String>,
    pub file_count: usize,
    pub total_bytes: u64,
    pub total_size_formatted: String,
    pub last_sync_ts: Option<u64>,
    pub change_number: u64,
    pub has_manifest: bool,
    pub files: Vec<CloudSaveFileDto>,
    pub rate_limited: bool,
    pub retry_after_ms: Option<u64>,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CloudDiscoveredGameDto {
    pub account_id: u32,
    pub app_id: u32,
    pub name: String,
    pub name_resolved: bool,
    pub file_count: usize,
    pub total_bytes: u64,
    pub total_size_formatted: String,
    pub last_sync_ts: Option<u64>,
    pub change_number: u64,
    pub has_manifest: bool,
    pub cover_url: String,
    pub hero_url: String,
    pub header_url: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CloudDiscoveryResultDto {
    /// "found" | "empty" | "not_connected" | "auth_expired" | "error"
    pub status: String,
    /// "active_account" | "all_accounts_fallback" | "none"
    pub account_mode: String,
    pub active_local_account: u32,
    pub accounts_found: Vec<u32>,
    pub multiple_accounts: bool,
    pub games_count: usize,
    pub saves_count: usize,
    pub total_bytes: u64,
    pub total_size_formatted: String,
    pub games: Vec<CloudDiscoveredGameDto>,
    pub message: String,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct GameSaveDetailsDto {
    pub account_id: u32,
    pub app_id: u32,
    /// "ready" | "not_connected" | "auth_expired" | "error" | "no_cloud_backup"
    pub cloud_fetch_status: String,
    pub cloud_error: Option<String>,
    pub cloud_change_number: u64,
    pub cloud_last_sync_ts: Option<u64>,
    pub cloud_file_count: usize,
    pub cloud_total_bytes: u64,
    pub cloud_total_size_formatted: String,
    pub cloud_files: Vec<CloudSaveFileDto>,
    pub local_change_number: u64,
    pub local_last_modified_ts: Option<u64>,
    pub local_file_count: usize,
    pub local_total_bytes: u64,
    pub local_total_size_formatted: String,
    pub local_files: Vec<CloudSaveFileDto>,
    /// "downloadable" | "local_up_to_date" | "local_newer" | "no_cloud_files" | "unavailable"
    pub restore_eligibility: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CloudDownloadResultDto {
    pub success: bool,
    /// "downloaded" | "local_up_to_date" | "local_newer" | "already_in_progress"
    /// | "empty" | "not_connected" | "auth_expired" | "error"
    pub status: String,
    pub account_id: u32,
    pub app_id: u32,
    pub downloaded_files: usize,
    pub total_bytes: u64,
    pub total_size_formatted: String,
    pub cloud_cn: u64,
    pub local_cn: u64,
    pub last_sync_ts: Option<u64>,
    pub message: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(crate) struct CachedCloudApp {
    account_id: u32,
    app_id: u32,
    app_folder_id: String,
    change_number: u64,
    has_manifest: bool,
    last_sync_ts: Option<u64>,
    files: Vec<CloudSaveFileDto>,
    manifest_opt: Option<ManifestData>,
    cached_at: Instant,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LocalSavesSnapshot {
    pub change_number: u64,
    pub last_modified_ts: Option<u64>,
    pub file_count: usize,
    pub total_bytes: u64,
    pub files: Vec<CloudSaveFileDto>,
}

#[derive(Clone, Debug)]
pub(crate) struct StagedSaveFile {
    pub raw_filename: String,
    pub root_token: String,
    pub staged_path: PathBuf,
    pub timestamp: u64,
    pub expected_sha1: Option<[u8; 20]>,
    pub platforms_to_sync: u32,
}

/// RAII lock guard preventing concurrent cloud downloads for the same `(account_id, app_id)`.
#[derive(Debug)]
pub(crate) struct CloudDownloadLockGuard {
    account_id: u32,
    app_id: u32,
}

impl Drop for CloudDownloadLockGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = ACTIVE_CLOUD_DOWNLOADS.lock() {
            if let Some(ref mut set) = *guard {
                set.remove(&(self.account_id, self.app_id));
            }
        }
    }
}

pub(crate) fn try_acquire_cloud_download_lock(
    account_id: u32,
    app_id: u32,
) -> Option<CloudDownloadLockGuard> {
    let mut guard = ACTIVE_CLOUD_DOWNLOADS.lock().ok()?;
    let set = guard.get_or_insert_with(HashSet::new);
    if set.insert((account_id, app_id)) {
        Some(CloudDownloadLockGuard { account_id, app_id })
    } else {
        None
    }
}

pub(crate) fn clear_discovery_result_cache() {
    if let Ok(mut guard) = CLOUD_DISCOVERY_RESULT_CACHE.lock() {
        *guard = None;
    }
}

pub(crate) fn clear_cloud_discovery_cache() {
    if let Ok(mut guard) = CLOUD_DISCOVERY_CACHE.lock() {
        *guard = None;
    }
    if let Ok(mut guard) = CLOUD_SNAPSHOT_CACHE.lock() {
        *guard = None;
    }
    clear_discovery_result_cache();
}

fn cache_put_discovery_result(
    key: (String, String, Option<u32>, bool),
    result: CloudDiscoveryResultDto,
) {
    if let Ok(mut guard) = CLOUD_DISCOVERY_RESULT_CACHE.lock() {
        *guard = Some(CachedCloudDiscoveryResult {
            key,
            result,
            cached_at: Instant::now(),
        });
    }
}

fn cache_get_discovery_result(
    key: &(String, String, Option<u32>, bool),
) -> Option<CloudDiscoveryResultDto> {
    let guard = CLOUD_DISCOVERY_RESULT_CACHE.lock().ok()?;
    let entry = guard.as_ref()?;
    if entry.key == *key
        && entry.cached_at.elapsed().as_secs() < CLOUD_DISCOVERY_RESULT_TTL_SECS
        && (entry.result.status == "found" || entry.result.status == "empty")
    {
        Some(entry.result.clone())
    } else {
        None
    }
}

fn cache_put_cloud_app(app: CachedCloudApp) {
    if let Ok(mut guard) = CLOUD_DISCOVERY_CACHE.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        map.insert((app.account_id, app.app_id), app);
    }
}

fn cache_get_cloud_app(account_id: u32, app_id: u32) -> Option<CachedCloudApp> {
    let guard = CLOUD_DISCOVERY_CACHE.lock().ok()?;
    let map = guard.as_ref()?;
    let entry = map.get(&(account_id, app_id))?;
    if entry.cached_at.elapsed().as_secs() < CLOUD_CACHE_TTL_SECS {
        Some(entry.clone())
    } else {
        None
    }
}

/// Selects which Steam accounts from Google Drive should be displayed:
/// - Filters out internal/system Steam AppIDs (`is_system_app_id`).
/// - If `active_local_account > 0` and has at least 1 valid app in Drive, selects only that account (`"active_account"`).
/// - Otherwise falls back to all accounts with at least 1 valid app, sorted ascending (`"all_accounts_fallback"`).
/// - If none have valid apps, returns `(vec![], "none")`.
pub(crate) fn select_target_cloud_accounts(
    active_local_account: u32,
    account_apps: &[(u32, Vec<u32>)],
) -> (Vec<u32>, &'static str) {
    let mut valid_accounts: Vec<u32> = Vec::new();
    let mut active_has_valid = false;

    for (acct_id, raw_apps) in account_apps {
        if *acct_id == 0 {
            continue;
        }
        let has_valid = raw_apps.iter().any(|&app_id| !is_system_app_id(app_id));
        if has_valid {
            if active_local_account > 0 && *acct_id == active_local_account {
                active_has_valid = true;
            }
            if !valid_accounts.contains(acct_id) {
                valid_accounts.push(*acct_id);
            }
        }
    }

    if active_has_valid {
        return (vec![active_local_account], "active_account");
    }

    valid_accounts.sort_unstable();
    if valid_accounts.is_empty() {
        (Vec::new(), "none")
    } else {
        (valid_accounts, "all_accounts_fallback")
    }
}

/// Evaluates whether cloud saves may be restored into the Local Vault while strictly enforcing
/// Change Number (CN) monotonicity (R03).
pub(crate) fn evaluate_restore_eligibility(
    cloud_cn: u64,
    cloud_file_count: usize,
    cloud_max_ts: Option<u64>,
    local_cn: u64,
    local_file_count: usize,
    local_max_ts: Option<u64>,
) -> &'static str {
    if cloud_file_count == 0 {
        return "no_cloud_files";
    }
    if local_file_count == 0 {
        return "downloadable";
    }
    if cloud_cn > 0 {
        if cloud_cn > local_cn {
            return "downloadable";
        } else if cloud_cn == local_cn {
            return "local_up_to_date";
        } else {
            return "local_newer";
        }
    }

    // Legacy cloud folder without manifest.tsv (cloud_cn == 0)
    if local_cn > 0 {
        return "local_newer";
    }
    let c_ts = cloud_max_ts.unwrap_or(0);
    let l_ts = local_max_ts.unwrap_or(0);
    if c_ts > l_ts {
        "downloadable"
    } else if c_ts == l_ts {
        "local_up_to_date"
    } else {
        "local_newer"
    }
}

fn is_ignored_save_rel_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    if lower.is_empty()
        || lower == "manifest.tsv"
        || lower == "cloud_manifest.tsv"
        || lower == "stats.json"
        || lower.ends_with(".tmp")
        || lower.ends_with(".cr_tmp")
        || lower.contains(".cloudredirect")
        || lower.contains(".cr_dl_tmp_")
    {
        return true;
    }
    for segment in lower.split('/') {
        if segment.starts_with('.') || segment.starts_with(".cr_dl_tmp_") {
            return true;
        }
    }
    false
}

fn is_token_folder_name(name: &str) -> bool {
    let t = name.trim();
    t.len() >= 2 && t.starts_with('%') && t.ends_with('%')
}

fn file_mtime_unix_secs(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|st| st.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

/// Collects local save metadata from the Local Vault (or Steam `userdata/.../remote` fallback
/// when the Vault has no files for display).
pub(crate) fn collect_local_save_files(
    steam_path: &Path,
    vault_path: &Path,
    account_id: u32,
    app_id: u32,
) -> LocalSavesSnapshot {
    if account_id == 0 || is_system_app_id(app_id) {
        return LocalSavesSnapshot::default();
    }

    let vault_app_dir = vault_path
        .join(account_id.to_string())
        .join(app_id.to_string());
    let manifest_path = vault_app_dir.join("manifest.tsv");
    let manifest_opt = fs::read_to_string(&manifest_path)
        .ok()
        .map(|c| parse_manifest(&c));
    let local_cn = manifest_opt.as_ref().map(|m| m.change_number).unwrap_or(0);

    let mut files: Vec<CloudSaveFileDto> = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut max_ts: Option<u64> = None;

    if vault_app_dir.exists() {
        let files_dir = vault_app_dir.join("files");
        let scan_root = if files_dir.is_dir() {
            files_dir.as_path()
        } else {
            vault_app_dir.as_path()
        };

        let mut collected: Vec<(String, PathBuf)> = Vec::new();
        collect_files_recursive(scan_root, scan_root, &mut collected);

        for (raw_rel, full_path) in collected {
            let (tok_from_rel, clean_rel) = split_root_token(&raw_rel);
            let rel = sanitize_rel_path(&clean_rel);
            if is_ignored_save_rel_path(&rel) {
                continue;
            }
            let manifest_rec = manifest_opt.as_ref().and_then(|m| m.files.get(&rel));
            let size = fs::metadata(&full_path)
                .map(|m| m.len())
                .ok()
                .or_else(|| manifest_rec.map(|r| r.raw_size))
                .unwrap_or(0);
            let root_token = manifest_rec
                .map(|r| {
                    if !r.root_token.is_empty() {
                        r.root_token.clone()
                    } else {
                        manifest_opt
                            .as_ref()
                            .map(|m| m.default_root_token.clone())
                            .unwrap_or_default()
                    }
                })
                .filter(|t| !t.is_empty())
                .unwrap_or(tok_from_rel);
            let ts = manifest_rec
                .and_then(|r| if r.timestamp > 0 { Some(r.timestamp) } else { None })
                .or_else(|| file_mtime_unix_secs(&full_path));
            let sha1_hex = manifest_rec.map(|r| to_hex(&r.sha1));

            if let Some(t) = ts {
                max_ts = Some(max_ts.map_or(t, |cur| cur.max(t)));
            }
            total_bytes = total_bytes.saturating_add(size);
            files.push(CloudSaveFileDto {
                filename: rel,
                root_token,
                size,
                size_formatted: format_size(size),
                timestamp: ts,
                sha1_hex,
            });
        }
    }

    // Fallback to Steam userdata/remote strictly for read-only display when Vault is empty
    if files.is_empty() {
        let remote_dir = steam_path
            .join("userdata")
            .join(account_id.to_string())
            .join(app_id.to_string())
            .join("remote");
        if remote_dir.is_dir() {
            let mut collected: Vec<(String, PathBuf)> = Vec::new();
            collect_files_recursive(&remote_dir, &remote_dir, &mut collected);
            for (raw_rel, full_path) in collected {
                let (_, clean_rel) = split_root_token(&raw_rel);
                let rel = sanitize_rel_path(&clean_rel);
                if is_ignored_save_rel_path(&rel) {
                    continue;
                }
                let size = fs::metadata(&full_path).map(|m| m.len()).unwrap_or(0);
                let ts = file_mtime_unix_secs(&full_path);
                if let Some(t) = ts {
                    max_ts = Some(max_ts.map_or(t, |cur| cur.max(t)));
                }
                total_bytes = total_bytes.saturating_add(size);
                files.push(CloudSaveFileDto {
                    filename: rel,
                    root_token: String::new(),
                    size,
                    size_formatted: format_size(size),
                    timestamp: ts,
                    sha1_hex: None,
                });
            }
        }
    }

    files.sort_by(|a, b| a.filename.cmp(&b.filename));
    let file_count = files.len();

    LocalSavesSnapshot {
        change_number: local_cn,
        last_modified_ts: max_ts,
        file_count,
        total_bytes,
        files,
    }
}

/// Validates all staged files (path sanitization + SHA-1 integrity) and atomically promotes them
/// into `<vault_path>/<account_id>/<app_id>/files/` + `manifest.tsv`, strictly isolating AutoCloud
/// files (`root_token != ""`) from `Steam/userdata/<account_id>/<app_id>/remote` (R04).
pub(crate) fn promote_staged_saves_to_vault(
    staging_dir: &Path,
    vault_path: &Path,
    steam_path: &Path,
    account_id: u32,
    app_id: u32,
    staged_files: &[StagedSaveFile],
    cloud_manifest: &ManifestData,
    local_cn: u64,
) -> Result<ManifestData, String> {
    if account_id == 0 || is_system_app_id(app_id) {
        let _ = fs::remove_dir_all(staging_dir);
        return Err("Invalid account_id or system app_id".to_string());
    }
    if staged_files.is_empty() {
        let _ = fs::remove_dir_all(staging_dir);
        return Err("No staged files to promote".to_string());
    }

    struct ValidatedFile {
        safe_rel: String,
        effective_root_token: String,
        bytes: Vec<u8>,
        sha1: [u8; 20],
        timestamp: u64,
        platforms_to_sync: u32,
    }

    let mut validated: Vec<ValidatedFile> = Vec::with_capacity(staged_files.len());
    for sf in staged_files {
        let (tok_from_name, clean_name) = split_root_token(&sf.raw_filename);
        let safe_rel = sanitize_rel_path(&clean_name);
        if safe_rel.is_empty() || is_ignored_save_rel_path(&safe_rel) {
            let _ = fs::remove_dir_all(staging_dir);
            return Err(format!("Invalid save path: {}", sf.raw_filename));
        }

        let bytes = match fs::read(&sf.staged_path) {
            Ok(b) => b,
            Err(e) => {
                let _ = fs::remove_dir_all(staging_dir);
                return Err(format!(
                    "Missing or unreadable staged file '{}': {}",
                    safe_rel, e
                ));
            }
        };

        let actual_sha1 = sha1_digest(&bytes);
        if let Some(expected) = sf.expected_sha1 {
            if actual_sha1 != expected {
                let _ = fs::remove_dir_all(staging_dir);
                return Err(format!(
                    "SHA-1 mismatch for '{}': expected {}, got {}",
                    safe_rel,
                    to_hex(&expected),
                    to_hex(&actual_sha1)
                ));
            }
        }

        let effective_root_token = if !sf.root_token.is_empty() {
            let (norm_tok, _) = split_root_token(&sf.root_token);
            if !norm_tok.is_empty() {
                norm_tok
            } else {
                sf.root_token.clone()
            }
        } else if !tok_from_name.is_empty() {
            tok_from_name
        } else {
            cloud_manifest.default_root_token.clone()
        };

        let ts = if sf.timestamp > 0 {
            sf.timestamp
        } else {
            file_mtime_unix_secs(&sf.staged_path).unwrap_or_else(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            })
        };

        validated.push(ValidatedFile {
            safe_rel,
            effective_root_token,
            bytes,
            sha1: actual_sha1,
            timestamp: ts,
            platforms_to_sync: if sf.platforms_to_sync == 0 {
                0xFFFF_FFFF
            } else {
                sf.platforms_to_sync
            },
        });
    }

    let vault_app_dir = vault_path
        .join(account_id.to_string())
        .join(app_id.to_string());
    let vault_files_dir = vault_app_dir.join("files");
    if let Err(e) = fs::create_dir_all(&vault_files_dir) {
        let _ = fs::remove_dir_all(staging_dir);
        return Err(format!("Failed to create vault directory: {}", e));
    }

    let mut final_manifest = ManifestData {
        change_number: cloud_manifest.change_number.max(local_cn).max(1),
        app_build_id: cloud_manifest.app_build_id,
        default_root_token: cloud_manifest.default_root_token.clone(),
        files: HashMap::new(),
    };

    let userdata_acct_dir = steam_path.join("userdata").join(account_id.to_string());
    let can_mirror_userdata = userdata_acct_dir.is_dir();

    // Transactional rollback journal: record backups of overwritten files and track newly created
    // files so any partial I/O failure before manifest.tsv is committed restores both Local Vault
    // and Steam userdata/remote cleanly.
    struct FileRollbackRecord {
        dest_path: PathBuf,
        backup_path: Option<PathBuf>,
    }

    fn rollback_file_journal(journal: &[FileRollbackRecord]) {
        for rec in journal.iter().rev() {
            if let Some(ref bak) = rec.backup_path {
                if let Ok(orig_bytes) = fs::read(bak) {
                    let _ = fs::write(&rec.dest_path, orig_bytes);
                }
            } else {
                let _ = fs::remove_file(&rec.dest_path);
            }
        }
    }

    fn write_file_transactional(
        dest_path: &Path,
        bytes: &[u8],
        backup_dir: &Path,
        seq: &mut usize,
        journal: &mut Vec<FileRollbackRecord>,
    ) -> Result<(), String> {
        if dest_path.is_dir() {
            return Err(format!(
                "Destination path '{}' is a directory",
                dest_path.display()
            ));
        }

        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "Failed to create parent directory '{}': {}",
                    parent.display(),
                    e
                )
            })?;
        }

        let backup_path = if dest_path.exists() {
            let bak = backup_dir.join(format!("bak_{}", *seq));
            *seq += 1;
            let orig_bytes = fs::read(dest_path).map_err(|e| {
                format!(
                    "Failed to backup existing file '{}': {}",
                    dest_path.display(),
                    e
                )
            })?;
            fs::write(&bak, &orig_bytes).map_err(|e| {
                format!(
                    "Failed to write rollback backup for '{}': {}",
                    dest_path.display(),
                    e
                )
            })?;
            Some(bak)
        } else {
            None
        };

        journal.push(FileRollbackRecord {
            dest_path: dest_path.to_path_buf(),
            backup_path,
        });

        fs::write(dest_path, bytes)
            .map_err(|e| format!("Failed to write file '{}': {}", dest_path.display(), e))
    }

    let rollback_backup_dir = staging_dir.join(".cr_rollback_bak");
    if let Err(e) = fs::create_dir_all(&rollback_backup_dir) {
        let _ = fs::remove_dir_all(staging_dir);
        return Err(format!("Failed to create rollback backup directory: {}", e));
    }

    let mut journal: Vec<FileRollbackRecord> = Vec::new();
    let mut backup_seq: usize = 0;

    for vf in validated {
        let dest_vault = vault_files_dir.join(&vf.safe_rel);
        if let Err(e) = write_file_transactional(
            &dest_vault,
            &vf.bytes,
            &rollback_backup_dir,
            &mut backup_seq,
            &mut journal,
        ) {
            rollback_file_journal(&journal);
            let _ = fs::remove_dir_all(staging_dir);
            return Err(format!("Failed to write vault file '{}': {}", vf.safe_rel, e));
        }

        // Strict AutoCloud isolation (R04): ONLY mirror into Steam userdata/<acct>/<app>/remote
        // when effective_root_token is empty. Never mirror AutoCloud files (%WinMyDocuments%, etc.).
        if vf.effective_root_token.is_empty() && can_mirror_userdata {
            let dest_remote = userdata_acct_dir
                .join(app_id.to_string())
                .join("remote")
                .join(&vf.safe_rel);
            if let Err(e) = write_file_transactional(
                &dest_remote,
                &vf.bytes,
                &rollback_backup_dir,
                &mut backup_seq,
                &mut journal,
            ) {
                rollback_file_journal(&journal);
                let _ = fs::remove_dir_all(staging_dir);
                return Err(format!(
                    "Failed to mirror userdata file '{}': {}",
                    vf.safe_rel, e
                ));
            }
        }

        final_manifest.files.insert(
            vf.safe_rel.clone(),
            ManifestFileRecord {
                filename: vf.safe_rel,
                root_token: vf.effective_root_token,
                sha1: vf.sha1,
                timestamp: vf.timestamp,
                raw_size: vf.bytes.len() as u64,
                platforms_to_sync: vf.platforms_to_sync,
            },
        );
    }

    let manifest_tsv = serialize_manifest(&final_manifest);
    let manifest_path = vault_app_dir.join("manifest.tsv");
    let manifest_tmp = vault_app_dir.join("manifest.tsv.tmp");
    let manifest_write_res = if fs::write(&manifest_tmp, manifest_tsv.as_bytes()).is_ok() {
        if fs::rename(&manifest_tmp, &manifest_path).is_err() {
            let _ = fs::remove_file(&manifest_tmp);
            fs::write(&manifest_path, manifest_tsv.as_bytes())
        } else {
            Ok(())
        }
    } else {
        fs::write(&manifest_path, manifest_tsv.as_bytes())
    };

    if let Err(e) = manifest_write_res {
        rollback_file_journal(&journal);
        let _ = fs::remove_dir_all(staging_dir);
        return Err(format!("Failed to write manifest.tsv: {}", e));
    }

    let _ = fs::remove_dir_all(staging_dir);
    Ok(final_manifest)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteDriveFile {
    pub file_id: String,
    pub rel_path: String,
    pub root_token: String,
    pub size: u64,
    pub timestamp: Option<u64>,
}

#[derive(Clone, Debug)]
pub(crate) struct ReconciledDownloadItem {
    pub remote_file: RemoteDriveFile,
    pub manifest_rel_path: String,
    pub root_token: String,
    pub expected_sha1: Option<[u8; 20]>,
    pub timestamp: u64,
    pub platforms_to_sync: u32,
}

/// Reconciles Drive files against `cloud_manifest`:
/// - When `has_manifest && !cloud_manifest.files.is_empty()`: selects ONLY files declared in
///   `cloud_manifest.files` (ignoring extra/deleted files in the Drive folder outside the manifest)
///   and returns `Err(missing_rel_paths)` if any declared file is absent in Drive.
/// - When there is no manifest (or empty manifest — legacy folder): maps `remote_files` directly.
pub(crate) fn reconcile_remote_files_with_manifest(
    has_manifest: bool,
    cloud_manifest: &ManifestData,
    remote_files: &[RemoteDriveFile],
) -> Result<Vec<ReconciledDownloadItem>, Vec<String>> {
    if has_manifest && !cloud_manifest.files.is_empty() {
        let mut by_exact: HashMap<&str, &RemoteDriveFile> = HashMap::with_capacity(remote_files.len());
        let mut by_lower: HashMap<String, &RemoteDriveFile> = HashMap::with_capacity(remote_files.len());
        for rf in remote_files {
            by_exact.entry(rf.rel_path.as_str()).or_insert(rf);
            by_lower
                .entry(rf.rel_path.to_ascii_lowercase())
                .or_insert(rf);
        }

        let mut items: Vec<ReconciledDownloadItem> = Vec::with_capacity(cloud_manifest.files.len());
        let mut missing: Vec<String> = Vec::new();
        let mut seen_rel: HashSet<String> = HashSet::new();

        for rec in cloud_manifest.files.values() {
            let (tok_from_name, clean) = split_root_token(&rec.filename);
            let safe_rel = sanitize_rel_path(&clean);
            if is_ignored_save_rel_path(&safe_rel) {
                continue;
            }
            if !seen_rel.insert(safe_rel.clone()) {
                continue;
            }

            let matched = by_exact
                .get(safe_rel.as_str())
                .copied()
                .or_else(|| by_lower.get(&safe_rel.to_ascii_lowercase()).copied());

            let Some(rf) = matched else {
                missing.push(safe_rel);
                continue;
            };

            let root_token = if !rec.root_token.is_empty() {
                rec.root_token.clone()
            } else if !tok_from_name.is_empty() {
                tok_from_name
            } else {
                cloud_manifest.default_root_token.clone()
            };

            let ts = if rec.timestamp > 0 {
                rec.timestamp
            } else {
                rf.timestamp.unwrap_or(0)
            };

            items.push(ReconciledDownloadItem {
                remote_file: rf.clone(),
                manifest_rel_path: safe_rel,
                root_token,
                expected_sha1: Some(rec.sha1),
                timestamp: ts,
                platforms_to_sync: if rec.platforms_to_sync == 0 {
                    0xFFFF_FFFF
                } else {
                    rec.platforms_to_sync
                },
            });
        }

        if !missing.is_empty() {
            missing.sort();
            return Err(missing);
        }

        items.sort_by(|a, b| a.manifest_rel_path.cmp(&b.manifest_rel_path));
        return Ok(items);
    }

    let mut items: Vec<ReconciledDownloadItem> = remote_files
        .iter()
        .map(|rf| {
            let root_token = if !rf.root_token.is_empty() {
                rf.root_token.clone()
            } else {
                cloud_manifest.default_root_token.clone()
            };
            ReconciledDownloadItem {
                remote_file: rf.clone(),
                manifest_rel_path: rf.rel_path.clone(),
                root_token,
                expected_sha1: None,
                timestamp: rf.timestamp.unwrap_or(0),
                platforms_to_sync: 0xFFFF_FFFF,
            }
        })
        .collect();
    items.sort_by(|a, b| a.manifest_rel_path.cmp(&b.manifest_rel_path));
    Ok(items)
}

#[allow(dead_code)]
pub(crate) fn collect_drive_files_recursive_with_lister<FList>(
    items: Vec<DriveFileItem>,
    prefix: &str,
    current_root_token: &str,
    depth: usize,
    list_files: &mut FList,
    out: &mut Vec<RemoteDriveFile>,
) -> DriveListStatus<()>
where
    FList: FnMut(&str) -> DriveListStatus<Vec<DriveFileItem>>,
{
    if depth > MAX_CLOUD_RECURSION_DEPTH {
        return DriveListStatus::Ok(());
    }
    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return DriveListStatus::Error(rate_limit_cooldown_diagnostic(rem_ms));
    }
    for item in items {
        if let Some(rem_ms) = current_global_rate_limit_ms() {
            return DriveListStatus::Error(rate_limit_cooldown_diagnostic(rem_ms));
        }
        if item.mime_type == DRIVE_FOLDER_MIME {
            let (next_prefix, next_token) = if is_token_folder_name(&item.name) {
                let tok = if current_root_token.is_empty() {
                    item.name.trim().to_string()
                } else {
                    current_root_token.to_string()
                };
                (prefix.to_string(), tok)
            } else {
                let p = if prefix.is_empty() {
                    item.name.clone()
                } else {
                    format!("{}/{}", prefix, item.name)
                };
                (p, current_root_token.to_string())
            };
            match list_files(&item.id) {
                DriveListStatus::Ok(children) => {
                    match collect_drive_files_recursive_with_lister(
                        children,
                        &next_prefix,
                        &next_token,
                        depth + 1,
                        list_files,
                        out,
                    ) {
                        DriveListStatus::Ok(()) => {}
                        other => return other,
                    }
                }
                DriveListStatus::AuthExpired => return DriveListStatus::AuthExpired,
                DriveListStatus::Error(detail) => return DriveListStatus::Error(detail),
            }
        } else {
            let raw_rel = if prefix.is_empty() {
                item.name.clone()
            } else {
                format!("{}/{}", prefix, item.name)
            };
            let (tok_from_rel, clean) = split_root_token(&raw_rel);
            let rel = sanitize_rel_path(&clean);
            if is_ignored_save_rel_path(&rel) {
                continue;
            }
            let effective_token = if !current_root_token.is_empty() {
                current_root_token.to_string()
            } else {
                tok_from_rel
            };
            let ts = item
                .modified_time
                .as_deref()
                .and_then(parse_rfc3339_to_unix_secs);
            out.push(RemoteDriveFile {
                file_id: item.id,
                rel_path: rel,
                root_token: effective_token,
                size: item.size,
                timestamp: ts,
            });
        }
    }
    DriveListStatus::Ok(())
}

fn manifest_to_cloud_save_dtos(
    manifest: &ManifestData,
    manifest_modified_ts: Option<u64>,
) -> (Vec<CloudSaveFileDto>, Option<u64>) {
    let mut files: Vec<CloudSaveFileDto> = Vec::new();
    let mut max_ts: Option<u64> = None;

    for rec in manifest.files.values() {
        let (_, clean) = split_root_token(&rec.filename);
        let safe_rel = sanitize_rel_path(&clean);
        if is_ignored_save_rel_path(&safe_rel) {
            continue;
        }
        let ts = if rec.timestamp > 0 {
            Some(rec.timestamp)
        } else {
            None
        };
        if let Some(t) = ts {
            max_ts = Some(max_ts.map_or(t, |cur| cur.max(t)));
        }
        let root_token = if !rec.root_token.is_empty() {
            rec.root_token.clone()
        } else {
            manifest.default_root_token.clone()
        };
        files.push(CloudSaveFileDto {
            filename: safe_rel,
            root_token,
            size: rec.raw_size,
            size_formatted: format_size(rec.raw_size),
            timestamp: ts,
            sha1_hex: Some(to_hex(&rec.sha1)),
        });
    }

    files.sort_by(|a, b| a.filename.cmp(&b.filename));
    let last_sync_ts = max_ts.or(manifest_modified_ts);
    (files, last_sync_ts)
}

#[allow(dead_code)]
pub(crate) fn inspect_cloud_app_folder_with_ops<FList, FDownload>(
    account_id: u32,
    app_id: u32,
    app_folder_id: &str,
    mut list_files: FList,
    mut download_file: FDownload,
) -> DriveListStatus<CachedCloudApp>
where
    FList: FnMut(&str) -> DriveListStatus<Vec<DriveFileItem>>,
    FDownload: FnMut(&str) -> DriveListStatus<Vec<u8>>,
{
    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return DriveListStatus::Error(rate_limit_cooldown_diagnostic(rem_ms));
    }

    let root_items = match list_files(app_folder_id) {
        DriveListStatus::Ok(items) => items,
        DriveListStatus::AuthExpired => return DriveListStatus::AuthExpired,
        DriveListStatus::Error(detail) => return DriveListStatus::Error(detail),
    };

    let manifest_item = root_items
        .iter()
        .find(|it| it.mime_type != DRIVE_FOLDER_MIME && it.name.eq_ignore_ascii_case("manifest.tsv"))
        .cloned();

    if let Some(ref m_item) = manifest_item {
        let bytes = match download_file(&m_item.id) {
            DriveListStatus::Ok(b) => b,
            DriveListStatus::AuthExpired => return DriveListStatus::AuthExpired,
            // Never fall back to recursive traversal when manifest.tsv exists and download failed!
            DriveListStatus::Error(detail) => return DriveListStatus::Error(detail),
        };
        let text = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(_) => return DriveListStatus::Error("manifest_invalid_utf8".to_string()),
        };

        let manifest = parse_manifest(&text);
        let mut files: Vec<CloudSaveFileDto> = Vec::new();
        let mut max_ts: Option<u64> = None;

        for rec in manifest.files.values() {
            let (_, clean) = split_root_token(&rec.filename);
            let safe_rel = sanitize_rel_path(&clean);
            if is_ignored_save_rel_path(&safe_rel) {
                continue;
            }
            let ts = if rec.timestamp > 0 {
                Some(rec.timestamp)
            } else {
                None
            };
            if let Some(t) = ts {
                max_ts = Some(max_ts.map_or(t, |cur| cur.max(t)));
            }
            let root_token = if !rec.root_token.is_empty() {
                rec.root_token.clone()
            } else {
                manifest.default_root_token.clone()
            };
            files.push(CloudSaveFileDto {
                filename: safe_rel,
                root_token,
                size: rec.raw_size,
                size_formatted: format_size(rec.raw_size),
                timestamp: ts,
                sha1_hex: Some(to_hex(&rec.sha1)),
            });
        }

        files.sort_by(|a, b| a.filename.cmp(&b.filename));
        let last_sync_ts = max_ts.or_else(|| {
            m_item
                .modified_time
                .as_deref()
                .and_then(parse_rfc3339_to_unix_secs)
        });

        let cached = CachedCloudApp {
            account_id,
            app_id,
            app_folder_id: app_folder_id.to_string(),
            change_number: manifest.change_number,
            has_manifest: true,
            last_sync_ts,
            files,
            manifest_opt: Some(manifest),
            cached_at: Instant::now(),
        };
        return DriveListStatus::Ok(cached);
    }

    // Legacy cloud folder genuinely without manifest.tsv: traverse recursively (bounded depth 10),
    // preserving AutoCloud %Token% subfolders (R04).
    let mut remote_files: Vec<RemoteDriveFile> = Vec::new();
    match collect_drive_files_recursive_with_lister(
        root_items,
        "",
        "",
        0,
        &mut list_files,
        &mut remote_files,
    ) {
        DriveListStatus::Ok(()) => {}
        DriveListStatus::AuthExpired => return DriveListStatus::AuthExpired,
        DriveListStatus::Error(detail) => return DriveListStatus::Error(detail),
    }

    let mut max_ts: Option<u64> = None;
    let mut files: Vec<CloudSaveFileDto> = Vec::with_capacity(remote_files.len());
    for rf in remote_files {
        if let Some(t) = rf.timestamp {
            max_ts = Some(max_ts.map_or(t, |cur| cur.max(t)));
        }
        files.push(CloudSaveFileDto {
            filename: rf.rel_path,
            root_token: rf.root_token,
            size: rf.size,
            size_formatted: format_size(rf.size),
            timestamp: rf.timestamp,
            sha1_hex: None,
        });
    }
    files.sort_by(|a, b| a.filename.cmp(&b.filename));

    DriveListStatus::Ok(CachedCloudApp {
        account_id,
        app_id,
        app_folder_id: app_folder_id.to_string(),
        change_number: 0,
        has_manifest: false,
        last_sync_ts: max_ts,
        files,
        manifest_opt: None,
        cached_at: Instant::now(),
    })
}

fn build_local_acf_names_map(steam_path: &Path) -> HashMap<u32, String> {
    crate::games_catalog::scan_installed_steam_apps(steam_path)
        .into_iter()
        .filter_map(|(id, name_opt)| name_opt.map(|n| (id, n)))
        .collect()
}

fn empty_folders_discovery_result(
    status: &str,
    account_mode: &str,
    active_local_account: u32,
    from_cache: bool,
    rate_limited: bool,
    retry_after_ms: Option<u64>,
    message: String,
    error: Option<String>,
) -> CloudFoldersDiscoveryResultDto {
    CloudFoldersDiscoveryResultDto {
        status: status.to_string(),
        account_mode: account_mode.to_string(),
        active_local_account,
        accounts_found: Vec::new(),
        multiple_accounts: false,
        games_count: 0,
        ready_count: 0,
        pending_count: 0,
        saves_count: 0,
        total_bytes: 0,
        total_size_formatted: format_size(0),
        from_cache,
        rate_limited,
        retry_after_ms,
        games: Vec::new(),
        message,
        error,
    }
}

fn build_cloud_folder_game_dto(
    acct_id: u32,
    app_id: u32,
    folder_id: String,
    details_state: &str,
    cached_item: Option<&PersistedCloudCatalogItem>,
    acf_names: &HashMap<u32, String>,
    cached_names: &HashMap<u32, String>,
) -> CloudFolderGameDto {
    let resolved_name = acf_names
        .get(&app_id)
        .cloned()
        .or_else(|| {
            cached_names
                .get(&app_id)
                .filter(|n| !is_placeholder_app_name(app_id, n))
                .cloned()
        })
        .unwrap_or_else(|| format!("AppID {}", app_id));
    let name_resolved = !is_placeholder_app_name(app_id, &resolved_name);

    let (file_count, total_bytes, last_sync_ts, change_number, has_manifest) =
        if let Some(item) = cached_item.filter(|it| it.details_loaded) {
            let bytes: u64 = item.files.iter().map(|f| f.size).sum();
            (
                item.files.len(),
                bytes,
                item.last_sync_ts,
                item.change_number,
                item.has_manifest,
            )
        } else {
            (0, 0, None, 0, false)
        };

    let has_stats = cached_item.map(|it| it.has_stats).unwrap_or(false);

    CloudFolderGameDto {
        account_id: acct_id,
        app_id,
        folder_id,
        name: resolved_name,
        name_resolved,
        details_state: details_state.to_string(),
        file_count,
        total_bytes,
        total_size_formatted: format_size(total_bytes),
        last_sync_ts,
        change_number,
        has_manifest,
        has_stats,
        cover_url: format!(
            "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/library_600x900.jpg",
            app_id
        ),
        hero_url: format!(
            "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/library_hero.jpg",
            app_id
        ),
        header_url: format!(
            "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/header.jpg",
            app_id
        ),
    }
}

fn determine_phase1_account_mode(active_local_account: u32, accounts_found: &[u32]) -> &'static str {
    if accounts_found.is_empty() {
        "none"
    } else if active_local_account > 0 && accounts_found.len() == 1 && accounts_found[0] == active_local_account {
        "active_account"
    } else if active_local_account > 0 && accounts_found.contains(&active_local_account) {
        "all_accounts"
    } else {
        "all_accounts_fallback"
    }
}

fn sort_cloud_folder_games(games: &mut [CloudFolderGameDto], active_local_account: u32) {
    games.sort_by(|a, b| {
        let a_active = active_local_account > 0 && a.account_id == active_local_account;
        let b_active = active_local_account > 0 && b.account_id == active_local_account;
        b_active
            .cmp(&a_active)
            .then_with(|| b.last_sync_ts.unwrap_or(0).cmp(&a.last_sync_ts.unwrap_or(0)))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.app_id.cmp(&b.app_id))
            .then_with(|| a.account_id.cmp(&b.account_id))
    });
}

fn hydrate_memory_cache_from_persisted_item(item: &PersistedCloudCatalogItem) {
    if !item.details_loaded {
        return;
    }
    cache_put_cloud_app(CachedCloudApp {
        account_id: item.account_id,
        app_id: item.app_id,
        app_folder_id: item.folder_id.clone(),
        change_number: item.change_number,
        has_manifest: item.has_manifest,
        last_sync_ts: item.last_sync_ts,
        files: item.files.clone(),
        manifest_opt: None,
        cached_at: Instant::now(),
    });
}

fn load_cached_cloud_catalog_impl(
    steam_path: &Path,
    vault_path: &Path,
    account_id: Option<u32>,
) -> CloudFoldersDiscoveryResultDto {
    let lang = crate::i18n::current_lang(Some(steam_path));
    let is_pt = lang.is_pt();
    let active_local_account = resolve_target_steam_account(steam_path, vault_path, account_id);

    let Some(token_path) = crate::orphans::find_or_create_gdrive_token_file(steam_path) else {
        return empty_folders_discovery_result(
            "not_connected",
            "none",
            active_local_account,
            false,
            false,
            None,
            if is_pt {
                "Google Drive não conectado.".to_string()
            } else {
                "Google Drive not connected.".to_string()
            },
            None,
        );
    };

    let Some(fp) = compute_account_fingerprint(&token_path) else {
        return empty_folders_discovery_result(
            "miss",
            "none",
            active_local_account,
            false,
            false,
            None,
            String::new(),
            None,
        );
    };

    let Some(cache) = load_persisted_cloud_cache(&fp) else {
        return empty_folders_discovery_result(
            "miss",
            "none",
            active_local_account,
            false,
            false,
            None,
            String::new(),
            None,
        );
    };

    let acf_names = build_local_acf_names_map(steam_path);
    let cached_names = load_app_names_cache();

    let mut games: Vec<CloudFolderGameDto> = Vec::with_capacity(cache.items.len());
    let mut ready_count: usize = 0;
    let mut pending_count: usize = 0;
    let mut saves_count: usize = 0;
    let mut total_bytes: u64 = 0;
    let mut accounts_found: Vec<u32> = Vec::new();

    for item in &cache.items {
        if item.account_id == 0 || is_system_app_id(item.app_id) {
            continue;
        }
        if !accounts_found.contains(&item.account_id) {
            accounts_found.push(item.account_id);
        }
        let details_state = if item.details_loaded {
            hydrate_memory_cache_from_persisted_item(item);
            ready_count += 1;
            "ready"
        } else {
            pending_count += 1;
            "pending"
        };
        let dto = build_cloud_folder_game_dto(
            item.account_id,
            item.app_id,
            item.folder_id.clone(),
            details_state,
            Some(item),
            &acf_names,
            &cached_names,
        );
        if item.details_loaded {
            saves_count = saves_count.saturating_add(dto.file_count);
            total_bytes = total_bytes.saturating_add(dto.total_bytes);
        }
        games.push(dto);
    }

    accounts_found.sort_unstable();
    sort_cloud_folder_games(&mut games, active_local_account);

    let account_mode = determine_phase1_account_mode(active_local_account, &accounts_found);
    let multiple_accounts = accounts_found.len() > 1;
    let games_count = games.len();
    let total_size_formatted = format_size(total_bytes);
    let message = if games_count == 0 {
        if is_pt {
            "Nenhum jogo ou save encontrado no Google Drive.".to_string()
        } else {
            "No games or saves found on Google Drive.".to_string()
        }
    } else if is_pt {
        format!(
            "{} jogo(s) carregado(s) do cache salvo da nuvem.",
            games_count
        )
    } else {
        format!(
            "{} game(s) loaded from saved cloud catalog.",
            games_count
        )
    };

    CloudFoldersDiscoveryResultDto {
        status: "cached".to_string(),
        account_mode: account_mode.to_string(),
        active_local_account,
        accounts_found,
        multiple_accounts,
        games_count,
        ready_count,
        pending_count,
        saves_count,
        total_bytes,
        total_size_formatted,
        from_cache: true,
        rate_limited: false,
        retry_after_ms: None,
        games,
        message,
        error: None,
    }
}

pub(crate) fn discover_cloud_game_folders_with_snapshot<F>(
    steam_path: &Path,
    cache_path: &Path,
    account_fingerprint: Option<&str>,
    active_local_account: u32,
    force_refresh: bool,
    is_pt: bool,
    fetch_snapshot_items: F,
) -> CloudFoldersDiscoveryResultDto
where
    F: FnMut() -> DriveListStatus<Vec<DriveSnapshotItem>>,
{
    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return empty_folders_discovery_result(
            "error",
            "none",
            active_local_account,
            false,
            true,
            Some(rem_ms),
            rate_limit_pause_message(is_pt, rem_ms),
            Some("rate_limit_cooldown".to_string()),
        );
    }

    let _inspect_gate = gui_cloud_inspect_gate()
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return empty_folders_discovery_result(
            "error",
            "none",
            active_local_account,
            false,
            true,
            Some(rem_ms),
            rate_limit_pause_message(is_pt, rem_ms),
            Some("rate_limit_cooldown".to_string()),
        );
    }

    let fp_str = account_fingerprint.unwrap_or("");
    let snap = match fetch_or_reuse_cloud_snapshot_with_fetcher(
        fp_str,
        active_local_account,
        force_refresh,
        fetch_snapshot_items,
    ) {
        DriveListStatus::Ok(s) => s,
        DriveListStatus::AuthExpired => {
            return empty_folders_discovery_result(
                "auth_expired",
                "none",
                active_local_account,
                false,
                false,
                None,
                if is_pt {
                    "Sessão do Google Drive expirada. Reconecte sua conta para consultar seus backups.".to_string()
                } else {
                    "Google Drive session expired. Reconnect your account to inspect your backups.".to_string()
                },
                Some("auth_expired".to_string()),
            );
        }
        DriveListStatus::Error(detail) => {
            let rate_limited =
                is_rate_limited_diagnostic(&detail) || current_global_rate_limit_ms().is_some();
            let rem_ms = if rate_limited {
                Some(current_global_rate_limit_ms().unwrap_or(15_000))
            } else {
                None
            };
            let message = if let Some(ms) = rem_ms {
                rate_limit_pause_message(is_pt, ms)
            } else if is_pt {
                "Erro ao consultar os jogos salvos no Google Drive. Tente novamente.".to_string()
            } else {
                "Error querying saved games on Google Drive. Please try again.".to_string()
            };
            return empty_folders_discovery_result(
                "error",
                "none",
                active_local_account,
                false,
                rate_limited,
                rem_ms,
                message,
                Some(format_cloud_error_code("drive_snapshot_list_error", &detail)),
            );
        }
    };

    let (accounts_found, persisted_items): (Vec<u32>, Vec<PersistedCloudCatalogItem>) =
        if let Some(fp) = account_fingerprint.filter(|s| !s.trim().is_empty()) {
            let _guard = cloud_catalog_cache_lock()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let persisted = upsert_persisted_cloud_snapshot_at_path(
                cache_path,
                fp,
                active_local_account,
                &snap.tree,
            );
            (persisted.accounts_found, persisted.items)
        } else {
            let now = current_unix_secs();
            let items: Vec<PersistedCloudCatalogItem> = snap
                .tree
                .apps
                .iter()
                .map(|entry| {
                    let (change_number, files) = snapshot_entry_to_save_dtos(entry, None);
                    PersistedCloudCatalogItem {
                        account_id: entry.account_id,
                        app_id: entry.app_id,
                        folder_id: entry.folder_id.clone(),
                        details_loaded: true,
                        change_number,
                        has_manifest: entry.has_manifest,
                        manifest_md5: entry.manifest_md5.clone(),
                        last_sync_ts: entry.last_sync_ts,
                        files,
                        inspected_at_ts: Some(now),
                        has_stats: entry.has_stats,
                        stats_file_id: entry.stats_file_id.clone(),
                        stats_md5: entry.stats_md5.clone(),
                        stats_modified_ts: entry.stats_modified_ts,
                        stats_meta_checked: true,
                    }
                })
                .collect();
            (snap.tree.accounts_found.clone(), items)
        };

    if persisted_items.is_empty() {
        return empty_folders_discovery_result(
            "empty",
            "none",
            active_local_account,
            false,
            false,
            None,
            if is_pt {
                "Nenhum jogo ou save encontrado no Google Drive.".to_string()
            } else {
                "No games or saves found on Google Drive.".to_string()
            },
            None,
        );
    }

    let acf_names = build_local_acf_names_map(steam_path);
    let cached_names = load_app_names_cache();

    let mut games: Vec<CloudFolderGameDto> = Vec::with_capacity(persisted_items.len());
    let mut saves_count: usize = 0;
    let mut total_bytes: u64 = 0;

    for item in &persisted_items {
        hydrate_memory_cache_from_persisted_item(item);
        let dto = build_cloud_folder_game_dto(
            item.account_id,
            item.app_id,
            item.folder_id.clone(),
            "ready",
            Some(item),
            &acf_names,
            &cached_names,
        );
        saves_count = saves_count.saturating_add(dto.file_count);
        total_bytes = total_bytes.saturating_add(dto.total_bytes);
        games.push(dto);
    }

    sort_cloud_folder_games(&mut games, active_local_account);

    let account_mode = determine_phase1_account_mode(active_local_account, &accounts_found);
    let multiple_accounts = accounts_found.len() > 1;
    let games_count = games.len();
    let ready_count = games_count;
    let pending_count = 0usize;
    let total_size_formatted = format_size(total_bytes);
    let message = if is_pt {
        format!(
            "{} jogo(s) e {} arquivo(s) de save ({}) encontrados no Google Drive.",
            games_count, saves_count, total_size_formatted
        )
    } else {
        format!(
            "{} game(s) and {} save file(s) ({}) found on Google Drive.",
            games_count, saves_count, total_size_formatted
        )
    };

    CloudFoldersDiscoveryResultDto {
        status: "found".to_string(),
        account_mode: account_mode.to_string(),
        active_local_account,
        accounts_found,
        multiple_accounts,
        games_count,
        ready_count,
        pending_count,
        saves_count,
        total_bytes,
        total_size_formatted,
        from_cache: false,
        rate_limited: false,
        retry_after_ms: None,
        games,
        message,
        error: None,
    }
}

fn discover_cloud_game_folders_impl(
    steam_path: &Path,
    vault_path: &Path,
    account_id: Option<u32>,
    force_refresh: bool,
) -> CloudFoldersDiscoveryResultDto {
    let lang = crate::i18n::current_lang(Some(steam_path));
    let is_pt = lang.is_pt();
    let active_local_account = resolve_target_steam_account(steam_path, vault_path, account_id);

    let Some(token_path) = crate::orphans::find_or_create_gdrive_token_file(steam_path) else {
        clear_discovery_result_cache();
        return empty_folders_discovery_result(
            "not_connected",
            "none",
            active_local_account,
            false,
            false,
            None,
            if is_pt {
                "Google Drive não conectado.".to_string()
            } else {
                "Google Drive not connected.".to_string()
            },
            None,
        );
    };

    let fp = compute_account_fingerprint(&token_path);

    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return empty_folders_discovery_result(
            "error",
            "none",
            active_local_account,
            false,
            true,
            Some(rem_ms),
            rate_limit_pause_message(is_pt, rem_ms),
            Some("rate_limit_cooldown".to_string()),
        );
    }

    let (_active_guard, prev_active) = DiscoveryActiveGuard::enter();

    if force_refresh {
        if prev_active == 0 {
            clear_folder_cache();
        }
        clear_cloud_discovery_cache();
    }

    let token = match get_access_token_checked_with_options(&token_path, UI_DRIVE_OPTS) {
        DriveTokenStatus::Valid(tok) => tok,
        DriveTokenStatus::NotConfigured => {
            return empty_folders_discovery_result(
                "not_connected",
                "none",
                active_local_account,
                false,
                false,
                None,
                if is_pt {
                    "Google Drive não conectado.".to_string()
                } else {
                    "Google Drive not connected.".to_string()
                },
                None,
            );
        }
        DriveTokenStatus::AuthExpired => {
            return empty_folders_discovery_result(
                "auth_expired",
                "none",
                active_local_account,
                false,
                false,
                None,
                if is_pt {
                    "Sessão do Google Drive expirada. Reconecte sua conta para consultar seus backups.".to_string()
                } else {
                    "Google Drive session expired. Reconnect your account to inspect your backups.".to_string()
                },
                Some("auth_expired".to_string()),
            );
        }
        DriveTokenStatus::NetworkError => {
            return empty_folders_discovery_result(
                "error",
                "none",
                active_local_account,
                false,
                false,
                None,
                if is_pt {
                    "Não foi possível conectar ao Google Drive. Verifique sua conexão com a internet e tente novamente.".to_string()
                } else {
                    "Could not connect to Google Drive. Check your internet connection and try again.".to_string()
                },
                Some("network_error".to_string()),
            );
        }
    };

    let cache_path = get_cloud_catalog_cache_path();
    discover_cloud_game_folders_with_snapshot(
        steam_path,
        &cache_path,
        fp.as_deref(),
        active_local_account,
        force_refresh,
        is_pt,
        || list_all_drive_items_status_with_options(&token, UI_DRIVE_OPTS),
    )
}

fn make_inspect_result_error(
    status: &str,
    account_id: u32,
    app_id: u32,
    folder_id: Option<String>,
    rate_limited: bool,
    retry_after_ms: Option<u64>,
    error: Option<String>,
) -> CloudGameInspectResultDto {
    CloudGameInspectResultDto {
        status: status.to_string(),
        account_id,
        app_id,
        folder_id,
        file_count: 0,
        total_bytes: 0,
        total_size_formatted: format_size(0),
        last_sync_ts: None,
        change_number: 0,
        has_manifest: false,
        files: Vec::new(),
        rate_limited,
        retry_after_ms,
        error,
    }
}

pub(crate) fn inspect_cloud_game_item_with_snapshot<F>(
    app_id: u32,
    effective_account: u32,
    active_local_account: u32,
    folder_id: Option<String>,
    cache_path: &Path,
    account_fingerprint: Option<&str>,
    force_refresh: bool,
    fetch_snapshot_items: F,
) -> CloudGameInspectResultDto
where
    F: FnMut() -> DriveListStatus<Vec<DriveSnapshotItem>>,
{
    if is_system_app_id(app_id) || effective_account == 0 {
        return make_inspect_result_error(
            "no_cloud_backup",
            effective_account,
            app_id,
            None,
            false,
            None,
            None,
        );
    }

    let fp_clean = account_fingerprint.filter(|s| !s.trim().is_empty());

    let check_cached = || -> Option<CloudGameInspectResultDto> {
        if force_refresh {
            return None;
        }
        if let Some(cached) = cache_get_cloud_app(effective_account, app_id) {
            let total_bytes: u64 = cached.files.iter().map(|f| f.size).sum();
            return Some(CloudGameInspectResultDto {
                status: "ready".to_string(),
                account_id: effective_account,
                app_id,
                folder_id: Some(cached.app_folder_id),
                file_count: cached.files.len(),
                total_bytes,
                total_size_formatted: format_size(total_bytes),
                last_sync_ts: cached.last_sync_ts,
                change_number: cached.change_number,
                has_manifest: cached.has_manifest,
                files: cached.files,
                rate_limited: false,
                retry_after_ms: None,
                error: None,
            });
        }
        if let Some(fp) = fp_clean {
            let _guard = cloud_catalog_cache_lock()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(cache) = load_persisted_cloud_cache_from_path(cache_path, fp) {
                if let Some(item) = cache.items.into_iter().find(|it| {
                    it.account_id == effective_account && it.app_id == app_id && it.details_loaded
                }) {
                    hydrate_memory_cache_from_persisted_item(&item);
                    let total_bytes: u64 = item.files.iter().map(|f| f.size).sum();
                    return Some(CloudGameInspectResultDto {
                        status: "ready".to_string(),
                        account_id: effective_account,
                        app_id,
                        folder_id: Some(item.folder_id),
                        file_count: item.files.len(),
                        total_bytes,
                        total_size_formatted: format_size(total_bytes),
                        last_sync_ts: item.last_sync_ts,
                        change_number: item.change_number,
                        has_manifest: item.has_manifest,
                        files: item.files,
                        rate_limited: false,
                        retry_after_ms: None,
                        error: None,
                    });
                }
            }
        }
        None
    };

    if let Some(hit) = check_cached() {
        return hit;
    }

    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return make_inspect_result_error(
            "error",
            effective_account,
            app_id,
            folder_id,
            true,
            Some(rem_ms),
            Some("rate_limit_cooldown".to_string()),
        );
    }

    // Serialize all GUI Google Drive snapshot inspections (modal vs. background queue)
    let _inspect_gate = gui_cloud_inspect_gate()
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    // Re-check caches & global pause after acquiring gate
    if let Some(hit) = check_cached() {
        return hit;
    }

    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return make_inspect_result_error(
            "error",
            effective_account,
            app_id,
            folder_id,
            true,
            Some(rem_ms),
            Some("rate_limit_cooldown".to_string()),
        );
    }

    let fp_str = fp_clean.unwrap_or("");
    let snap = match fetch_or_reuse_cloud_snapshot_with_fetcher(
        fp_str,
        active_local_account,
        force_refresh,
        fetch_snapshot_items,
    ) {
        DriveListStatus::Ok(s) => s,
        DriveListStatus::AuthExpired => {
            return make_inspect_result_error(
                "auth_expired",
                effective_account,
                app_id,
                folder_id,
                false,
                None,
                Some("auth_expired".to_string()),
            );
        }
        DriveListStatus::Error(detail) => {
            let rate_limited =
                is_rate_limited_diagnostic(&detail) || current_global_rate_limit_ms().is_some();
            return make_inspect_result_error(
                "error",
                effective_account,
                app_id,
                folder_id,
                rate_limited,
                if rate_limited {
                    Some(current_global_rate_limit_ms().unwrap_or(15_000))
                } else {
                    None
                },
                Some(format_cloud_error_code("drive_inspect_error", &detail)),
            );
        }
    };

    let persisted_items: Vec<PersistedCloudCatalogItem> = if let Some(fp) = fp_clean {
        let _guard = cloud_catalog_cache_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        upsert_persisted_cloud_snapshot_at_path(cache_path, fp, active_local_account, &snap.tree)
            .items
    } else {
        let now = current_unix_secs();
        snap.tree
            .apps
            .iter()
            .map(|entry| {
                let (change_number, files) = snapshot_entry_to_save_dtos(entry, None);
                PersistedCloudCatalogItem {
                    account_id: entry.account_id,
                    app_id: entry.app_id,
                    folder_id: entry.folder_id.clone(),
                    details_loaded: true,
                    change_number,
                    has_manifest: entry.has_manifest,
                    manifest_md5: entry.manifest_md5.clone(),
                    last_sync_ts: entry.last_sync_ts,
                    files,
                    inspected_at_ts: Some(now),
                    has_stats: entry.has_stats,
                    stats_file_id: entry.stats_file_id.clone(),
                    stats_md5: entry.stats_md5.clone(),
                    stats_modified_ts: entry.stats_modified_ts,
                    stats_meta_checked: true,
                }
            })
            .collect()
    };

    for item in &persisted_items {
        hydrate_memory_cache_from_persisted_item(item);
    }

    if let Some(target) = persisted_items
        .into_iter()
        .find(|it| it.account_id == effective_account && it.app_id == app_id)
    {
        let total_bytes: u64 = target.files.iter().map(|f| f.size).sum();
        CloudGameInspectResultDto {
            status: "ready".to_string(),
            account_id: effective_account,
            app_id,
            folder_id: Some(target.folder_id),
            file_count: target.files.len(),
            total_bytes,
            total_size_formatted: format_size(total_bytes),
            last_sync_ts: target.last_sync_ts,
            change_number: target.change_number,
            has_manifest: target.has_manifest,
            files: target.files,
            rate_limited: false,
            retry_after_ms: None,
            error: None,
        }
    } else {
        make_inspect_result_error(
            "no_cloud_backup",
            effective_account,
            app_id,
            None,
            false,
            None,
            None,
        )
    }
}

fn inspect_cloud_game_item_impl(
    app_id: u32,
    account_id: u32,
    folder_id: Option<String>,
    steam_path: &Path,
    vault_path: &Path,
    force_refresh: bool,
) -> CloudGameInspectResultDto {
    let active_local_account = resolve_target_steam_account(steam_path, vault_path, None);
    let effective_account = if account_id > 0 {
        account_id
    } else {
        active_local_account
    };

    if is_system_app_id(app_id) || effective_account == 0 {
        return make_inspect_result_error(
            "no_cloud_backup",
            effective_account,
            app_id,
            None,
            false,
            None,
            None,
        );
    }

    let Some(token_path) = crate::orphans::find_or_create_gdrive_token_file(steam_path) else {
        return make_inspect_result_error(
            "not_connected",
            effective_account,
            app_id,
            folder_id,
            false,
            None,
            None,
        );
    };

    let fp = compute_account_fingerprint(&token_path);

    if !force_refresh {
        if let Some(cached) = cache_get_cloud_app(effective_account, app_id) {
            let total_bytes: u64 = cached.files.iter().map(|f| f.size).sum();
            return CloudGameInspectResultDto {
                status: "ready".to_string(),
                account_id: effective_account,
                app_id,
                folder_id: Some(cached.app_folder_id),
                file_count: cached.files.len(),
                total_bytes,
                total_size_formatted: format_size(total_bytes),
                last_sync_ts: cached.last_sync_ts,
                change_number: cached.change_number,
                has_manifest: cached.has_manifest,
                files: cached.files,
                rate_limited: false,
                retry_after_ms: None,
                error: None,
            };
        }
        if let Some(cache) = fp.as_deref().and_then(load_persisted_cloud_cache) {
            if let Some(item) = cache.items.into_iter().find(|it| {
                it.account_id == effective_account && it.app_id == app_id && it.details_loaded
            }) {
                hydrate_memory_cache_from_persisted_item(&item);
                let total_bytes: u64 = item.files.iter().map(|f| f.size).sum();
                return CloudGameInspectResultDto {
                    status: "ready".to_string(),
                    account_id: effective_account,
                    app_id,
                    folder_id: Some(item.folder_id),
                    file_count: item.files.len(),
                    total_bytes,
                    total_size_formatted: format_size(total_bytes),
                    last_sync_ts: item.last_sync_ts,
                    change_number: item.change_number,
                    has_manifest: item.has_manifest,
                    files: item.files,
                    rate_limited: false,
                    retry_after_ms: None,
                    error: None,
                };
            }
        }
    }

    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return make_inspect_result_error(
            "error",
            effective_account,
            app_id,
            folder_id,
            true,
            Some(rem_ms),
            Some("rate_limit_cooldown".to_string()),
        );
    }

    let token = match get_access_token_checked_with_options(&token_path, UI_DRIVE_OPTS) {
        DriveTokenStatus::Valid(tok) => tok,
        DriveTokenStatus::NotConfigured => {
            return make_inspect_result_error(
                "not_connected",
                effective_account,
                app_id,
                folder_id,
                false,
                None,
                None,
            );
        }
        DriveTokenStatus::AuthExpired => {
            return make_inspect_result_error(
                "auth_expired",
                effective_account,
                app_id,
                folder_id,
                false,
                None,
                Some("auth_expired".to_string()),
            );
        }
        DriveTokenStatus::NetworkError => {
            return make_inspect_result_error(
                "error",
                effective_account,
                app_id,
                folder_id,
                false,
                None,
                Some("network_error".to_string()),
            );
        }
    };

    let cache_path = get_cloud_catalog_cache_path();
    inspect_cloud_game_item_with_snapshot(
        app_id,
        effective_account,
        active_local_account,
        folder_id,
        &cache_path,
        fp.as_deref(),
        force_refresh,
        || list_all_drive_items_status_with_options(&token, UI_DRIVE_OPTS),
    )
}

fn empty_discovery_result(
    status: &str,
    account_mode: &str,
    active_local_account: u32,
    message: String,
    error: Option<String>,
) -> CloudDiscoveryResultDto {
    CloudDiscoveryResultDto {
        status: status.to_string(),
        account_mode: account_mode.to_string(),
        active_local_account,
        accounts_found: Vec::new(),
        multiple_accounts: false,
        games_count: 0,
        saves_count: 0,
        total_bytes: 0,
        total_size_formatted: format_size(0),
        games: Vec::new(),
        message,
        error,
    }
}

fn discover_cloud_games_impl(
    steam_path: &Path,
    vault_path: &Path,
    account_id: Option<u32>,
    force_refresh: bool,
) -> CloudDiscoveryResultDto {
    let lang = crate::i18n::current_lang(Some(steam_path));
    let is_pt = lang.is_pt();
    let active_local_account = resolve_target_steam_account(steam_path, vault_path, account_id);

    let Some(token_path) = crate::orphans::find_or_create_gdrive_token_file(steam_path) else {
        clear_discovery_result_cache();
        return empty_discovery_result(
            "not_connected",
            "none",
            active_local_account,
            if is_pt {
                "Google Drive não conectado.".to_string()
            } else {
                "Google Drive not connected.".to_string()
            },
            None,
        );
    };

    let cache_key = (
        steam_path.to_string_lossy().into_owned(),
        vault_path.to_string_lossy().into_owned(),
        account_id,
        is_pt,
    );

    let (_active_guard, prev_active) = DiscoveryActiveGuard::enter();

    if force_refresh {
        if prev_active == 0 {
            clear_folder_cache();
        }
        clear_cloud_discovery_cache();
    } else if let Some(cached) = cache_get_discovery_result(&cache_key) {
        return cached;
    }

    let result = discover_cloud_games_uncached(
        steam_path,
        &token_path,
        active_local_account,
        is_pt,
    );

    if result.status == "found" || result.status == "empty" {
        cache_put_discovery_result(cache_key, result.clone());
    } else {
        clear_discovery_result_cache();
    }

    result
}

fn discover_cloud_games_uncached(
    steam_path: &Path,
    token_path: &Path,
    active_local_account: u32,
    is_pt: bool,
) -> CloudDiscoveryResultDto {
    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return empty_discovery_result(
            "error",
            "none",
            active_local_account,
            rate_limit_pause_message(is_pt, rem_ms),
            Some(rate_limit_cooldown_diagnostic(rem_ms)),
        );
    }

    let _inspect_gate = gui_cloud_inspect_gate()
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return empty_discovery_result(
            "error",
            "none",
            active_local_account,
            rate_limit_pause_message(is_pt, rem_ms),
            Some(rate_limit_cooldown_diagnostic(rem_ms)),
        );
    }

    let token = match get_access_token_checked_with_options(token_path, UI_DRIVE_OPTS) {
        DriveTokenStatus::Valid(tok) => tok,
        DriveTokenStatus::NotConfigured => {
            return empty_discovery_result(
                "not_connected",
                "none",
                active_local_account,
                if is_pt {
                    "Google Drive não conectado.".to_string()
                } else {
                    "Google Drive not connected.".to_string()
                },
                None,
            );
        }
        DriveTokenStatus::AuthExpired => {
            return empty_discovery_result(
                "auth_expired",
                "none",
                active_local_account,
                if is_pt {
                    "Sessão do Google Drive expirada. Reconecte sua conta para consultar seus backups.".to_string()
                } else {
                    "Google Drive session expired. Reconnect your account to inspect your backups.".to_string()
                },
                Some("auth_expired".to_string()),
            );
        }
        DriveTokenStatus::NetworkError => {
            return empty_discovery_result(
                "error",
                "none",
                active_local_account,
                if is_pt {
                    "Não foi possível conectar ao Google Drive. Verifique sua conexão com a internet e tente novamente.".to_string()
                } else {
                    "Could not connect to Google Drive. Check your internet connection and try again.".to_string()
                },
                Some("network_error".to_string()),
            );
        }
    };

    let fp = compute_account_fingerprint(token_path);
    let snap = match fetch_or_reuse_cloud_snapshot(
        &token,
        fp.as_deref(),
        active_local_account,
        false,
        UI_DRIVE_OPTS,
    ) {
        DriveListStatus::Ok(s) => s,
        DriveListStatus::AuthExpired => {
            return empty_discovery_result(
                "auth_expired",
                "none",
                active_local_account,
                if is_pt {
                    "Sessão do Google Drive expirada. Reconecte sua conta para consultar seus backups.".to_string()
                } else {
                    "Google Drive session expired. Reconnect your account to inspect your backups.".to_string()
                },
                Some("auth_expired".to_string()),
            );
        }
        DriveListStatus::Error(detail) => {
            let msg = if is_rate_limited_diagnostic(&detail) {
                rate_limit_pause_message(is_pt, current_global_rate_limit_ms().unwrap_or(15_000))
            } else if is_pt {
                "Erro ao consultar os jogos salvos no Google Drive. Tente novamente.".to_string()
            } else {
                "Error querying saved games on Google Drive. Please try again.".to_string()
            };
            return empty_discovery_result(
                "error",
                "none",
                active_local_account,
                msg,
                Some(format_cloud_error_code("drive_snapshot_list_error", &detail)),
            );
        }
    };

    let persisted_items: Vec<PersistedCloudCatalogItem> = if let Some(ref fingerprint) = fp {
        upsert_persisted_cloud_snapshot(fingerprint, active_local_account, &snap.tree)
            .map(|c| c.items)
            .unwrap_or_default()
    } else {
        let now = current_unix_secs();
        snap.tree
            .apps
            .iter()
            .map(|entry| {
                let (change_number, files) = snapshot_entry_to_save_dtos(entry, None);
                PersistedCloudCatalogItem {
                    account_id: entry.account_id,
                    app_id: entry.app_id,
                    folder_id: entry.folder_id.clone(),
                    details_loaded: true,
                    change_number,
                    has_manifest: entry.has_manifest,
                    manifest_md5: entry.manifest_md5.clone(),
                    last_sync_ts: entry.last_sync_ts,
                    files,
                    inspected_at_ts: Some(now),
                    has_stats: entry.has_stats,
                    stats_file_id: entry.stats_file_id.clone(),
                    stats_md5: entry.stats_md5.clone(),
                    stats_modified_ts: entry.stats_modified_ts,
                    stats_meta_checked: true,
                }
            })
            .collect()
    };

    let mut apps_by_account: HashMap<u32, Vec<u32>> = HashMap::new();
    for item in &persisted_items {
        if item.account_id > 0 && !is_system_app_id(item.app_id) {
            apps_by_account
                .entry(item.account_id)
                .or_default()
                .push(item.app_id);
        }
    }
    let account_apps_pairs: Vec<(u32, Vec<u32>)> = apps_by_account.into_iter().collect();
    let (selected_accounts, account_mode) =
        select_target_cloud_accounts(active_local_account, &account_apps_pairs);

    if selected_accounts.is_empty() {
        return empty_discovery_result(
            "empty",
            "none",
            active_local_account,
            if is_pt {
                "Nenhum jogo ou save encontrado no Google Drive.".to_string()
            } else {
                "No games or saves found on Google Drive.".to_string()
            },
            None,
        );
    }

    let selected_set: HashSet<u32> = selected_accounts.into_iter().collect();
    let acf_names = build_local_acf_names_map(steam_path);
    let cached_names = load_app_names_cache();

    let mut games: Vec<CloudDiscoveredGameDto> = Vec::new();
    let mut total_saves: usize = 0;
    let mut total_bytes: u64 = 0;
    let mut accounts_with_games: Vec<u32> = Vec::new();

    for item in persisted_items {
        hydrate_memory_cache_from_persisted_item(&item);
        if !selected_set.contains(&item.account_id) || is_system_app_id(item.app_id) {
            continue;
        }
        let file_count = item.files.len();
        let app_bytes: u64 = item.files.iter().map(|f| f.size).sum();
        total_saves = total_saves.saturating_add(file_count);
        total_bytes = total_bytes.saturating_add(app_bytes);

        if !accounts_with_games.contains(&item.account_id) {
            accounts_with_games.push(item.account_id);
        }

        let resolved_name = acf_names
            .get(&item.app_id)
            .cloned()
            .or_else(|| {
                cached_names
                    .get(&item.app_id)
                    .filter(|n| !is_placeholder_app_name(item.app_id, n))
                    .cloned()
            })
            .unwrap_or_else(|| format!("AppID {}", item.app_id));
        let name_resolved = !is_placeholder_app_name(item.app_id, &resolved_name);

        games.push(CloudDiscoveredGameDto {
            account_id: item.account_id,
            app_id: item.app_id,
            name: resolved_name,
            name_resolved,
            file_count,
            total_bytes: app_bytes,
            total_size_formatted: format_size(app_bytes),
            last_sync_ts: item.last_sync_ts,
            change_number: item.change_number,
            has_manifest: item.has_manifest,
            cover_url: format!(
                "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/library_600x900.jpg",
                item.app_id
            ),
            hero_url: format!(
                "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/library_hero.jpg",
                item.app_id
            ),
            header_url: format!(
                "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/header.jpg",
                item.app_id
            ),
        });
    }

    accounts_with_games.sort_unstable();

    games.sort_by(|a, b| {
        b.last_sync_ts
            .unwrap_or(0)
            .cmp(&a.last_sync_ts.unwrap_or(0))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.app_id.cmp(&b.app_id))
            .then_with(|| a.account_id.cmp(&b.account_id))
    });

    if games.is_empty() {
        return empty_discovery_result(
            "empty",
            account_mode,
            active_local_account,
            if is_pt {
                "Nenhum jogo ou save encontrado no Google Drive.".to_string()
            } else {
                "No games or saves found on Google Drive.".to_string()
            },
            None,
        );
    }

    let games_count = games.len();
    let total_size_formatted = format_size(total_bytes);
    let multiple_accounts = accounts_with_games.len() > 1;
    let message = if is_pt {
        format!(
            "{} jogo(s) e {} arquivo(s) de save ({}) encontrados no Google Drive.",
            games_count, total_saves, total_size_formatted
        )
    } else {
        format!(
            "{} game(s) and {} save file(s) ({}) found on Google Drive.",
            games_count, total_saves, total_size_formatted
        )
    };

    CloudDiscoveryResultDto {
        status: "found".to_string(),
        account_mode: account_mode.to_string(),
        active_local_account,
        accounts_found: accounts_with_games,
        multiple_accounts,
        games_count,
        saves_count: total_saves,
        total_bytes,
        total_size_formatted,
        games,
        message,
        error: None,
    }
}

fn get_game_save_details_impl(
    app_id: u32,
    account_id: u32,
    steam_path: &Path,
    vault_path: &Path,
    force_refresh: bool,
    skip_cloud_lookup: bool,
) -> GameSaveDetailsDto {
    let effective_account = if account_id > 0 {
        account_id
    } else {
        resolve_target_steam_account(steam_path, vault_path, None)
    };

    let local_snap = collect_local_save_files(steam_path, vault_path, effective_account, app_id);

    let make_dto = |cloud_fetch_status: &str,
                    cloud_error: Option<String>,
                    cloud_cn: u64,
                    cloud_last_sync_ts: Option<u64>,
                    cloud_files: Vec<CloudSaveFileDto>| {
        let cloud_file_count = cloud_files.len();
        let cloud_total_bytes: u64 = cloud_files.iter().map(|f| f.size).sum();
        let restore_eligibility = if cloud_fetch_status == "ready" {
            evaluate_restore_eligibility(
                cloud_cn,
                cloud_file_count,
                cloud_last_sync_ts,
                local_snap.change_number,
                local_snap.file_count,
                local_snap.last_modified_ts,
            )
            .to_string()
        } else if cloud_fetch_status == "no_cloud_backup" {
            "no_cloud_files".to_string()
        } else {
            "unavailable".to_string()
        };

        GameSaveDetailsDto {
            account_id: effective_account,
            app_id,
            cloud_fetch_status: cloud_fetch_status.to_string(),
            cloud_error,
            cloud_change_number: cloud_cn,
            cloud_last_sync_ts,
            cloud_file_count,
            cloud_total_bytes,
            cloud_total_size_formatted: format_size(cloud_total_bytes),
            cloud_files,
            local_change_number: local_snap.change_number,
            local_last_modified_ts: local_snap.last_modified_ts,
            local_file_count: local_snap.file_count,
            local_total_bytes: local_snap.total_bytes,
            local_total_size_formatted: format_size(local_snap.total_bytes),
            local_files: local_snap.files.clone(),
            restore_eligibility,
        }
    };

    if is_system_app_id(app_id) || effective_account == 0 {
        return make_dto("no_cloud_backup", None, 0, None, Vec::new());
    }

    let Some(token_path) = crate::orphans::find_or_create_gdrive_token_file(steam_path) else {
        return make_dto("not_connected", None, 0, None, Vec::new());
    };

    let fp = compute_account_fingerprint(&token_path);
    let active_local_account = resolve_target_steam_account(steam_path, vault_path, None);
    let persisted_item = fp
        .as_deref()
        .and_then(load_persisted_cloud_cache)
        .and_then(|c| {
            c.items
                .into_iter()
                .find(|it| it.account_id == effective_account && it.app_id == app_id)
        });

    // Fast path from discovery cache (memory or persisted disk) when not forcing refresh.
    // Note: if the game has a cloud manifest.tsv but change_number == 0 (populated from snapshot
    // metadata only), we fall through to download manifest.tsv once (at most 1 HTTP call) so the
    // modal shows exact CN & SHA-1 for R03 restore eligibility.
    if !force_refresh {
        if let Some(cached) = cache_get_cloud_app(effective_account, app_id) {
            if !cached.has_manifest || cached.change_number > 0 {
                return make_dto(
                    "ready",
                    None,
                    cached.change_number,
                    cached.last_sync_ts,
                    cached.files,
                );
            }
        }
        if let Some(ref item) = persisted_item {
            if item.details_loaded && (!item.has_manifest || item.change_number > 0) {
                hydrate_memory_cache_from_persisted_item(item);
                return make_dto(
                    "ready",
                    None,
                    item.change_number,
                    item.last_sync_ts,
                    item.files.clone(),
                );
            }
        }
        if skip_cloud_lookup {
            return make_dto("no_cloud_backup", None, 0, None, Vec::new());
        }
    }

    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return make_dto(
            "rate_limited",
            Some(rate_limit_cooldown_diagnostic(rem_ms)),
            0,
            None,
            Vec::new(),
        );
    }

    // Serialize network inspection with background inspect_cloud_game_item queue
    let _inspect_gate = gui_cloud_inspect_gate()
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    // Re-check caches and global rate-limit after acquiring gate
    if !force_refresh {
        if let Some(cached) = cache_get_cloud_app(effective_account, app_id) {
            if !cached.has_manifest || cached.change_number > 0 {
                return make_dto(
                    "ready",
                    None,
                    cached.change_number,
                    cached.last_sync_ts,
                    cached.files,
                );
            }
        }
        let fresh_persisted = fp
            .as_deref()
            .and_then(load_persisted_cloud_cache)
            .and_then(|c| {
                c.items
                    .into_iter()
                    .find(|it| it.account_id == effective_account && it.app_id == app_id)
            });
        if let Some(ref item) = fresh_persisted {
            if item.details_loaded && (!item.has_manifest || item.change_number > 0) {
                hydrate_memory_cache_from_persisted_item(item);
                return make_dto(
                    "ready",
                    None,
                    item.change_number,
                    item.last_sync_ts,
                    item.files.clone(),
                );
            }
        }
    }

    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return make_dto(
            "rate_limited",
            Some(rate_limit_cooldown_diagnostic(rem_ms)),
            0,
            None,
            Vec::new(),
        );
    }

    let token = match get_access_token_checked_with_options(&token_path, UI_DRIVE_OPTS) {
        DriveTokenStatus::Valid(tok) => tok,
        DriveTokenStatus::NotConfigured => {
            return make_dto("not_connected", None, 0, None, Vec::new());
        }
        DriveTokenStatus::AuthExpired => {
            return make_dto(
                "auth_expired",
                Some("auth_expired".to_string()),
                0,
                None,
                Vec::new(),
            );
        }
        DriveTokenStatus::NetworkError => {
            return make_dto(
                "error",
                Some("network_error".to_string()),
                0,
                None,
                Vec::new(),
            );
        }
    };

    let snap = match fetch_or_reuse_cloud_snapshot(
        &token,
        fp.as_deref(),
        active_local_account,
        force_refresh,
        UI_DRIVE_OPTS,
    ) {
        DriveListStatus::Ok(s) => s,
        DriveListStatus::AuthExpired => {
            return make_dto(
                "auth_expired",
                Some("auth_expired".to_string()),
                0,
                None,
                Vec::new(),
            );
        }
        DriveListStatus::Error(detail) => {
            if is_rate_limited_diagnostic(&detail) || current_global_rate_limit_ms().is_some() {
                let rem_ms = current_global_rate_limit_ms().unwrap_or(15_000);
                return make_dto(
                    "rate_limited",
                    Some(rate_limit_cooldown_diagnostic(rem_ms)),
                    0,
                    None,
                    Vec::new(),
                );
            }
            return make_dto(
                "error",
                Some(format_cloud_error_code("drive_snapshot_list_error", &detail)),
                0,
                None,
                Vec::new(),
            );
        }
    };

    let persisted_cache_opt = fp
        .as_deref()
        .and_then(|f| upsert_persisted_cloud_snapshot(f, active_local_account, &snap.tree));

    if let Some(ref persisted_cache) = persisted_cache_opt {
        for item in &persisted_cache.items {
            hydrate_memory_cache_from_persisted_item(item);
        }
    }

    let Some(entry) = snap
        .tree
        .apps
        .iter()
        .find(|e| e.account_id == effective_account && e.app_id == app_id)
    else {
        return make_dto("no_cloud_backup", None, 0, None, Vec::new());
    };

    let existing_persisted = persisted_cache_opt
        .as_ref()
        .and_then(|c| {
            c.items
                .iter()
                .find(|it| it.account_id == effective_account && it.app_id == app_id)
        });

    let (mut cn, mut files) = if let Some(it) = existing_persisted {
        (it.change_number, it.files.clone())
    } else {
        snapshot_entry_to_save_dtos(entry, persisted_item.as_ref())
    };
    let mut last_sync_ts = entry.last_sync_ts;

    // If the app has a manifest.tsv and CN is not yet populated (0), perform at most 1 single
    // manifest.tsv download to get authoritative CN & SHA-1 — never recursively listing subfolders!
    if entry.has_manifest && cn == 0 {
        if let Some(ref manifest_file_id) = entry.manifest_file_id {
            if let Some(rem_ms) = current_global_rate_limit_ms() {
                return make_dto(
                    "rate_limited",
                    Some(rate_limit_cooldown_diagnostic(rem_ms)),
                    0,
                    None,
                    Vec::new(),
                );
            }
            match download_drive_file_status_with_options(&token, manifest_file_id, UI_DRIVE_OPTS) {
                DriveListStatus::Ok(bytes) => {
                    if let Ok(text) = String::from_utf8(bytes) {
                        let manifest = parse_manifest(&text);
                        let (m_files, m_last_ts) =
                            manifest_to_cloud_save_dtos(&manifest, entry.manifest_modified_ts);
                        cn = manifest.change_number;
                        if !m_files.is_empty() {
                            files = m_files;
                        }
                        if m_last_ts.is_some() {
                            last_sync_ts = m_last_ts;
                        }
                        let updated_app = CachedCloudApp {
                            account_id: effective_account,
                            app_id,
                            app_folder_id: entry.folder_id.clone(),
                            change_number: cn,
                            has_manifest: true,
                            last_sync_ts,
                            files: files.clone(),
                            manifest_opt: Some(manifest),
                            cached_at: Instant::now(),
                        };
                        cache_put_cloud_app(updated_app.clone());
                        if let Some(ref fingerprint) = fp {
                            upsert_persisted_cloud_item_details(
                                fingerprint,
                                active_local_account,
                                &updated_app,
                            );
                        }
                    }
                }
                DriveListStatus::AuthExpired => {
                    return make_dto(
                        "auth_expired",
                        Some("auth_expired".to_string()),
                        0,
                        None,
                        Vec::new(),
                    );
                }
                DriveListStatus::Error(detail) => {
                    if is_rate_limited_diagnostic(&detail)
                        || current_global_rate_limit_ms().is_some()
                    {
                        let rem_ms = current_global_rate_limit_ms().unwrap_or(15_000);
                        return make_dto(
                            "rate_limited",
                            Some(rate_limit_cooldown_diagnostic(rem_ms)),
                            0,
                            None,
                            Vec::new(),
                        );
                    }
                    return make_dto(
                        "error",
                        Some(format_cloud_error_code("drive_manifest_error", &detail)),
                        0,
                        None,
                        Vec::new(),
                    );
                }
            }
        }
    } else if persisted_cache_opt.is_none() {
        cache_put_cloud_app(CachedCloudApp {
            account_id: effective_account,
            app_id,
            app_folder_id: entry.folder_id.clone(),
            change_number: cn,
            has_manifest: entry.has_manifest,
            last_sync_ts,
            files: files.clone(),
            manifest_opt: None,
            cached_at: Instant::now(),
        });
    }

    make_dto("ready", None, cn, last_sync_ts, files)
}

fn make_download_result(
    success: bool,
    status: &str,
    account_id: u32,
    app_id: u32,
    downloaded_files: usize,
    total_bytes: u64,
    cloud_cn: u64,
    local_cn: u64,
    last_sync_ts: Option<u64>,
    message: String,
    error: Option<String>,
) -> CloudDownloadResultDto {
    CloudDownloadResultDto {
        success,
        status: status.to_string(),
        account_id,
        app_id,
        downloaded_files,
        total_bytes,
        total_size_formatted: format_size(total_bytes),
        cloud_cn,
        local_cn,
        last_sync_ts,
        message,
        error,
    }
}

fn download_cloud_game_saves_impl(
    app_id: u32,
    account_id: u32,
    steam_path: &Path,
    vault_path: &Path,
) -> CloudDownloadResultDto {
    let lang = crate::i18n::current_lang(Some(steam_path));
    let is_pt = lang.is_pt();

    let effective_account = if account_id > 0 {
        account_id
    } else {
        resolve_target_steam_account(steam_path, vault_path, None)
    };

    if is_system_app_id(app_id) || effective_account == 0 {
        return make_download_result(
            false,
            "error",
            effective_account,
            app_id,
            0,
            0,
            0,
            0,
            None,
            if is_pt {
                "AppID inválido ou conta Steam não identificada para restauração.".to_string()
            } else {
                "Invalid AppID or Steam account not identified for restore.".to_string()
            },
            Some("invalid_target".to_string()),
        );
    }

    let Some(_lock_guard) = try_acquire_cloud_download_lock(effective_account, app_id) else {
        return make_download_result(
            false,
            "already_in_progress",
            effective_account,
            app_id,
            0,
            0,
            0,
            0,
            None,
            if is_pt {
                "O download dos saves deste jogo já está em andamento.".to_string()
            } else {
                "Save download for this game is already in progress.".to_string()
            },
            None,
        );
    };

    let Some(_xproc_lease) = cr_common::gdrive_rate_limit::try_acquire_cross_process_transfer_lease(
        effective_account,
        app_id,
        "download",
        "gui",
    ) else {
        return make_download_result(
            false,
            "already_in_progress",
            effective_account,
            app_id,
            0,
            0,
            0,
            0,
            None,
            if is_pt {
                "A sincronização deste jogo já está em andamento em segundo plano.".to_string()
            } else {
                "Sync for this game is already in progress in the background.".to_string()
            },
            None,
        );
    };

    if let Some(rem_ms) = current_global_rate_limit_ms() {
        return make_download_result(
            false,
            "error",
            effective_account,
            app_id,
            0,
            0,
            0,
            0,
            None,
            rate_limit_pause_message(is_pt, rem_ms),
            Some("rate_limit_cooldown".to_string()),
        );
    }

    let Some(token_path) = crate::orphans::find_or_create_gdrive_token_file(steam_path) else {
        return make_download_result(
            false,
            "not_connected",
            effective_account,
            app_id,
            0,
            0,
            0,
            0,
            None,
            if is_pt {
                "Google Drive não conectado.".to_string()
            } else {
                "Google Drive not connected.".to_string()
            },
            None,
        );
    };

    let token = match get_access_token_checked(&token_path) {
        DriveTokenStatus::Valid(tok) => tok,
        DriveTokenStatus::NotConfigured => {
            return make_download_result(
                false,
                "not_connected",
                effective_account,
                app_id,
                0,
                0,
                0,
                0,
                None,
                if is_pt {
                    "Google Drive não conectado.".to_string()
                } else {
                    "Google Drive not connected.".to_string()
                },
                None,
            );
        }
        DriveTokenStatus::AuthExpired => {
            return make_download_result(
                false,
                "auth_expired",
                effective_account,
                app_id,
                0,
                0,
                0,
                0,
                None,
                if is_pt {
                    "Sessão do Google Drive expirada. Reconecte sua conta antes de baixar os saves.".to_string()
                } else {
                    "Google Drive session expired. Reconnect your account before downloading saves.".to_string()
                },
                Some("auth_expired".to_string()),
            );
        }
        DriveTokenStatus::NetworkError => {
            return make_download_result(
                false,
                "error",
                effective_account,
                app_id,
                0,
                0,
                0,
                0,
                None,
                if is_pt {
                    "Falha de rede ao autenticar com o Google Drive. Tente novamente.".to_string()
                } else {
                    "Network failure authenticating with Google Drive. Please try again.".to_string()
                },
                Some("network_error".to_string()),
            );
        }
    };

    let active_local_account = resolve_target_steam_account(steam_path, vault_path, None);
    let fp = compute_account_fingerprint(&token_path);
    let download_list_opts = DriveRequestOptions::background(30_000);

    let snap = match fetch_or_reuse_cloud_snapshot(
        &token,
        fp.as_deref(),
        active_local_account,
        true,
        download_list_opts,
    ) {
        DriveListStatus::Ok(s) => s,
        DriveListStatus::AuthExpired => {
            return make_download_result(
                false,
                "auth_expired",
                effective_account,
                app_id,
                0,
                0,
                0,
                0,
                None,
                if is_pt {
                    "Sessão do Google Drive expirada. Reconecte sua conta.".to_string()
                } else {
                    "Google Drive session expired. Please reconnect your account.".to_string()
                },
                Some("auth_expired".to_string()),
            );
        }
        DriveListStatus::Error(detail) => {
            let msg = if is_rate_limited_diagnostic(&detail) {
                rate_limit_pause_message(is_pt, current_global_rate_limit_ms().unwrap_or(15_000))
            } else if is_pt {
                "Erro ao listar arquivos de save no Google Drive. Tente novamente.".to_string()
            } else {
                "Error listing save files on Google Drive. Please try again.".to_string()
            };
            return make_download_result(
                false,
                "error",
                effective_account,
                app_id,
                0,
                0,
                0,
                0,
                None,
                msg,
                Some(format_cloud_error_code("drive_snapshot_list_error", &detail)),
            );
        }
    };

    let Some(entry) = snap
        .tree
        .apps
        .iter()
        .find(|e| e.account_id == effective_account && e.app_id == app_id)
    else {
        return make_download_result(
            false,
            "empty",
            effective_account,
            app_id,
            0,
            0,
            0,
            0,
            None,
            if is_pt {
                "Nenhum arquivo de save encontrado na nuvem para este jogo.".to_string()
            } else {
                "No save files found in the cloud for this game.".to_string()
            },
            None,
        );
    };

    let app_folder_id = entry.folder_id.clone();

    // Parse authoritative cloud manifest.tsv if present (R03 CN monotonicity & AC-13 SHA-1)
    let cloud_manifest = if let Some(ref manifest_file_id) = entry.manifest_file_id {
        match download_drive_file_status_with_options(&token, manifest_file_id, download_list_opts)
        {
            DriveListStatus::Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => parse_manifest(&text),
                Err(_) => {
                    return make_download_result(
                        false,
                        "error",
                        effective_account,
                        app_id,
                        0,
                        0,
                        0,
                        0,
                        None,
                        if is_pt {
                            "Índice manifest.tsv inválido na nuvem. Seus arquivos locais foram mantidos intactos.".to_string()
                        } else {
                            "Invalid cloud manifest.tsv encoding. Your local files remain untouched.".to_string()
                        },
                        Some("manifest_download_failed".to_string()),
                    );
                }
            },
            DriveListStatus::AuthExpired => {
                return make_download_result(
                    false,
                    "auth_expired",
                    effective_account,
                    app_id,
                    0,
                    0,
                    0,
                    0,
                    None,
                    if is_pt {
                        "Sessão do Google Drive expirada. Reconecte sua conta.".to_string()
                    } else {
                        "Google Drive session expired. Please reconnect your account.".to_string()
                    },
                    Some("auth_expired".to_string()),
                );
            }
            DriveListStatus::Error(detail) => {
                if is_rate_limited_diagnostic(&detail) || current_global_rate_limit_ms().is_some() {
                    let rem_ms = current_global_rate_limit_ms().unwrap_or(15_000);
                    return make_download_result(
                        false,
                        "error",
                        effective_account,
                        app_id,
                        0,
                        0,
                        0,
                        0,
                        None,
                        rate_limit_pause_message(is_pt, rem_ms),
                        Some("rate_limit_cooldown".to_string()),
                    );
                }
                return make_download_result(
                    false,
                    "error",
                    effective_account,
                    app_id,
                    0,
                    0,
                    0,
                    0,
                    None,
                    if is_pt {
                        "Falha ao baixar o índice manifest.tsv da nuvem. Seus arquivos locais foram mantidos intactos.".to_string()
                    } else {
                        "Failed to download cloud manifest.tsv. Your local files remain untouched.".to_string()
                    },
                    Some("manifest_download_failed".to_string()),
                );
            }
        }
    } else {
        ManifestData::default()
    };

    let files_to_download = match reconcile_remote_files_with_manifest(
        entry.manifest_file_id.is_some(),
        &cloud_manifest,
        &entry.remote_files,
    ) {
        Ok(items) => items,
        Err(missing) => {
            let missing_preview = missing.join(", ");
            return make_download_result(
                false,
                "error",
                effective_account,
                app_id,
                0,
                0,
                cloud_manifest.change_number,
                0,
                None,
                if is_pt {
                    format!(
                        "Backup na nuvem incompleto: arquivo(s) declarado(s) no manifest.tsv ausente(s) no Google Drive ({}). Seus arquivos locais foram preservados intactos.",
                        missing_preview
                    )
                } else {
                    format!(
                        "Incomplete cloud backup: file(s) declared in manifest.tsv are missing on Google Drive ({}). Your local files were preserved untouched.",
                        missing_preview
                    )
                },
                Some(format!("manifest_missing_files: {}", missing_preview)),
            );
        }
    };

    if files_to_download.is_empty() {
        return make_download_result(
            false,
            "empty",
            effective_account,
            app_id,
            0,
            0,
            cloud_manifest.change_number,
            0,
            None,
            if is_pt {
                "Nenhum arquivo de save disponível na nuvem para baixar.".to_string()
            } else {
                "No save files available in the cloud to download.".to_string()
            },
            None,
        );
    }

    // Strict CN monotonicity check against Local Vault (R03 / AC-10)
    let local_snap = collect_local_save_files(steam_path, vault_path, effective_account, app_id);
    let cloud_max_ts = cloud_manifest
        .files
        .values()
        .map(|f| f.timestamp)
        .filter(|&t| t > 0)
        .max()
        .or_else(|| {
            files_to_download
                .iter()
                .filter_map(|f| f.remote_file.timestamp)
                .max()
        });

    let eligibility = evaluate_restore_eligibility(
        cloud_manifest.change_number,
        files_to_download.len(),
        cloud_max_ts,
        local_snap.change_number,
        local_snap.file_count,
        local_snap.last_modified_ts,
    );

    if eligibility == "local_up_to_date" {
        return make_download_result(
            false,
            "local_up_to_date",
            effective_account,
            app_id,
            0,
            0,
            cloud_manifest.change_number,
            local_snap.change_number,
            cloud_max_ts,
            if is_pt {
                format!(
                    "Seu Cofre Local já está atualizado na mesma versão da nuvem (CN {}). Nenhum arquivo local foi sobrescrito.",
                    local_snap.change_number
                )
            } else {
                format!(
                    "Your Local Vault is already up to date with the cloud version (CN {}). No local files were overwritten.",
                    local_snap.change_number
                )
            },
            None,
        );
    }

    if eligibility == "local_newer" {
        return make_download_result(
            false,
            "local_newer",
            effective_account,
            app_id,
            0,
            0,
            cloud_manifest.change_number,
            local_snap.change_number,
            cloud_max_ts,
            if is_pt {
                format!(
                    "Seu Cofre Local possui uma versão mais recente (CN {} > nuvem CN {}). A restauração foi bloqueada para proteger seu progresso.",
                    local_snap.change_number, cloud_manifest.change_number
                )
            } else {
                format!(
                    "Your Local Vault has a newer version (CN {} > cloud CN {}). Restore was blocked to protect your progress.",
                    local_snap.change_number, cloud_manifest.change_number
                )
            },
            None,
        );
    }

    // Download all files into an isolated staging directory first (AC-11)
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let staging_dir = vault_path
        .join(effective_account.to_string())
        .join(app_id.to_string())
        .join(format!(".cr_dl_tmp_{}", nanos));

    if let Err(e) = fs::create_dir_all(&staging_dir) {
        return make_download_result(
            false,
            "error",
            effective_account,
            app_id,
            0,
            0,
            cloud_manifest.change_number,
            local_snap.change_number,
            cloud_max_ts,
            if is_pt {
                format!("Não foi possível criar pasta temporária de download: {}", e)
            } else {
                format!("Could not create temporary download directory: {}", e)
            },
            Some("staging_create_error".to_string()),
        );
    }

    let mut staged_files: Vec<StagedSaveFile> = Vec::with_capacity(files_to_download.len());
    for item in &files_to_download {
        let bytes = match download_drive_file_status_with_options(
            &token,
            &item.remote_file.file_id,
            UI_DRIVE_OPTS,
        ) {
            DriveListStatus::Ok(b) => b,
            DriveListStatus::AuthExpired => {
                let _ = fs::remove_dir_all(&staging_dir);
                return make_download_result(
                    false,
                    "error",
                    effective_account,
                    app_id,
                    0,
                    0,
                    cloud_manifest.change_number,
                    local_snap.change_number,
                    cloud_max_ts,
                    if is_pt {
                        "Sessão do Google Drive expirada. Reconecte sua conta.".to_string()
                    } else {
                        "Google Drive session expired. Please reconnect your account.".to_string()
                    },
                    Some("auth_expired".to_string()),
                );
            }
            DriveListStatus::Error(detail) => {
                let _ = fs::remove_dir_all(&staging_dir);
                if is_rate_limited_diagnostic(&detail) || current_global_rate_limit_ms().is_some() {
                    let rem_ms = current_global_rate_limit_ms().unwrap_or(15_000);
                    return make_download_result(
                        false,
                        "error",
                        effective_account,
                        app_id,
                        0,
                        0,
                        cloud_manifest.change_number,
                        local_snap.change_number,
                        cloud_max_ts,
                        rate_limit_pause_message(is_pt, rem_ms),
                        Some("rate_limit_cooldown".to_string()),
                    );
                }
                return make_download_result(
                    false,
                    "error",
                    effective_account,
                    app_id,
                    0,
                    0,
                    cloud_manifest.change_number,
                    local_snap.change_number,
                    cloud_max_ts,
                    if is_pt {
                        format!(
                            "Falha ao baixar '{}' do Google Drive. Seus arquivos locais foram preservados intactos.",
                            item.manifest_rel_path
                        )
                    } else {
                        format!(
                            "Failed to download '{}' from Google Drive. Your local files were preserved untouched.",
                            item.manifest_rel_path
                        )
                    },
                    Some("file_download_failed".to_string()),
                );
            }
        };

        let staged_path = staging_dir.join(&item.manifest_rel_path);
        if let Some(parent) = staged_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(e) = fs::write(&staged_path, &bytes) {
            let _ = fs::remove_dir_all(&staging_dir);
            return make_download_result(
                false,
                "error",
                effective_account,
                app_id,
                0,
                0,
                cloud_manifest.change_number,
                local_snap.change_number,
                cloud_max_ts,
                if is_pt {
                    format!(
                        "Falha ao gravar arquivo temporário '{}': {}. Seus arquivos locais foram preservados intactos.",
                        item.manifest_rel_path, e
                    )
                } else {
                    format!(
                        "Failed to write temporary file '{}': {}. Your local files were preserved untouched.",
                        item.manifest_rel_path, e
                    )
                },
                Some("staging_write_failed".to_string()),
            );
        }

        staged_files.push(StagedSaveFile {
            raw_filename: item.manifest_rel_path.clone(),
            root_token: item.root_token.clone(),
            staged_path,
            timestamp: item.timestamp,
            expected_sha1: item.expected_sha1,
            platforms_to_sync: item.platforms_to_sync,
        });
    }

    match promote_staged_saves_to_vault(
        &staging_dir,
        vault_path,
        steam_path,
        effective_account,
        app_id,
        &staged_files,
        &cloud_manifest,
        local_snap.change_number,
    ) {
        Ok(final_manifest) => {
            let downloaded_files = final_manifest.files.len();
            let total_bytes: u64 = final_manifest.files.values().map(|f| f.raw_size).sum();
            let last_sync_ts = final_manifest
                .files
                .values()
                .map(|f| f.timestamp)
                .filter(|&t| t > 0)
                .max()
                .or(cloud_max_ts);

            let mut cached_files: Vec<CloudSaveFileDto> = final_manifest
                .files
                .values()
                .map(|f| CloudSaveFileDto {
                    filename: f.filename.clone(),
                    root_token: f.root_token.clone(),
                    size: f.raw_size,
                    size_formatted: format_size(f.raw_size),
                    timestamp: if f.timestamp > 0 {
                        Some(f.timestamp)
                    } else {
                        None
                    },
                    sha1_hex: Some(to_hex(&f.sha1)),
                })
                .collect();
            cached_files.sort_by(|a, b| a.filename.cmp(&b.filename));

            let updated_cached_app = CachedCloudApp {
                account_id: effective_account,
                app_id,
                app_folder_id,
                change_number: final_manifest.change_number,
                has_manifest: true,
                last_sync_ts,
                files: cached_files,
                manifest_opt: Some(final_manifest.clone()),
                cached_at: Instant::now(),
            };
            cache_put_cloud_app(updated_cached_app.clone());
            if let Some(fp) = compute_account_fingerprint(&token_path) {
                let active_acct = resolve_target_steam_account(steam_path, vault_path, None);
                upsert_persisted_cloud_item_details(&fp, active_acct, &updated_cached_app);
            }
            clear_discovery_result_cache();

            let size_fmt = format_size(total_bytes);
            make_download_result(
                true,
                "downloaded",
                effective_account,
                app_id,
                downloaded_files,
                total_bytes,
                final_manifest.change_number,
                final_manifest.change_number,
                last_sync_ts,
                if is_pt {
                    format!(
                        "{} arquivo(s) de save ({}) baixados com sucesso para o Cofre Local!",
                        downloaded_files, size_fmt
                    )
                } else {
                    format!(
                        "{} save file(s) ({}) downloaded successfully to your Local Vault!",
                        downloaded_files, size_fmt
                    )
                },
                None,
            )
        }
        Err(err) => make_download_result(
            false,
            "error",
            effective_account,
            app_id,
            0,
            0,
            cloud_manifest.change_number,
            local_snap.change_number,
            cloud_max_ts,
            if is_pt {
                format!(
                    "Falha na validação/restauração dos saves ({}). Seus arquivos locais foram preservados intactos.",
                    err
                )
            } else {
                format!(
                    "Save validation/restore failed ({}). Your local files were preserved untouched.",
                    err
                )
            },
            Some(err),
        ),
    }
}

#[tauri::command]
pub async fn load_cached_cloud_catalog(
    steam_dir: Option<String>,
    vault_dir: Option<String>,
    account_id: Option<u32>,
) -> CloudFoldersDiscoveryResultDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir.unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        load_cached_cloud_catalog_impl(Path::new(&s_dir), Path::new(&v_dir), account_id)
    })
    .await
    .unwrap_or_else(|e| {
        empty_folders_discovery_result(
            "miss",
            "none",
            0,
            false,
            false,
            None,
            format!("Cloud cache load task failed: {}", e),
            Some(format!("join_error: {}", e)),
        )
    })
}

#[tauri::command]
pub async fn discover_cloud_game_folders(
    steam_dir: Option<String>,
    vault_dir: Option<String>,
    account_id: Option<u32>,
    force_refresh: Option<bool>,
) -> CloudFoldersDiscoveryResultDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir.unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        discover_cloud_game_folders_impl(
            Path::new(&s_dir),
            Path::new(&v_dir),
            account_id,
            force_refresh.unwrap_or(false),
        )
    })
    .await
    .unwrap_or_else(|e| {
        empty_folders_discovery_result(
            "error",
            "none",
            0,
            false,
            false,
            None,
            format!("Cloud folders discovery task failed: {}", e),
            Some(format!("join_error: {}", e)),
        )
    })
}

#[tauri::command]
pub async fn inspect_cloud_game_item(
    app_id: u32,
    account_id: u32,
    folder_id: Option<String>,
    steam_dir: Option<String>,
    vault_dir: Option<String>,
    force_refresh: Option<bool>,
) -> CloudGameInspectResultDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir.unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        inspect_cloud_game_item_impl(
            app_id,
            account_id,
            folder_id,
            Path::new(&s_dir),
            Path::new(&v_dir),
            force_refresh.unwrap_or(false),
        )
    })
    .await
    .unwrap_or_else(|e| {
        make_inspect_result_error(
            "error",
            account_id,
            app_id,
            None,
            false,
            None,
            Some(format!("join_error: {}", e)),
        )
    })
}

#[tauri::command]
pub async fn discover_cloud_games(
    steam_dir: Option<String>,
    vault_dir: Option<String>,
    account_id: Option<u32>,
    force_refresh: Option<bool>,
) -> CloudDiscoveryResultDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir.unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        discover_cloud_games_impl(
            Path::new(&s_dir),
            Path::new(&v_dir),
            account_id,
            force_refresh.unwrap_or(false),
        )
    })
    .await
    .unwrap_or_else(|e| {
        empty_discovery_result(
            "error",
            "none",
            0,
            format!("Cloud discovery task failed: {}", e),
            Some(format!("join_error: {}", e)),
        )
    })
}

#[tauri::command]
pub async fn get_game_save_details(
    app_id: u32,
    account_id: u32,
    steam_dir: Option<String>,
    vault_dir: Option<String>,
    force_refresh: Option<bool>,
    skip_cloud_lookup: Option<bool>,
) -> GameSaveDetailsDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir.unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        get_game_save_details_impl(
            app_id,
            account_id,
            Path::new(&s_dir),
            Path::new(&v_dir),
            force_refresh.unwrap_or(false),
            skip_cloud_lookup.unwrap_or(false),
        )
    })
    .await
    .unwrap_or_else(|e| GameSaveDetailsDto {
        account_id,
        app_id,
        cloud_fetch_status: "error".to_string(),
        cloud_error: Some(format!("join_error: {}", e)),
        cloud_change_number: 0,
        cloud_last_sync_ts: None,
        cloud_file_count: 0,
        cloud_total_bytes: 0,
        cloud_total_size_formatted: format_size(0),
        cloud_files: Vec::new(),
        local_change_number: 0,
        local_last_modified_ts: None,
        local_file_count: 0,
        local_total_bytes: 0,
        local_total_size_formatted: format_size(0),
        local_files: Vec::new(),
        restore_eligibility: "unavailable".to_string(),
    })
}

#[tauri::command]
pub async fn download_cloud_game_saves(
    app_id: u32,
    account_id: u32,
    steam_dir: Option<String>,
    vault_dir: Option<String>,
) -> CloudDownloadResultDto {
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir.unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        download_cloud_game_saves_impl(app_id, account_id, Path::new(&s_dir), Path::new(&v_dir))
    })
    .await
    .unwrap_or_else(|e| {
        make_download_result(
            false,
            "error",
            account_id,
            app_id,
            0,
            0,
            0,
            0,
            None,
            format!("Cloud download task failed: {}", e),
            Some(format!("join_error: {}", e)),
        )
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
            "chronokeep_cloud_disc_{}_{}_{}",
            tag,
            std::process::id(),
            nanos
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn test_select_target_cloud_accounts_prioritizes_active_account_and_filters_system_ids() {
        let account_apps = vec![
            (111, vec![0, 7, 760, 241100, 241300, 1245620]),
            (222, vec![292030, 1091500]),
        ];
        let (selected, mode) = select_target_cloud_accounts(111, &account_apps);
        assert_eq!(mode, "active_account");
        assert_eq!(selected, vec![111]);

        // Account containing ONLY system IDs must be excluded
        let only_system = vec![(111, vec![0, 7, 760, 241100, 241300])];
        let (selected_sys, mode_sys) = select_target_cloud_accounts(111, &only_system);
        assert_eq!(mode_sys, "none");
        assert!(selected_sys.is_empty());
    }

    #[test]
    fn test_select_target_cloud_accounts_fallback_when_no_local_or_empty_active() {
        // Case 1: no active local account (0)
        let account_apps = vec![
            (222, vec![1245620, 292030]),
            (111, vec![1245620]),
            (333, vec![760, 241100]), // only system apps -> excluded
        ];
        let (selected, mode) = select_target_cloud_accounts(0, &account_apps);
        assert_eq!(mode, "all_accounts_fallback");
        assert_eq!(selected, vec![111, 222]);

        // Case 2: active account exists locally (999) but has 0 valid backups in Drive
        let account_apps2 = vec![
            (999, vec![7, 760]),
            (222, vec![1245620]),
            (111, vec![1245620]),
        ];
        let (selected2, mode2) = select_target_cloud_accounts(999, &account_apps2);
        assert_eq!(mode2, "all_accounts_fallback");
        assert_eq!(selected2, vec![111, 222]);
    }

    #[test]
    fn test_evaluate_restore_eligibility_enforces_cn_monotonicity() {
        // No cloud files
        assert_eq!(
            evaluate_restore_eligibility(5, 0, Some(1000), 0, 0, None),
            "no_cloud_files"
        );
        // Empty local vault -> always downloadable when cloud has files
        assert_eq!(
            evaluate_restore_eligibility(3, 2, Some(1000), 0, 0, None),
            "downloadable"
        );
        // Cloud CN > Local CN
        assert_eq!(
            evaluate_restore_eligibility(5, 2, Some(2000), 4, 2, Some(1500)),
            "downloadable"
        );
        // Cloud CN == Local CN
        assert_eq!(
            evaluate_restore_eligibility(5, 2, Some(2000), 5, 2, Some(2000)),
            "local_up_to_date"
        );
        // Cloud CN < Local CN
        assert_eq!(
            evaluate_restore_eligibility(4, 2, Some(1500), 5, 2, Some(2000)),
            "local_newer"
        );
        // Legacy cloud folder (cloud_cn == 0) with populated local manifest (local_cn > 0)
        assert_eq!(
            evaluate_restore_eligibility(0, 2, Some(9999), 1, 1, Some(1000)),
            "local_newer"
        );
        // Legacy cloud folder (cloud_cn == 0) vs legacy local (local_cn == 0) compared by timestamp
        assert_eq!(
            evaluate_restore_eligibility(0, 1, Some(3000), 0, 1, Some(2000)),
            "downloadable"
        );
        assert_eq!(
            evaluate_restore_eligibility(0, 1, Some(2000), 0, 1, Some(2000)),
            "local_up_to_date"
        );
        assert_eq!(
            evaluate_restore_eligibility(0, 1, Some(1000), 0, 1, Some(2000)),
            "local_newer"
        );
    }

    #[test]
    fn test_cloud_download_lock_prevents_concurrent_same_app_and_releases_on_drop() {
        let g1 = try_acquire_cloud_download_lock(55501, 1245620);
        assert!(g1.is_some());

        // Same (account_id, app_id) must be rejected while held
        let dup = try_acquire_cloud_download_lock(55501, 1245620);
        assert!(dup.is_none());

        // Different app or account can proceed concurrently
        let other_app = try_acquire_cloud_download_lock(55501, 292030);
        assert!(other_app.is_some());
        let other_acct = try_acquire_cloud_download_lock(55502, 1245620);
        assert!(other_acct.is_some());

        drop(g1);
        // Re-acquiring after drop must succeed
        let g2 = try_acquire_cloud_download_lock(55501, 1245620);
        assert!(g2.is_some());
        drop(g2);
        drop(other_app);
        drop(other_acct);
    }

    #[test]
    fn test_promote_staged_saves_writes_vault_and_isolates_autocloud_from_userdata() {
        let root = make_temp_test_dir("promote_ok");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let acct_id: u32 = 12345;
        let app_id: u32 = 1245620;

        // Create userdata/<acct> so userdata mirroring is enabled for non-AutoCloud files
        fs::create_dir_all(steam_dir.join("userdata").join(acct_id.to_string())).unwrap();

        let staging_dir = vault_dir
            .join(acct_id.to_string())
            .join(app_id.to_string())
            .join(".cr_dl_tmp_test");
        fs::create_dir_all(staging_dir.join("slot1")).unwrap();

        let std_bytes = b"standard-userdata-save-payload";
        let std_staged = staging_dir.join("slot1").join("profile.sav");
        fs::write(&std_staged, std_bytes).unwrap();

        let auto_bytes = b"autocloud-documents-save-payload";
        let auto_staged = staging_dir.join("er0000.sl2");
        fs::write(&auto_staged, auto_bytes).unwrap();

        let staged = vec![
            StagedSaveFile {
                raw_filename: "slot1/profile.sav".to_string(),
                root_token: String::new(),
                staged_path: std_staged,
                timestamp: 1_750_000_000,
                expected_sha1: Some(sha1_digest(std_bytes)),
                platforms_to_sync: 0xFFFF_FFFF,
            },
            StagedSaveFile {
                // Intentionally duplicated root tokens to test sanitization (R04)
                raw_filename: "%WinMyDocuments%%WinMyDocuments%/EldenRing/er0000.sl2".to_string(),
                root_token: "%WinMyDocuments%".to_string(),
                staged_path: auto_staged,
                timestamp: 1_750_000_100,
                expected_sha1: Some(sha1_digest(auto_bytes)),
                platforms_to_sync: 0xFFFF_FFFF,
            },
        ];

        let cloud_manifest = ManifestData {
            change_number: 7,
            app_build_id: 99,
            default_root_token: String::new(),
            files: HashMap::new(),
        };

        let result = promote_staged_saves_to_vault(
            &staging_dir,
            &vault_dir,
            &steam_dir,
            acct_id,
            app_id,
            &staged,
            &cloud_manifest,
            2,
        )
        .expect("promotion must succeed");

        assert_eq!(result.change_number, 7);
        assert_eq!(result.files.len(), 2);
        assert!(!staging_dir.exists(), "staging dir must be cleaned up");

        // Both files exist in Vault with sanitized relative paths
        let vault_files = vault_dir
            .join(acct_id.to_string())
            .join(app_id.to_string())
            .join("files");
        assert_eq!(
            fs::read(vault_files.join("slot1").join("profile.sav")).unwrap(),
            std_bytes
        );
        assert_eq!(
            fs::read(vault_files.join("EldenRing").join("er0000.sl2")).unwrap(),
            auto_bytes
        );

        // manifest.tsv persisted with CN 7 and sanitized filenames
        let manifest_text = fs::read_to_string(
            vault_dir
                .join(acct_id.to_string())
                .join(app_id.to_string())
                .join("manifest.tsv"),
        )
        .unwrap();
        let parsed = parse_manifest(&manifest_text);
        assert_eq!(parsed.change_number, 7);
        assert!(parsed.files.contains_key("slot1/profile.sav"));
        assert!(parsed.files.contains_key("EldenRing/er0000.sl2"));
        assert_eq!(parsed.files["EldenRing/er0000.sl2"].root_token, "%WinMyDocuments%");

        // Standard save mirrored to Steam userdata/remote
        let remote_dir = steam_dir
            .join("userdata")
            .join(acct_id.to_string())
            .join(app_id.to_string())
            .join("remote");
        assert_eq!(
            fs::read(remote_dir.join("slot1").join("profile.sav")).unwrap(),
            std_bytes
        );

        // AutoCloud save MUST NOT be mirrored into Steam userdata/remote (R04)
        assert!(!remote_dir.join("EldenRing").join("er0000.sl2").exists());
        assert!(!remote_dir.join("er0000.sl2").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_failed_staging_or_sha1_mismatch_preserves_existing_local_vault() {
        let root = make_temp_test_dir("promote_fail");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let acct_id: u32 = 12345;
        let app_id: u32 = 292030;

        // Pre-populate existing local vault file + manifest
        let vault_app = vault_dir
            .join(acct_id.to_string())
            .join(app_id.to_string());
        let vault_files = vault_app.join("files");
        fs::create_dir_all(&vault_files).unwrap();
        let original_save = b"existing-precious-local-save";
        fs::write(vault_files.join("save.dat"), original_save).unwrap();
        let original_manifest = "# cr-clone vault manifest v1\nMETA\t3\t0\t\n";
        fs::write(vault_app.join("manifest.tsv"), original_manifest).unwrap();

        // Create staging dir with corrupted bytes (SHA-1 mismatch)
        let staging_dir = vault_app.join(".cr_dl_tmp_corrupt");
        fs::create_dir_all(&staging_dir).unwrap();
        let bad_staged = staging_dir.join("save.dat");
        fs::write(&bad_staged, b"corrupted-partial-download").unwrap();

        let staged = vec![StagedSaveFile {
            raw_filename: "save.dat".to_string(),
            root_token: String::new(),
            staged_path: bad_staged,
            timestamp: 1_750_000_500,
            expected_sha1: Some(sha1_digest(b"expected-valid-cloud-save")),
            platforms_to_sync: 0xFFFF_FFFF,
        }];

        let cloud_manifest = ManifestData {
            change_number: 9,
            app_build_id: 0,
            default_root_token: String::new(),
            files: HashMap::new(),
        };

        let err = promote_staged_saves_to_vault(
            &staging_dir,
            &vault_dir,
            &steam_dir,
            acct_id,
            app_id,
            &staged,
            &cloud_manifest,
            3,
        );
        assert!(err.is_err());
        assert!(!staging_dir.exists(), "staging dir must be removed on failure");
        assert_eq!(
            fs::read(vault_files.join("save.dat")).unwrap(),
            original_save,
            "existing local save must remain untouched"
        );
        assert_eq!(
            fs::read_to_string(vault_app.join("manifest.tsv")).unwrap(),
            original_manifest,
            "existing local manifest must remain untouched"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_collect_local_save_files_handles_cloud_only_and_populated_vault() {
        let root = make_temp_test_dir("collect_local");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let acct_id: u32 = 77777;
        let app_id: u32 = 1091500;

        // 1. Cloud-only game (no local vault or userdata) -> safe empty snapshot
        let empty_snap = collect_local_save_files(&steam_dir, &vault_dir, acct_id, app_id);
        assert_eq!(empty_snap.file_count, 0);
        assert_eq!(empty_snap.total_bytes, 0);
        assert_eq!(empty_snap.change_number, 0);
        assert!(empty_snap.files.is_empty());

        // 2. Populated vault with manifest.tsv + files
        let vault_app = vault_dir
            .join(acct_id.to_string())
            .join(app_id.to_string());
        let vault_files = vault_app.join("files");
        fs::create_dir_all(&vault_files).unwrap();
        let data = b"cyberpunk-save-data-123456";
        fs::write(vault_files.join("sav.dat"), data).unwrap();

        let mut manifest = ManifestData {
            change_number: 12,
            app_build_id: 0,
            default_root_token: String::new(),
            files: HashMap::new(),
        };
        manifest.files.insert(
            "sav.dat".to_string(),
            ManifestFileRecord {
                filename: "sav.dat".to_string(),
                root_token: "%WinSavedGames%".to_string(),
                sha1: sha1_digest(data),
                timestamp: 1_760_000_000,
                raw_size: data.len() as u64,
                platforms_to_sync: 0xFFFF_FFFF,
            },
        );
        fs::write(vault_app.join("manifest.tsv"), serialize_manifest(&manifest)).unwrap();

        let pop_snap = collect_local_save_files(&steam_dir, &vault_dir, acct_id, app_id);
        assert_eq!(pop_snap.change_number, 12);
        assert_eq!(pop_snap.file_count, 1);
        assert_eq!(pop_snap.total_bytes, data.len() as u64);
        assert_eq!(pop_snap.last_modified_ts, Some(1_760_000_000));
        assert_eq!(pop_snap.files[0].filename, "sav.dat");
        assert_eq!(pop_snap.files[0].root_token, "%WinSavedGames%");
        assert_eq!(
            pop_snap.files[0].sha1_hex.as_deref(),
            Some(to_hex(&sha1_digest(data)).as_str())
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_reconcile_remote_files_ignores_extra_drive_files_outside_manifest() {
        let save_a = b"declared-save-a";
        let save_b = b"declared-autocloud-b";

        let mut manifest = ManifestData {
            change_number: 6,
            app_build_id: 1,
            default_root_token: String::new(),
            files: HashMap::new(),
        };
        manifest.files.insert(
            "slot1/save_a.dat".to_string(),
            ManifestFileRecord {
                filename: "slot1/save_a.dat".to_string(),
                root_token: String::new(),
                sha1: sha1_digest(save_a),
                timestamp: 1_760_000_010,
                raw_size: save_a.len() as u64,
                platforms_to_sync: 0xFFFF_FFFF,
            },
        );
        manifest.files.insert(
            "Docs/save_b.sl2".to_string(),
            ManifestFileRecord {
                filename: "Docs/save_b.sl2".to_string(),
                root_token: "%WinMyDocuments%".to_string(),
                sha1: sha1_digest(save_b),
                timestamp: 1_760_000_020,
                raw_size: save_b.len() as u64,
                platforms_to_sync: 0xFFFF_FFFF,
            },
        );

        let remote_files = vec![
            RemoteDriveFile {
                file_id: "id-a".to_string(),
                rel_path: "slot1/save_a.dat".to_string(),
                root_token: String::new(),
                size: save_a.len() as u64,
                timestamp: Some(1_760_000_010),
            },
            RemoteDriveFile {
                file_id: "id-b".to_string(),
                rel_path: "Docs/save_b.sl2".to_string(),
                root_token: String::new(),
                size: save_b.len() as u64,
                timestamp: Some(1_760_000_020),
            },
            RemoteDriveFile {
                file_id: "id-deleted-stale".to_string(),
                rel_path: "old_deleted_save.sav".to_string(),
                root_token: String::new(),
                size: 999,
                timestamp: Some(1_750_000_000),
            },
        ];

        let reconciled = reconcile_remote_files_with_manifest(true, &manifest, &remote_files)
            .expect("reconciliation must succeed when all manifest files exist");
        assert_eq!(reconciled.len(), 2);
        let paths: Vec<&str> = reconciled
            .iter()
            .map(|r| r.manifest_rel_path.as_str())
            .collect();
        assert_eq!(paths, vec!["Docs/save_b.sl2", "slot1/save_a.dat"]);
        assert!(
            !paths.contains(&"old_deleted_save.sav"),
            "extra/deleted Drive file outside manifest.tsv must be ignored"
        );
        assert_eq!(reconciled[0].root_token, "%WinMyDocuments%");
        assert_eq!(reconciled[0].expected_sha1, Some(sha1_digest(save_b)));
        assert_eq!(reconciled[1].root_token, "");
        assert_eq!(reconciled[1].expected_sha1, Some(sha1_digest(save_a)));
    }

    #[test]
    fn test_reconcile_remote_files_aborts_on_missing_manifest_file_preserving_local_vault() {
        let root = make_temp_test_dir("reconcile_missing");
        let vault_dir = root.join("vault");
        let acct_id: u32 = 42424;
        let app_id: u32 = 1245620;

        // Pre-populate intact Local Vault
        let vault_app = vault_dir
            .join(acct_id.to_string())
            .join(app_id.to_string());
        let vault_files = vault_app.join("files");
        fs::create_dir_all(&vault_files).unwrap();
        let original_save = b"local-vault-intact-save";
        let original_manifest = "# cr-clone vault manifest v1\nMETA\t2\t0\t\n";
        fs::write(vault_files.join("existing.sav"), original_save).unwrap();
        fs::write(vault_app.join("manifest.tsv"), original_manifest).unwrap();

        let mut cloud_manifest = ManifestData {
            change_number: 8,
            app_build_id: 0,
            default_root_token: String::new(),
            files: HashMap::new(),
        };
        cloud_manifest.files.insert(
            "present.sav".to_string(),
            ManifestFileRecord {
                filename: "present.sav".to_string(),
                root_token: String::new(),
                sha1: sha1_digest(b"present-bytes"),
                timestamp: 1_760_000_050,
                raw_size: 13,
                platforms_to_sync: 0xFFFF_FFFF,
            },
        );
        cloud_manifest.files.insert(
            "missing_from_drive.sav".to_string(),
            ManifestFileRecord {
                filename: "missing_from_drive.sav".to_string(),
                root_token: String::new(),
                sha1: sha1_digest(b"missing-bytes"),
                timestamp: 1_760_000_060,
                raw_size: 13,
                platforms_to_sync: 0xFFFF_FFFF,
            },
        );

        let remote_files = vec![RemoteDriveFile {
            file_id: "id-present".to_string(),
            rel_path: "present.sav".to_string(),
            root_token: String::new(),
            size: 13,
            timestamp: Some(1_760_000_050),
        }];

        let err = reconcile_remote_files_with_manifest(true, &cloud_manifest, &remote_files)
            .expect_err("missing manifest file must abort download reconciliation");
        assert_eq!(err, vec!["missing_from_drive.sav".to_string()]);

        // Local Vault remains completely untouched because download aborted before staging/promotion
        assert_eq!(
            fs::read(vault_files.join("existing.sav")).unwrap(),
            original_save
        );
        assert_eq!(
            fs::read_to_string(vault_app.join("manifest.tsv")).unwrap(),
            original_manifest
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_promote_staged_saves_rolls_back_vault_and_userdata_on_partial_io_failure() {
        let root = make_temp_test_dir("promote_rollback");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let acct_id: u32 = 33333;
        let app_id: u32 = 1091500;

        // Pre-populate Local Vault and Steam userdata/remote
        let vault_app = vault_dir
            .join(acct_id.to_string())
            .join(app_id.to_string());
        let vault_files = vault_app.join("files");
        fs::create_dir_all(&vault_files).unwrap();

        let remote_dir = steam_dir
            .join("userdata")
            .join(acct_id.to_string())
            .join(app_id.to_string())
            .join("remote");
        fs::create_dir_all(&remote_dir).unwrap();

        let orig_vault_save = b"original-vault-save-v1";
        let orig_remote_save = b"original-remote-save-v1";
        let orig_manifest = "# cr-clone vault manifest v1\nMETA\t4\t0\t\n";
        fs::write(vault_files.join("a_existing.sav"), orig_vault_save).unwrap();
        fs::write(remote_dir.join("a_existing.sav"), orig_remote_save).unwrap();
        fs::write(vault_app.join("manifest.tsv"), orig_manifest).unwrap();

        // Create a directory colliding with the 3rd file's destination path to deterministically
        // trigger a mid-promotion I/O failure on both Windows and Linux.
        fs::create_dir_all(vault_files.join("c_fail_collision.sav")).unwrap();

        let staging_dir = vault_app.join(".cr_dl_tmp_rollback");
        fs::create_dir_all(&staging_dir).unwrap();
        let new_a = b"new-overwritten-save-v2";
        let new_b = b"brand-new-save-file";
        let new_c = b"will-fail-on-write";
        fs::write(staging_dir.join("a_existing.sav"), new_a).unwrap();
        fs::write(staging_dir.join("b_created.sav"), new_b).unwrap();
        fs::write(staging_dir.join("c_fail_collision.sav"), new_c).unwrap();

        let staged = vec![
            StagedSaveFile {
                raw_filename: "a_existing.sav".to_string(),
                root_token: String::new(),
                staged_path: staging_dir.join("a_existing.sav"),
                timestamp: 1_760_001_000,
                expected_sha1: Some(sha1_digest(new_a)),
                platforms_to_sync: 0xFFFF_FFFF,
            },
            StagedSaveFile {
                raw_filename: "b_created.sav".to_string(),
                root_token: String::new(),
                staged_path: staging_dir.join("b_created.sav"),
                timestamp: 1_760_001_000,
                expected_sha1: Some(sha1_digest(new_b)),
                platforms_to_sync: 0xFFFF_FFFF,
            },
            StagedSaveFile {
                raw_filename: "c_fail_collision.sav".to_string(),
                root_token: String::new(),
                staged_path: staging_dir.join("c_fail_collision.sav"),
                timestamp: 1_760_001_000,
                expected_sha1: Some(sha1_digest(new_c)),
                platforms_to_sync: 0xFFFF_FFFF,
            },
        ];

        let cloud_manifest = ManifestData {
            change_number: 10,
            app_build_id: 0,
            default_root_token: String::new(),
            files: HashMap::new(),
        };

        let res = promote_staged_saves_to_vault(
            &staging_dir,
            &vault_dir,
            &steam_dir,
            acct_id,
            app_id,
            &staged,
            &cloud_manifest,
            4,
        );
        assert!(res.is_err(), "mid-promotion I/O failure must return Err");
        assert!(!staging_dir.exists(), "staging dir must be cleaned up after rollback");

        // Overwritten file rolled back in both Vault and Steam userdata/remote
        assert_eq!(
            fs::read(vault_files.join("a_existing.sav")).unwrap(),
            orig_vault_save,
            "existing vault file must be restored by rollback"
        );
        assert_eq!(
            fs::read(remote_dir.join("a_existing.sav")).unwrap(),
            orig_remote_save,
            "existing userdata/remote file must be restored by rollback"
        );

        // Newly created file removed from both Vault and Steam userdata/remote
        assert!(
            !vault_files.join("b_created.sav").exists(),
            "newly created vault file must be removed by rollback"
        );
        assert!(
            !remote_dir.join("b_created.sav").exists(),
            "newly created userdata/remote file must be removed by rollback"
        );

        // manifest.tsv preserved untouched at CN 4
        assert_eq!(
            fs::read_to_string(vault_app.join("manifest.tsv")).unwrap(),
            orig_manifest,
            "manifest.tsv must remain untouched after rollback"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_discovery_result_cache_returns_fresh_entry_and_invalidates_on_clear() {
        clear_cloud_discovery_cache();
        let key = (
            "/steam/test".to_string(),
            "/vault/test".to_string(),
            Some(12345),
            true,
        );
        assert!(cache_get_discovery_result(&key).is_none());

        let found_res = CloudDiscoveryResultDto {
            status: "found".to_string(),
            account_mode: "active_account".to_string(),
            active_local_account: 12345,
            accounts_found: vec![12345],
            multiple_accounts: false,
            games_count: 1,
            saves_count: 2,
            total_bytes: 2048,
            total_size_formatted: format_size(2048),
            games: Vec::new(),
            message: "ok".to_string(),
            error: None,
        };
        cache_put_discovery_result(key.clone(), found_res);

        let hit = cache_get_discovery_result(&key).expect("cache should hit within TTL");
        assert_eq!(hit.status, "found");
        assert_eq!(hit.games_count, 1);

        // Different language or path misses cache
        let other_key = (
            "/steam/test".to_string(),
            "/vault/test".to_string(),
            Some(12345),
            false,
        );
        assert!(cache_get_discovery_result(&other_key).is_none());

        // Invalidation clears cached discovery result
        clear_cloud_discovery_cache();
        assert!(cache_get_discovery_result(&key).is_none());
    }

    #[test]
    fn test_i18n_js_has_pt_br_and_en_us_parity_for_all_cloud_discovery_keys() {
        let i18n_src = include_str!("../ui/i18n.js");
        let locales_start = i18n_src
            .find("const CHRONO_LOCALES")
            .expect("i18n.js must define CHRONO_LOCALES");
        let locales_src = &i18n_src[locales_start..];
        let en_start = locales_src
            .find("\"en-US\": {")
            .expect("CHRONO_LOCALES must contain en-US locale block");
        let pt_start = locales_src
            .find("\"pt-BR\": {")
            .expect("CHRONO_LOCALES must contain pt-BR locale block");
        assert!(
            en_start < pt_start,
            "expected en-US block before pt-BR block in CHRONO_LOCALES"
        );
        let en_block = &locales_src[en_start..pt_start];
        let pt_block = &locales_src[pt_start..];

        let required_keys = [
            "games.filter_cloud",
            "games.origin_cloud",
            "games.cloud_only",
            "games.cloud_only_short",
            "games.account_badge",
            "games.cloud_saves_summary",
            "games.cloud_zero_saves",
            "games.cloud_discovering",
            "games.cloud_found_summary",
            "games.cloud_empty_title",
            "games.cloud_empty_desc",
            "games.cloud_disconnected_title",
            "games.cloud_disconnected_desc",
            "games.cloud_auth_expired_title",
            "games.cloud_auth_expired_desc",
            "games.cloud_error_title",
            "games.cloud_error_desc",
            "games.cloud_fallback_accounts_hint",
            "games.btn_connect_gdrive",
            "games.btn_reconnect_gdrive",
            "games.btn_retry_cloud",
            "games.btn_open_cloud_tab",
            "games.detail_saves_section_title",
            "games.detail_cloud_saves_pill",
            "games.detail_local_saves_pill",
            "games.detail_saves_loading",
            "games.detail_saves_empty_cloud",
            "games.detail_saves_empty_both",
            "games.detail_th_file",
            "games.detail_th_size",
            "games.detail_th_updated",
            "games.detail_th_location",
            "games.loc_cloud_only",
            "games.loc_local_only",
            "games.loc_both",
            "games.btn_download_cloud",
            "games.btn_downloading_cloud",
            "games.download_in_progress",
            "games.download_already_running",
            "games.download_success_banner",
            "games.download_up_to_date_banner",
            "games.download_local_newer_banner",
            "games.download_error_banner",
            "games.download_disabled_no_files",
            "games.btn_retry_download",
            "games.cloud_discovering_folders",
            "games.cloud_inspecting_progress",
            "games.cloud_details_pending",
            "games.cloud_details_error_short",
            "games.cloud_rate_limit_wait",
            "games.cloud_rate_limit_title",
            "games.cloud_rate_limit_desc_time",
            "games.cloud_rate_limit_pending_suffix",
            "games.cloud_rate_limit_empty_hint",
            "games.btn_refresh_cloud_waiting",
            "games.btn_retry_waiting",
            "games.cloud_cached_hint",
            "games.detail_saves_error_title",
            "games.detail_saves_rate_limited",
            "games.btn_retry_item",
            "gdrive.discovering_after_connect",
            "gdrive.discovered_folders_found",
            "gdrive.discovered_found",
            "gdrive.discovered_empty",
            "gdrive.discovered_error",
            "gdrive.discovered_auth_expired",
        ];

        for key in required_keys {
            let needle = format!("\"{}\":", key);
            assert!(
                en_block.contains(&needle),
                "Missing en-US translation key in ui/i18n.js: {}",
                key
            );
            assert!(
                pt_block.contains(&needle),
                "Missing pt-BR translation key in ui/i18n.js: {}",
                key
            );
        }
    }

    fn make_drive_folder(id: &str, name: &str) -> DriveFileItem {
        DriveFileItem {
            id: id.to_string(),
            name: name.to_string(),
            mime_type: DRIVE_FOLDER_MIME.to_string(),
            size: 0,
            md5_checksum: None,
            modified_time: None,
        }
    }

    #[test]
    fn test_resolve_account_app_folders_fast_path_skips_root_listing() {
        let mut root_listed = false;
        let mut listed_parents: Vec<String> = Vec::new();

        let res = resolve_account_app_folders(
            111,
            "root_ck",
            |parent_id, name| {
                assert_eq!(parent_id, "root_ck");
                assert_eq!(name, "111");
                DriveListStatus::Ok(Some("acct_111_folder".to_string()))
            },
            |parent_id| {
                listed_parents.push(parent_id.to_string());
                if parent_id == "root_ck" {
                    root_listed = true;
                    panic!("fast path must never list root_folder_id when active account has valid apps");
                }
                assert_eq!(parent_id, "acct_111_folder");
                DriveListStatus::Ok(vec![
                    make_drive_folder("sys_760", "760"),
                    make_drive_folder("app_er", "1245620"),
                ])
            },
        )
        .expect("fast path must succeed");

        assert!(!root_listed);
        assert_eq!(listed_parents, vec!["acct_111_folder".to_string()]);
        let (selected, mode) = select_target_cloud_accounts(111, &res.account_apps_pairs);
        assert_eq!(mode, "active_account");
        assert_eq!(selected, vec![111]);
        assert_eq!(
            res.app_folders_by_account.get(&111),
            Some(&vec![(1245620, "app_er".to_string())])
        );
    }

    #[test]
    fn test_resolve_account_app_folders_fallback_when_active_missing() {
        let mut listed_parents: Vec<String> = Vec::new();

        let res = resolve_account_app_folders(
            999,
            "root_ck",
            |parent_id, name| {
                assert_eq!(parent_id, "root_ck");
                assert_eq!(name, "999");
                DriveListStatus::Ok(None)
            },
            |parent_id| {
                listed_parents.push(parent_id.to_string());
                match parent_id {
                    "root_ck" => DriveListStatus::Ok(vec![
                        make_drive_folder("acct_111", "111"),
                        make_drive_folder("acct_222", "222"),
                    ]),
                    "acct_111" => DriveListStatus::Ok(vec![make_drive_folder("app_1", "1245620")]),
                    "acct_222" => DriveListStatus::Ok(vec![make_drive_folder("app_2", "292030")]),
                    other => panic!("unexpected list_folders({})", other),
                }
            },
        )
        .expect("fallback must succeed");

        assert_eq!(
            listed_parents,
            vec![
                "root_ck".to_string(),
                "acct_111".to_string(),
                "acct_222".to_string()
            ]
        );
        let (selected, mode) = select_target_cloud_accounts(999, &res.account_apps_pairs);
        assert_eq!(mode, "all_accounts_fallback");
        assert_eq!(selected, vec![111, 222]);
    }

    #[test]
    fn test_resolve_account_app_folders_fallback_when_active_has_only_system_apps_without_relisting() {
        let mut listed_parents: Vec<String> = Vec::new();

        let res = resolve_account_app_folders(
            999,
            "root_ck",
            |parent_id, name| {
                assert_eq!(parent_id, "root_ck");
                assert_eq!(name, "999");
                DriveListStatus::Ok(Some("acct_999".to_string()))
            },
            |parent_id| {
                listed_parents.push(parent_id.to_string());
                match parent_id {
                    "acct_999" => DriveListStatus::Ok(vec![
                        make_drive_folder("sys_760", "760"),
                        make_drive_folder("sys_ctrl", "241100"),
                    ]),
                    "root_ck" => DriveListStatus::Ok(vec![
                        make_drive_folder("acct_999", "999"),
                        make_drive_folder("acct_222", "222"),
                    ]),
                    "acct_222" => DriveListStatus::Ok(vec![make_drive_folder("app_2", "292030")]),
                    other => panic!("unexpected list_folders({})", other),
                }
            },
        )
        .expect("fallback must succeed without relisting active account");

        assert_eq!(
            listed_parents.iter().filter(|p| p.as_str() == "acct_999").count(),
            1,
            "active account folder must not be listed twice during fallback"
        );
        assert_eq!(
            listed_parents,
            vec![
                "acct_999".to_string(),
                "root_ck".to_string(),
                "acct_222".to_string()
            ]
        );
        let (selected, mode) = select_target_cloud_accounts(999, &res.account_apps_pairs);
        assert_eq!(mode, "all_accounts_fallback");
        assert_eq!(selected, vec![222]);
    }

    #[test]
    fn test_resolve_account_app_folders_propagates_diagnostic_error_details() {
        let err = resolve_account_app_folders(
            0,
            "root_ck",
            |_parent_id, _name| panic!("find_folder should not be called when active_local_account == 0"),
            |parent_id| {
                assert_eq!(parent_id, "root_ck");
                DriveListStatus::Error("http=503 reason=backendError attempts=2".to_string())
            },
        )
        .err()
        .expect("root list failure must propagate diagnostic details");

        match err {
            AccountFolderResolutionError::Failed { code, detail } => {
                assert_eq!(code, "drive_accounts_list_error");
                assert_eq!(
                    format_cloud_error_code(code, &detail),
                    "drive_accounts_list_error [http=503 reason=backendError attempts=2]"
                );
            }
            other => panic!("expected Failed error, got {:?}", other),
        }
    }

    fn make_drive_file(id: &str, name: &str, size: u64, modified: Option<&str>) -> DriveFileItem {
        DriveFileItem {
            id: id.to_string(),
            name: name.to_string(),
            mime_type: "application/octet-stream".to_string(),
            size,
            md5_checksum: None,
            modified_time: modified.map(|s| s.to_string()),
        }
    }

    // S-3: Persistent cache roundtrip, atomic write, fingerprint isolation, schema/corruption handling, clear
    #[test]
    fn test_persisted_cloud_cache_roundtrip_atomic_and_fingerprint_isolation() {
        let dir = make_temp_test_dir("persisted_cache_s3");
        let cache_path = dir.join("cloud_catalog_cache.json");
        let token_path = dir.join("chronokeep_gdrive.json");

        fs::write(&token_path, r#"{"refresh_token":"1//test_refresh_token_account_A"}"#).unwrap();
        let fp_a = compute_account_fingerprint(&token_path).expect("fingerprint A");
        assert_eq!(fp_a.len(), 16);
        assert!(!fp_a.contains("test_refresh_token"));

        let sample = PersistedCloudCatalogCache {
            schema_version: CLOUD_CATALOG_CACHE_SCHEMA_VERSION,
            account_fingerprint: fp_a.clone(),
            updated_at_ts: 1_766_760_000,
            active_local_account: 123456,
            accounts_found: vec![123456],
            multiple_accounts: false,
            items: vec![
                PersistedCloudCatalogItem {
                    account_id: 123456,
                    app_id: 4348910,
                    folder_id: "fid_4348910".to_string(),
                    details_loaded: true,
                    change_number: 4,
                    has_manifest: true,
                    manifest_md5: Some("md5_4348910".to_string()),
                    last_sync_ts: Some(1_766_759_500),
                    files: vec![CloudSaveFileDto {
                        filename: "save01.sav".to_string(),
                        root_token: "%WinAppDataLocal%".to_string(),
                        size: 8192,
                        size_formatted: format_size(8192),
                        timestamp: Some(1_766_759_500),
                        sha1_hex: Some("abc123".to_string()),
                    }],
                    inspected_at_ts: Some(1_766_760_000),
                    has_stats: false,
                    stats_file_id: None,
                    stats_md5: None,
                    stats_modified_ts: None,
                    stats_meta_checked: false,
                },
                // System AppID must be filtered out on load (R02)
                PersistedCloudCatalogItem {
                    account_id: 123456,
                    app_id: 760,
                    folder_id: "fid_sys".to_string(),
                    details_loaded: true,
                    change_number: 1,
                    has_manifest: true,
                    manifest_md5: None,
                    last_sync_ts: None,
                    files: Vec::new(),
                    inspected_at_ts: None,
                    has_stats: false,
                    stats_file_id: None,
                    stats_md5: None,
                    stats_modified_ts: None,
                    stats_meta_checked: false,
                },
            ],
        };

        save_persisted_cloud_cache_to_path(&cache_path, &sample);
        assert!(cache_path.is_file());
        assert!(!cache_path.with_extension("json.tmp").exists());

        // Same fingerprint hits and strips system AppIDs
        let loaded = load_persisted_cloud_cache_from_path(&cache_path, &fp_a)
            .expect("valid cache must load for matching fingerprint");
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].app_id, 4348910);
        assert!(loaded.items[0].details_loaded);
        assert_eq!(loaded.items[0].files.len(), 1);

        // Different fingerprint returns None
        assert!(load_persisted_cloud_cache_from_path(&cache_path, "deadbeef00000000").is_none());

        // Incompatible schema version returns None
        let mut wrong_schema = sample.clone();
        wrong_schema.schema_version = 99;
        save_persisted_cloud_cache_to_path(&cache_path, &wrong_schema);
        assert!(load_persisted_cloud_cache_from_path(&cache_path, &fp_a).is_none());

        // Corrupted JSON returns None silently
        fs::write(&cache_path, "{broken json").unwrap();
        assert!(load_persisted_cloud_cache_from_path(&cache_path, &fp_a).is_none());

        // Clear removes file
        clear_persisted_cloud_cache_at_path(&cache_path);
        assert!(!cache_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    // S-4: Upsert Phase 1 folders keeps ready items, marks new items pending, removes absent items
    #[test]
    fn test_persisted_cloud_cache_never_marks_pending_as_loaded_or_overwrites_valid_on_error() {
        let dir = make_temp_test_dir("persisted_cache_s4");
        let cache_path = dir.join("cloud_catalog_cache.json");
        let fp = "a1b2c3d4e5f60718";

        // Seed 2 ready games: 2420110 (stays) and 999999 (removed in next Phase 1)
        let app_stay = CachedCloudApp {
            account_id: 111,
            app_id: 2420110,
            app_folder_id: "fid_2420110_old".to_string(),
            change_number: 5,
            has_manifest: true,
            last_sync_ts: Some(1_766_700_000),
            files: vec![CloudSaveFileDto {
                filename: "slot1.sav".to_string(),
                root_token: String::new(),
                size: 2048,
                size_formatted: format_size(2048),
                timestamp: Some(1_766_700_000),
                sha1_hex: Some("1111".to_string()),
            }],
            manifest_opt: None,
            cached_at: Instant::now(),
        };
        let app_removed = CachedCloudApp {
            account_id: 111,
            app_id: 999999,
            app_folder_id: "fid_removed".to_string(),
            change_number: 2,
            has_manifest: true,
            last_sync_ts: Some(1_766_600_000),
            files: Vec::new(),
            manifest_opt: None,
            cached_at: Instant::now(),
        };
        upsert_persisted_cloud_item_details_at_path(&cache_path, fp, 111, &app_stay);
        upsert_persisted_cloud_item_details_at_path(&cache_path, fp, 111, &app_removed);

        // Phase 1 discovers 2420110 (updated folder id) + brand-new 4348910, and confirms 999999 absent
        let merged = upsert_persisted_cloud_folders_at_path(
            &cache_path,
            fp,
            111,
            vec![111],
            &[
                (111, 2420110, "fid_2420110_new".to_string()),
                (111, 4348910, "fid_4348910".to_string()),
                (111, 760, "fid_sys_760".to_string()),
            ],
        );

        assert_eq!(merged.items.len(), 2);

        let item_2420110 = merged
            .items
            .iter()
            .find(|i| i.app_id == 2420110)
            .expect("2420110 must remain");
        assert!(item_2420110.details_loaded, "previously ready item stays loaded");
        assert_eq!(item_2420110.folder_id, "fid_2420110_new");
        assert_eq!(item_2420110.files.len(), 1);
        assert_eq!(item_2420110.change_number, 5);

        let item_4348910 = merged
            .items
            .iter()
            .find(|i| i.app_id == 4348910)
            .expect("4348910 must be added");
        assert!(
            !item_4348910.details_loaded,
            "brand-new item from Phase 1 must be details_loaded=false (pending)"
        );
        assert!(item_4348910.files.is_empty());

        assert!(
            !merged.items.iter().any(|i| i.app_id == 999999),
            "absent game confirmed in Phase 1 must be removed"
        );
        assert!(
            !merged.items.iter().any(|i| i.app_id == 760),
            "system AppID must never be persisted"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    // S-5: Phase 1 discovers 100% of valid AppIDs across duplicate ChronoKeep roots and accounts, excluding system IDs
    #[test]
    fn test_discover_all_cloud_account_app_folders_finds_all_accounts_and_duplicates_excluding_system() {
        let root_ids = vec!["root_ck_1".to_string(), "root_ck_2".to_string()];

        let res = discover_all_cloud_account_app_folders(&root_ids, |parent_id| match parent_id {
            "root_ck_1" => DriveListStatus::Ok(vec![
                make_drive_folder("acct_111_a", "111"),
                make_drive_folder("acct_non_num", "README"),
                make_drive_folder("acct_zero", "0"),
            ]),
            "root_ck_2" => DriveListStatus::Ok(vec![
                make_drive_folder("acct_111_b", "111"), // duplicate account folder in 2nd root!
                make_drive_folder("acct_222", "222"),
            ]),
            "acct_111_a" => DriveListStatus::Ok(vec![
                make_drive_folder("f_2420110", "2420110"),
                make_drive_folder("f_sys_0", "0"),
                make_drive_folder("f_sys_7", "7"),
                make_drive_folder("f_sys_760", "760"),
                make_drive_folder("f_sys_241100", "241100"),
                make_drive_folder("f_sys_241300", "241300"),
                make_drive_folder("f_readme", "README"),
            ]),
            "acct_111_b" => DriveListStatus::Ok(vec![
                make_drive_folder("f_2420110_dup", "2420110"),
                make_drive_folder("f_4348910", "4348910"),
            ]),
            "acct_222" => DriveListStatus::Ok(vec![make_drive_folder("f_1245620", "1245620")]),
            other => panic!("unexpected list_folders_all({})", other),
        })
        .expect("Phase 1 discovery must succeed");

        let acct_111_apps = res
            .app_folders_by_account
            .get(&111)
            .expect("account 111 must be present");
        let acct_111_ids: Vec<u32> = acct_111_apps.iter().map(|(id, _)| *id).collect();
        assert_eq!(acct_111_ids, vec![2420110, 4348910]);
        // Canonical first folder_id kept for deduplicated 2420110
        assert_eq!(acct_111_apps[0].1, "f_2420110");
        assert_eq!(acct_111_apps[1].1, "f_4348910");

        let acct_222_apps = res
            .app_folders_by_account
            .get(&222)
            .expect("account 222 must be present");
        assert_eq!(acct_222_apps, &vec![(1245620, "f_1245620".to_string())]);

        // No system AppID anywhere
        for apps in res.app_folders_by_account.values() {
            for (app_id, _) in apps {
                assert!(!is_system_app_id(*app_id));
            }
        }
    }

    // S-6: Manifest download error (429 / timeout) aborts with Error instead of falling back to 0 saves
    #[test]
    fn test_inspect_cloud_app_folder_manifest_download_error_does_not_fallback_to_zero_saves() {
        let mut list_calls = 0usize;

        let res_429 = inspect_cloud_app_folder_with_ops(
            111,
            4348910,
            "folder_4348910",
            |fid| {
                list_calls += 1;
                assert_eq!(fid, "folder_4348910");
                DriveListStatus::Ok(vec![
                    make_drive_file("manifest_id", "manifest.tsv", 512, Some("2026-12-25T10:00:00Z")),
                    make_drive_folder("sub_saves", "Saves"),
                ])
            },
            |file_id| {
                assert_eq!(file_id, "manifest_id");
                DriveListStatus::Error("http=429 reason=userRateLimitExceeded attempts=2".to_string())
            },
        );

        assert_eq!(
            list_calls, 1,
            "must NOT traverse subfolders recursively when manifest.tsv download fails"
        );
        match res_429 {
            DriveListStatus::Error(diag) => {
                assert!(is_rate_limited_diagnostic(&diag));
                assert!(diag.contains("http=429"));
            }
            other => panic!("expected DriveListStatus::Error, got {:?}", other),
        }

        // Also test transport timeout
        let res_timeout = inspect_cloud_app_folder_with_ops(
            111,
            4348910,
            "folder_4348910",
            |_| {
                DriveListStatus::Ok(vec![make_drive_file(
                    "manifest_id",
                    "manifest.tsv",
                    512,
                    None,
                )])
            },
            |_| DriveListStatus::Error("winhttp=12002 stage=recv attempts=2".to_string()),
        );
        match res_timeout {
            DriveListStatus::Error(diag) => {
                assert!(!is_rate_limited_diagnostic(&diag));
                assert!(diag.contains("winhttp=12002"));
            }
            other => panic!("expected DriveListStatus::Error on timeout, got {:?}", other),
        }
    }

    // S-7: Legacy folder without manifest.tsv preserves %Token% AutoCloud subfolders without token duplication (R04)
    #[test]
    fn test_collect_drive_files_recursive_preserves_token_subfolders() {
        let root_items = vec![
            make_drive_folder("tok_docs_id", "%WinMyDocuments%"),
            make_drive_file("std_save_id", "profile.sav", 1024, Some("2026-12-25T12:00:00Z")),
        ];

        let mut out: Vec<RemoteDriveFile> = Vec::new();
        let mut lister = |folder_id: &str| match folder_id {
            "tok_docs_id" => DriveListStatus::Ok(vec![make_drive_folder("game_dir_id", "MyGame")]),
            "game_dir_id" => DriveListStatus::Ok(vec![make_drive_file(
                "auto_save_id",
                "slot1.sl2",
                4096,
                Some("2026-12-25T12:05:00Z"),
            )]),
            other => panic!("unexpected folder_id {}", other),
        };

        let status = collect_drive_files_recursive_with_lister(
            root_items,
            "",
            "",
            0,
            &mut lister,
            &mut out,
        );
        assert_eq!(status, DriveListStatus::Ok(()));
        assert_eq!(out.len(), 2);

        let auto_file = out
            .iter()
            .find(|f| f.file_id == "auto_save_id")
            .expect("AutoCloud file inside %WinMyDocuments% must be collected");
        assert_eq!(auto_file.root_token, "%WinMyDocuments%");
        assert_eq!(auto_file.rel_path, "MyGame/slot1.sl2");
        assert!(
            !auto_file.rel_path.contains("%WinMyDocuments%"),
            "rel_path must not duplicate root token (R04)"
        );

        let std_file = out
            .iter()
            .find(|f| f.file_id == "std_save_id")
            .expect("standard file must be collected");
        assert_eq!(std_file.root_token, "");
        assert_eq!(std_file.rel_path, "profile.sav");
    }

    #[test]
    fn test_s18_cloud_discovery_prechecks_global_pause_and_xproc_lease() {
        let _rl_lock = cr_common::gdrive_rate_limit::RATE_LIMIT_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "ck_cloud_disc_s18_{}_{}",
            std::process::id(),
            nanos
        ));
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        fs::create_dir_all(&steam_dir).unwrap();
        fs::create_dir_all(&vault_dir).unwrap();
        fs::write(
            steam_dir.join("chronokeep_gdrive.json"),
            r#"{"refresh_token":"s18_mock_refresh"}"#,
        )
        .unwrap();

        let rl_path = root.join("gdrive_rate_limit.json");
        cr_common::gdrive_rate_limit::set_shared_state_path_override(Some(rl_path));
        cr_common::gdrive_rate_limit::reset_rate_limit_state_for_tests();

        let acct = 182447275u32;
        let app = 457140u32;

        // 1) Activate global pause -> discover_cloud_game_folders_impl & inspect_cloud_game_item_impl short-circuit with rate_limited=true and retry_after_ms >= 1000
        let _ = cr_common::gdrive_rate_limit::record_rate_limit_hit(
            Some("rateLimitExceeded"),
            Some(35),
            "daemon",
        );

        let folders_res = discover_cloud_game_folders_impl(&steam_dir, &vault_dir, Some(acct), true);
        assert_eq!(folders_res.status, "error");
        assert!(folders_res.rate_limited);
        assert!(
            folders_res.retry_after_ms.unwrap_or(0) >= 1_000,
            "expected real retry_after_ms >= 1000, got {:?}",
            folders_res.retry_after_ms
        );

        let inspect_res =
            inspect_cloud_game_item_impl(app, acct, None, &steam_dir, &vault_dir, true);
        assert_eq!(inspect_res.status, "error");
        assert!(inspect_res.rate_limited);
        assert!(
            inspect_res.retry_after_ms.unwrap_or(0) >= 1_000,
            "expected real retry_after_ms >= 1000, got {:?}",
            inspect_res.retry_after_ms
        );

        // 2) Clear pause; daemon holds cross-process transfer lease -> download_cloud_game_saves_impl returns already_in_progress (AC-09)
        cr_common::gdrive_rate_limit::reset_rate_limit_state_for_tests();
        let daemon_lease = cr_common::gdrive_rate_limit::try_acquire_cross_process_transfer_lease(
            acct, app, "upload", "daemon",
        )
        .expect("daemon lease");

        let dl_res = download_cloud_game_saves_impl(app, acct, &steam_dir, &vault_dir);
        assert!(!dl_res.success);
        assert_eq!(dl_res.status, "already_in_progress");
        drop(daemon_lease);

        // 3) get_game_save_details_impl under global pause returns cloud_fetch_status == "rate_limited" (preserving local_files, 0 HTTP)
        let local_save_path = vault_dir
            .join(acct.to_string())
            .join(app.to_string())
            .join("files")
            .join("local_slot.sav");
        fs::create_dir_all(local_save_path.parent().unwrap()).unwrap();
        fs::write(&local_save_path, b"LOCAL_SAVE_INTACT").unwrap();

        let _ = cr_common::gdrive_rate_limit::record_rate_limit_hit(
            Some("rateLimitExceeded"),
            Some(40),
            "gui",
        );
        let details_paused =
            get_game_save_details_impl(app, acct, &steam_dir, &vault_dir, false, false);
        assert_eq!(details_paused.cloud_fetch_status, "rate_limited");
        assert!(
            details_paused
                .cloud_error
                .as_deref()
                .unwrap_or("")
                .contains("rate_limit_cooldown"),
            "expected rate_limit_cooldown diagnostic, got {:?}",
            details_paused.cloud_error
        );
        assert_eq!(
            details_paused.local_file_count, 1,
            "local files must remain intact while cloud is rate-limited"
        );

        // 4) skip_cloud_lookup = true returns "no_cloud_backup" immediately with 0 Drive calls even when not paused
        cr_common::gdrive_rate_limit::reset_rate_limit_state_for_tests();
        let details_skipped =
            get_game_save_details_impl(app, acct, &steam_dir, &vault_dir, false, true);
        assert_eq!(details_skipped.cloud_fetch_status, "no_cloud_backup");
        assert_eq!(details_skipped.local_file_count, 1);

        cr_common::gdrive_rate_limit::reset_rate_limit_state_for_tests();
        cr_common::gdrive_rate_limit::set_shared_state_path_override(None);
        let _ = fs::remove_dir_all(&root);
    }

    fn make_snap_folder(
        id: &str,
        name: &str,
        parents: &[&str],
        created_time: Option<&str>,
    ) -> DriveSnapshotItem {
        DriveSnapshotItem {
            id: id.to_string(),
            name: name.to_string(),
            mime_type: DRIVE_FOLDER_MIME.to_string(),
            parents: parents.iter().map(|p| (*p).to_string()).collect(),
            size: 0,
            md5_checksum: None,
            modified_time: created_time.map(|s| s.to_string()),
            created_time: created_time.map(|s| s.to_string()),
        }
    }

    fn make_snap_file(
        id: &str,
        name: &str,
        parents: &[&str],
        size: u64,
        md5: Option<&str>,
        modified_time: Option<&str>,
    ) -> DriveSnapshotItem {
        DriveSnapshotItem {
            id: id.to_string(),
            name: name.to_string(),
            mime_type: "application/octet-stream".to_string(),
            parents: parents.iter().map(|p| (*p).to_string()).collect(),
            size,
            md5_checksum: md5.map(|s| s.to_string()),
            modified_time: modified_time.map(|s| s.to_string()),
            created_time: modified_time.map(|s| s.to_string()),
        }
    }

    fn build_deep_457140_snapshot_items(
        parent_app_folder_id: &str,
        subfolder_count: usize,
        files_per_subfolder: usize,
    ) -> Vec<DriveSnapshotItem> {
        let mut out = Vec::new();
        // Root saves subfolder + 50 nested colony folders (each with 2+ saves = 100+ saves total)
        out.push(make_snap_folder(
            "f_oni_colonies",
            "cloud_save_files",
            &[parent_app_folder_id],
            Some("2026-01-01T00:00:00Z"),
        ));
        for i in 0..subfolder_count {
            let sub_id = format!("f_oni_sub_{:02}", i);
            let sub_name = format!("Colony_{:02}", i);
            let parent_id = if i % 5 == 0 {
                "f_oni_colonies".to_string()
            } else {
                // Nest 2 levels deep inside parent group (safe within depth 10)
                format!("f_oni_sub_{:02}", (i / 5) * 5)
            };
            out.push(make_snap_folder(
                &sub_id,
                &sub_name,
                &[&parent_id],
                Some("2026-01-02T00:00:00Z"),
            ));
            for j in 0..files_per_subfolder {
                let fid = format!("oni_file_{:02}_{:02}", i, j);
                let fname = format!("cycle_{:03}.sav", j + 1);
                out.push(make_snap_file(
                    &fid,
                    &fname,
                    &[&sub_id],
                    4096 + (i as u64 * 100) + j as u64,
                    None,
                    Some("2026-12-20T12:00:00Z"),
                ));
            }
        }
        out
    }

    // S-29 (D6): build_cloud_tree_from_snapshot handles deep 50-subfolder 457140 (100+ saves),
    // duplicate ChronoKeep roots merged by createdTime, legacy ChronoKeep/<app_id>, R02 Valve filter,
    // R04 AutoCloud %Token% preservation, ignored files, and parent cycles without infinite loop.
    #[test]
    fn test_s29_build_cloud_tree_from_snapshot_deep_duplicates_legacy_r02_r04_and_cycles() {
        let mut items: Vec<DriveSnapshotItem> = vec![
            // Duplicate ChronoKeep roots (root_ck_new listed BEFORE root_ck_old to prove createdTime sort)
            make_snap_folder(
                "root_ck_new",
                "ChronoKeep",
                &["drive_root_ext"],
                Some("2026-06-01T00:00:00Z"),
            ),
            make_snap_folder(
                "root_ck_old",
                "ChronoKeep",
                &["drive_root_ext"],
                Some("2025-01-01T00:00:00Z"),
            ),
            // Account 111 split across both roots
            make_snap_folder(
                "acct_111_old",
                "111",
                &["root_ck_old"],
                Some("2025-01-02T00:00:00Z"),
            ),
            make_snap_folder(
                "acct_111_new",
                "111",
                &["root_ck_new"],
                Some("2026-06-02T00:00:00Z"),
            ),
            // Second account 222
            make_snap_folder(
                "acct_222",
                "222",
                &["root_ck_old"],
                Some("2025-02-01T00:00:00Z"),
            ),
            // (a) Deep game 457140 without manifest.tsv under account 111
            make_snap_folder(
                "app_457140_old",
                "457140",
                &["acct_111_old"],
                Some("2025-03-01T00:00:00Z"),
            ),
            // Duplicate 457140 folder in newer root with an extra save + ignored files
            make_snap_folder(
                "app_457140_new",
                "457140",
                &["acct_111_new"],
                Some("2026-06-03T00:00:00Z"),
            ),
            make_snap_file(
                "oni_extra_save",
                "global_settings.sav",
                &["app_457140_new"],
                2048,
                None,
                Some("2026-12-25T10:00:00Z"),
            ),
            make_snap_file(
                "oni_ignored_stats",
                "stats.json",
                &["app_457140_old"],
                128,
                None,
                Some("2026-12-25T10:00:00Z"),
            ),
            make_snap_file(
                "oni_ignored_tmp",
                "partial.tmp",
                &["app_457140_old"],
                64,
                None,
                Some("2026-12-25T10:00:00Z"),
            ),
            // (b)+(e) Game 1245620 under account 222 with manifest.tsv and AutoCloud %WinMyDocuments% subfolder (R04)
            make_snap_folder(
                "app_1245620",
                "1245620",
                &["acct_222"],
                Some("2025-04-01T00:00:00Z"),
            ),
            make_snap_file(
                "m_1245620_old",
                "manifest.tsv",
                &["app_1245620"],
                300,
                Some("md5_old"),
                Some("2026-10-01T00:00:00Z"),
            ),
            make_snap_file(
                "m_1245620_new",
                "manifest.tsv",
                &["app_1245620"],
                320,
                Some("md5_new"),
                Some("2026-12-01T00:00:00Z"),
            ),
            make_snap_folder(
                "tok_docs",
                "%WinMyDocuments%",
                &["app_1245620"],
                Some("2025-04-02T00:00:00Z"),
            ),
            make_snap_folder(
                "tok_docs_game",
                "EldenRing",
                &["tok_docs"],
                Some("2025-04-03T00:00:00Z"),
            ),
            make_snap_file(
                "er_slot1",
                "ER0000.sl2",
                &["tok_docs_game"],
                65536,
                None,
                Some("2026-12-01T00:05:00Z"),
            ),
            // (c) Legacy layout: ChronoKeep/292030/manifest.tsv + save (mapped to active_local_account 111)
            make_snap_folder(
                "legacy_292030",
                "292030",
                &["root_ck_old"],
                Some("2024-01-01T00:00:00Z"),
            ),
            make_snap_file(
                "legacy_manifest",
                "manifest.tsv",
                &["legacy_292030"],
                250,
                Some("md5_legacy"),
                Some("2025-05-01T00:00:00Z"),
            ),
            make_snap_file(
                "legacy_save",
                "witcher3.sav",
                &["legacy_292030"],
                12345,
                None,
                Some("2025-05-01T00:01:00Z"),
            ),
            // (d) Valve system AppIDs that MUST be filtered out (R02)
            make_snap_folder("sys_0", "0", &["acct_111_old"], Some("2025-01-03T00:00:00Z")),
            make_snap_folder("sys_7", "7", &["acct_111_old"], Some("2025-01-03T00:00:00Z")),
            make_snap_folder("sys_760", "760", &["acct_111_old"], Some("2025-01-03T00:00:00Z")),
            make_snap_folder(
                "sys_241100",
                "241100",
                &["acct_111_old"],
                Some("2025-01-03T00:00:00Z"),
            ),
            make_snap_folder(
                "sys_241300",
                "241300",
                &["acct_111_old"],
                Some("2025-01-03T00:00:00Z"),
            ),
            // (f) Cycle in parents inside app_457140_old: cyc_a <-> cyc_b
            make_snap_folder(
                "cyc_a",
                "CycleA",
                &["app_457140_old", "cyc_b"],
                Some("2026-01-05T00:00:00Z"),
            ),
            make_snap_folder(
                "cyc_b",
                "CycleB",
                &["cyc_a"],
                Some("2026-01-06T00:00:00Z"),
            ),
            make_snap_file(
                "cyc_file",
                "safe_in_cycle.sav",
                &["cyc_b"],
                512,
                None,
                Some("2026-01-07T00:00:00Z"),
            ),
        ];

        // Add 50 nested subfolders * 2 files = 100 saves under app_457140_old
        items.extend(build_deep_457140_snapshot_items("app_457140_old", 50, 2));

        let tree = build_cloud_tree_from_snapshot(&items, 111);
        assert_eq!(tree.accounts_found, vec![111, 222]);
        assert_eq!(tree.apps.len(), 3, "expected 457140, 292030 (legacy) and 1245620");

        // R02: No Valve system AppIDs anywhere
        for app in &tree.apps {
            assert!(!is_system_app_id(app.app_id));
        }

        // Verify 457140 merged oldest folder_id, 102 files (100 nested + 1 extra in dup + 1 in cycle), no manifest, no ignored files
        let oni = tree
            .apps
            .iter()
            .find(|a| a.account_id == 111 && a.app_id == 457140)
            .expect("457140 must be reconstructed");
        assert_eq!(oni.folder_id, "app_457140_old");
        assert!(!oni.has_manifest);
        assert!(oni.manifest_file_id.is_none());
        assert_eq!(oni.remote_files.len(), 102);
        assert!(!oni.remote_files.iter().any(|f| f.rel_path.contains("stats.json")));
        assert!(!oni.remote_files.iter().any(|f| f.rel_path.ends_with(".tmp")));
        assert!(oni
            .remote_files
            .iter()
            .any(|f| f.rel_path == "global_settings.sav"));
        assert!(oni
            .remote_files
            .iter()
            .any(|f| f.rel_path.ends_with("safe_in_cycle.sav")));

        // Verify 1245620 picked newest manifest.tsv and preserved AutoCloud %WinMyDocuments% without token duplication (R04)
        let er = tree
            .apps
            .iter()
            .find(|a| a.account_id == 222 && a.app_id == 1245620)
            .expect("1245620 must be reconstructed");
        assert!(er.has_manifest);
        assert_eq!(er.manifest_file_id.as_deref(), Some("m_1245620_new"));
        assert_eq!(er.manifest_md5.as_deref(), Some("md5_new"));
        assert_eq!(er.remote_files.len(), 1);
        assert_eq!(er.remote_files[0].root_token, "%WinMyDocuments%");
        assert_eq!(er.remote_files[0].rel_path, "EldenRing/ER0000.sl2");
        assert!(!er.remote_files[0].rel_path.contains("%WinMyDocuments%"));

        // Verify legacy ChronoKeep/292030 mapped to active_local_account 111
        let w3 = tree
            .apps
            .iter()
            .find(|a| a.account_id == 111 && a.app_id == 292030)
            .expect("legacy 292030 must be mapped to active_local_account");
        assert_eq!(w3.folder_id, "legacy_292030");
        assert!(w3.has_manifest);
        assert_eq!(w3.manifest_md5.as_deref(), Some("md5_legacy"));
        assert_eq!(w3.remote_files.len(), 1);
        assert_eq!(w3.remote_files[0].rel_path, "witcher3.sav");
    }

    // S-30 (D6): discover_cloud_game_folders_with_snapshot resolves deep 457140 (50 subfolders, no manifest)
    // + normal game with manifest.tsv in EXACTLY 1 snapshot call, returns ready_count=2, pending_count=0,
    // persists details_loaded=true, and preserves cached change_number when manifest_md5 is unchanged.
    #[test]
    fn test_s30_discover_cloud_game_folders_with_snapshot_single_call_ready_and_md5_preservation() {
        let _rl_lock = cr_common::gdrive_rate_limit::RATE_LIMIT_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = make_temp_test_dir("d6_s30");
        let steam_dir = dir.join("steam");
        fs::create_dir_all(&steam_dir).unwrap();
        let cache_path = dir.join("cloud_catalog_cache.json");
        let rl_path = dir.join("gdrive_rate_limit.json");
        cr_common::gdrive_rate_limit::set_shared_state_path_override(Some(rl_path));
        cr_common::gdrive_rate_limit::reset_rate_limit_state_for_tests();
        clear_cloud_discovery_cache();

        let fp = "s30_fp_1234567890";
        let acct = 182447275u32;

        // Pre-seed disk cache for game 1245620 with change_number = 9 and manifest_md5 = "md5_er_v9"
        let preseeded = PersistedCloudCatalogCache {
            schema_version: CLOUD_CATALOG_CACHE_SCHEMA_VERSION,
            account_fingerprint: fp.to_string(),
            updated_at_ts: 1_766_000_000,
            active_local_account: acct,
            accounts_found: vec![acct],
            multiple_accounts: false,
            items: vec![PersistedCloudCatalogItem {
                account_id: acct,
                app_id: 1245620,
                folder_id: "f_1245620".to_string(),
                details_loaded: true,
                change_number: 9,
                has_manifest: true,
                manifest_md5: Some("md5_er_v9".to_string()),
                last_sync_ts: Some(1_766_000_000),
                files: vec![CloudSaveFileDto {
                    filename: "slot1.sl2".to_string(),
                    root_token: String::new(),
                    size: 1024,
                    size_formatted: format_size(1024),
                    timestamp: Some(1_766_000_000),
                    sha1_hex: Some("deadbeef00112233".to_string()),
                }],
                inspected_at_ts: Some(1_766_000_000),
                has_stats: false,
                stats_file_id: None,
                stats_md5: None,
                stats_modified_ts: None,
                stats_meta_checked: false,
            }],
        };
        save_persisted_cloud_cache_to_path(&cache_path, &preseeded);

        let mut snapshot_items = vec![
            make_snap_folder("root_ck", "ChronoKeep", &[], Some("2025-01-01T00:00:00Z")),
            make_snap_folder("f_acct", &acct.to_string(), &["root_ck"], Some("2025-01-02T00:00:00Z")),
            make_snap_folder("f_457140", "457140", &["f_acct"], Some("2025-02-01T00:00:00Z")),
            make_snap_folder("f_1245620", "1245620", &["f_acct"], Some("2025-02-02T00:00:00Z")),
            make_snap_file(
                "m_1245620",
                "manifest.tsv",
                &["f_1245620"],
                256,
                Some("md5_er_v9"),
                Some("2026-12-20T12:00:00Z"),
            ),
            make_snap_file(
                "f_er_slot1",
                "slot1.sl2",
                &["f_1245620"],
                1024,
                None,
                Some("2026-12-20T12:00:00Z"),
            ),
        ];
        snapshot_items.extend(build_deep_457140_snapshot_items("f_457140", 50, 2));

        let mut snapshot_calls = 0usize;
        let res = discover_cloud_game_folders_with_snapshot(
            &steam_dir,
            &cache_path,
            Some(fp),
            acct,
            true,
            false,
            || {
                snapshot_calls += 1;
                DriveListStatus::Ok(snapshot_items.clone())
            },
        );

        assert_eq!(snapshot_calls, 1, "must perform exactly 1 snapshot call");
        assert_eq!(res.status, "found");
        assert_eq!(res.games_count, 2);
        assert_eq!(res.ready_count, 2);
        assert_eq!(res.pending_count, 0);
        assert!(res.games.iter().all(|g| g.details_state == "ready"));

        let g_oni = res.games.iter().find(|g| g.app_id == 457140).unwrap();
        assert_eq!(g_oni.file_count, 100);
        assert!(!g_oni.has_manifest);

        let g_er = res.games.iter().find(|g| g.app_id == 1245620).unwrap();
        assert_eq!(g_er.file_count, 1);
        assert!(g_er.has_manifest);
        assert_eq!(
            g_er.change_number, 9,
            "change_number must be preserved when manifest_md5 is unchanged"
        );

        // Verify disk persistence has details_loaded: true and preserved sha1_hex
        let persisted = load_persisted_cloud_cache_from_path(&cache_path, fp)
            .expect("persisted cache must exist");
        assert_eq!(persisted.items.len(), 2);
        assert!(persisted.items.iter().all(|it| it.details_loaded));
        let persisted_er = persisted.items.iter().find(|it| it.app_id == 1245620).unwrap();
        assert_eq!(persisted_er.change_number, 9);
        assert_eq!(
            persisted_er.files[0].sha1_hex.as_deref(),
            Some("deadbeef00112233")
        );

        clear_cloud_discovery_cache();
        cr_common::gdrive_rate_limit::reset_rate_limit_state_for_tests();
        cr_common::gdrive_rate_limit::set_shared_state_path_override(None);
        let _ = fs::remove_dir_all(&dir);
    }

    // S-31 (D6): inspect_cloud_game_item_with_snapshot resolves legacy pending (details_loaded: false)
    // 457140 (50 subfolders) in 1 single snapshot call, updates disk cache to details_loaded: true,
    // and a 2nd subsequent call within TTL returns in 0 calls.
    #[test]
    fn test_s31_inspect_cloud_game_item_with_snapshot_resolves_legacy_pending_in_one_call_and_caches() {
        let _rl_lock = cr_common::gdrive_rate_limit::RATE_LIMIT_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = make_temp_test_dir("d6_s31");
        let cache_path = dir.join("cloud_catalog_cache.json");
        let rl_path = dir.join("gdrive_rate_limit.json");
        cr_common::gdrive_rate_limit::set_shared_state_path_override(Some(rl_path));
        cr_common::gdrive_rate_limit::reset_rate_limit_state_for_tests();
        clear_cloud_discovery_cache();

        let fp = "s31_fp_abcdef0123";
        let acct = 182447275u32;

        // Seed old cloud_catalog_cache.json where 457140 is stuck at details_loaded: false
        let old_cache = PersistedCloudCatalogCache {
            schema_version: CLOUD_CATALOG_CACHE_SCHEMA_VERSION,
            account_fingerprint: fp.to_string(),
            updated_at_ts: 1_766_000_000,
            active_local_account: acct,
            accounts_found: vec![acct],
            multiple_accounts: false,
            items: vec![PersistedCloudCatalogItem {
                account_id: acct,
                app_id: 457140,
                folder_id: "f_457140".to_string(),
                details_loaded: false,
                change_number: 0,
                has_manifest: false,
                manifest_md5: None,
                last_sync_ts: None,
                files: Vec::new(),
                inspected_at_ts: None,
                has_stats: false,
                stats_file_id: None,
                stats_md5: None,
                stats_modified_ts: None,
                stats_meta_checked: false,
            }],
        };
        save_persisted_cloud_cache_to_path(&cache_path, &old_cache);

        let mut snapshot_items = vec![
            make_snap_folder("root_ck", "ChronoKeep", &[], Some("2025-01-01T00:00:00Z")),
            make_snap_folder("f_acct", &acct.to_string(), &["root_ck"], Some("2025-01-02T00:00:00Z")),
            make_snap_folder("f_457140", "457140", &["f_acct"], Some("2025-02-01T00:00:00Z")),
        ];
        snapshot_items.extend(build_deep_457140_snapshot_items("f_457140", 50, 2));

        let mut snapshot_calls = 0usize;
        let first = inspect_cloud_game_item_with_snapshot(
            457140,
            acct,
            acct,
            Some("f_457140".to_string()),
            &cache_path,
            Some(fp),
            false,
            || {
                snapshot_calls += 1;
                DriveListStatus::Ok(snapshot_items.clone())
            },
        );

        assert_eq!(snapshot_calls, 1, "must resolve 50 subfolders in 1 single snapshot call");
        assert_eq!(first.status, "ready");
        assert_eq!(first.file_count, 100);
        assert_eq!(first.files.len(), 100);
        assert!(!first.rate_limited);

        // Disk cache must now be updated to details_loaded: true
        let persisted = load_persisted_cloud_cache_from_path(&cache_path, fp)
            .expect("updated cache must be persisted");
        let item_457140 = persisted
            .items
            .iter()
            .find(|it| it.app_id == 457140)
            .expect("457140 must remain in disk cache");
        assert!(item_457140.details_loaded);
        assert_eq!(item_457140.files.len(), 100);

        // 2nd subsequent call within TTL must hit cache with 0 snapshot calls
        let second = inspect_cloud_game_item_with_snapshot(
            457140,
            acct,
            acct,
            Some("f_457140".to_string()),
            &cache_path,
            Some(fp),
            false,
            || {
                snapshot_calls += 1;
                DriveListStatus::Ok(snapshot_items.clone())
            },
        );
        assert_eq!(snapshot_calls, 1, "2nd call within TTL must make 0 HTTP calls");
        assert_eq!(second.status, "ready");
        assert_eq!(second.file_count, 100);

        clear_cloud_discovery_cache();
        cr_common::gdrive_rate_limit::reset_rate_limit_state_for_tests();
        cr_common::gdrive_rate_limit::set_shared_state_path_override(None);
        let _ = fs::remove_dir_all(&dir);
    }

    // S-01 (N9): Snapshot D6 captures stats.json metadata with 0 extra calls, excludes stats.json
    // from remote_files, filters Valve system AppID 760, and legacy schema_version=1 cache
    // deserializes safely with has_stats=false and stats_meta_checked=false.
    #[test]
    fn test_n9_snapshot_captures_stats_json_metadata_with_zero_extra_calls_and_excludes_from_saves() {
        let _rl_lock = cr_common::gdrive_rate_limit::RATE_LIMIT_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = make_temp_test_dir("n9_s01");
        let steam_dir = dir.join("Steam");
        let _ = fs::create_dir_all(&steam_dir);
        let cache_path = dir.join("cloud_catalog_cache.json");
        let rl_path = dir.join("gdrive_rate_limit.json");
        cr_common::gdrive_rate_limit::set_shared_state_path_override(Some(rl_path));
        cr_common::gdrive_rate_limit::reset_rate_limit_state_for_tests();
        clear_cloud_discovery_cache();

        let fp = "n9_s01_fp_123456";
        let acct = 182447275u32;

        // 1) Legacy schema_version = 1 cache without N9 stats fields must deserialize cleanly
        let legacy_json = serde_json::json!({
            "schema_version": 1,
            "account_fingerprint": fp,
            "updated_at_ts": 1766000000u64,
            "active_local_account": acct,
            "accounts_found": [acct],
            "multiple_accounts": false,
            "items": [
                {
                    "account_id": acct,
                    "app_id": 1245620,
                    "folder_id": "f_1245620",
                    "details_loaded": true,
                    "change_number": 5,
                    "has_manifest": true,
                    "manifest_md5": "md5_old",
                    "last_sync_ts": 1766000000u64,
                    "files": [],
                    "inspected_at_ts": 1766000000u64
                }
            ]
        });
        fs::write(&cache_path, serde_json::to_string_pretty(&legacy_json).unwrap()).unwrap();
        let legacy_desc = lookup_cloud_stats_descriptor_at_path(&cache_path, fp, acct, 1245620)
            .expect("legacy cache must deserialize");
        assert!(!legacy_desc.has_stats);
        assert!(!legacy_desc.stats_meta_checked);
        assert!(legacy_desc.stats_file_id.is_none());
        assert!(legacy_desc.stats_md5.is_none());

        // 2) Snapshot D6 with:
        //    - Game 1 (1245620): manifest.tsv + stats.json (two versions -> newest wins) + save
        //    - Game 2 (413150): manifest.tsv + save ONLY (no stats.json)
        //    - System AppID 760: must be completely excluded
        let snapshot_items = vec![
            make_snap_folder("root_ck", "ChronoKeep", &[], Some("2025-01-01T00:00:00Z")),
            make_snap_folder("f_acct", &acct.to_string(), &["root_ck"], Some("2025-01-02T00:00:00Z")),
            make_snap_folder("f_1245620", "1245620", &["f_acct"], Some("2025-02-01T00:00:00Z")),
            make_snap_folder("f_413150", "413150", &["f_acct"], Some("2025-02-02T00:00:00Z")),
            make_snap_folder("f_760", "760", &["f_acct"], Some("2025-02-03T00:00:00Z")),
            make_snap_file("m_1245620", "manifest.tsv", &["f_1245620"], 128, Some("md5_m1"), Some("2026-12-20T12:00:00Z")),
            make_snap_file("st_1245620_old", "stats.json", &["f_1245620"], 2048, Some("md5_stats_old"), Some("2026-12-19T12:00:00Z")),
            make_snap_file("st_1245620_new", "stats.json", &["f_1245620"], 4096, Some("md5_stats_new"), Some("2026-12-21T12:00:00Z")),
            make_snap_file("save_1245620", "ER0000.sl2", &["f_1245620"], 8192, None, Some("2026-12-21T11:00:00Z")),
            make_snap_file("m_413150", "manifest.tsv", &["f_413150"], 100, Some("md5_m2"), Some("2026-12-20T12:00:00Z")),
            make_snap_file("save_413150", "Farm_12345", &["f_413150"], 4096, None, Some("2026-12-20T12:00:00Z")),
            make_snap_file("st_760", "stats.json", &["f_760"], 512, Some("md5_760"), Some("2026-12-20T12:00:00Z")),
        ];

        let mut snapshot_calls = 0usize;
        let res = discover_cloud_game_folders_with_snapshot(
            &steam_dir,
            &cache_path,
            Some(fp),
            acct,
            true,
            false,
            || {
                snapshot_calls += 1;
                DriveListStatus::Ok(snapshot_items.clone())
            },
        );

        assert_eq!(snapshot_calls, 1, "must perform exactly 1 snapshot call (0 extra calls)");
        assert_eq!(res.games_count, 2, "system AppID 760 must be excluded");
        assert!(res.games.iter().all(|g| g.app_id != 760));

        let g1 = res.games.iter().find(|g| g.app_id == 1245620).expect("1245620 present");
        assert!(g1.has_stats, "DTO must propagate has_stats = true");
        assert_eq!(g1.file_count, 1, "stats.json must NOT be counted in save files");

        let g2 = res.games.iter().find(|g| g.app_id == 413150).expect("413150 present");
        assert!(!g2.has_stats, "DTO must propagate has_stats = false");
        assert_eq!(g2.file_count, 1);

        let desc1 = lookup_cloud_stats_descriptor_at_path(&cache_path, fp, acct, 1245620)
            .expect("descriptor for 1245620");
        assert!(desc1.has_stats);
        assert!(desc1.stats_meta_checked);
        assert_eq!(desc1.stats_file_id.as_deref(), Some("st_1245620_new"));
        assert_eq!(desc1.stats_md5.as_deref(), Some("md5_stats_new"));
        assert!(desc1.stats_modified_ts.is_some());

        let desc2 = lookup_cloud_stats_descriptor_at_path(&cache_path, fp, acct, 413150)
            .expect("descriptor for 413150");
        assert!(!desc2.has_stats);
        assert!(desc2.stats_meta_checked);
        assert!(desc2.stats_file_id.is_none());

        assert!(
            lookup_cloud_stats_descriptor_at_path(&cache_path, fp, acct, 760).is_none(),
            "system AppID 760 must return None"
        );

        let persisted = load_persisted_cloud_cache_from_path(&cache_path, fp)
            .expect("persisted cache");
        let item1 = persisted.items.iter().find(|it| it.app_id == 1245620).unwrap();
        assert!(
            item1.files.iter().all(|f| !f.filename.eq_ignore_ascii_case("stats.json")),
            "stats.json must remain excluded from remote_files"
        );

        clear_cloud_discovery_cache();
        cr_common::gdrive_rate_limit::reset_rate_limit_state_for_tests();
        cr_common::gdrive_rate_limit::set_shared_state_path_override(None);
        let _ = fs::remove_dir_all(&dir);
    }
}
