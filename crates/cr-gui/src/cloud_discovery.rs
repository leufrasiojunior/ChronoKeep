//! Async Google Drive cloud game & save discovery, detailed cloud-vs-local save inspection,
//! and atomic on-demand restore to the Local Vault.

use crate::commands::{
    get_steam_library_folders, is_system_app_id, load_app_names_cache, load_preferred_steam_dir,
    read_game_name_from_manifest, resolve_target_steam_account,
};
use crate::games_catalog::is_placeholder_app_name;
use cr_common::config::detect_default_vault_dir;
use cr_common::fs_utils::{collect_files_recursive, format_size};
use cr_common::gdrive::{
    clear_folder_cache, download_drive_file, find_drive_folder_status, get_access_token_checked,
    list_drive_files_status, parse_rfc3339_to_unix_secs, DriveFileItem, DriveListStatus,
    DriveTokenStatus,
};
use cr_common::manifest::{parse_manifest, serialize_manifest, ManifestData, ManifestFileRecord};
use cr_proto::cloud_messages::{sanitize_rel_path, split_root_token};
use cr_proto::sha1::{sha1_digest, to_hex};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MAX_CLOUD_DISCOVERY_WORKERS: usize = 4;
const MAX_CLOUD_RECURSION_DEPTH: usize = 10;
const CLOUD_CACHE_TTL_SECS: u64 = 300;
const CLOUD_DISCOVERY_RESULT_TTL_SECS: u64 = 45;
const DRIVE_FOLDER_MIME: &str = "application/vnd.google-apps.folder";

#[derive(Clone, Debug)]
struct CachedCloudDiscoveryResult {
    key: (String, String, Option<u32>, bool),
    result: CloudDiscoveryResultDto,
    cached_at: Instant,
}

static ACTIVE_CLOUD_DOWNLOADS: Mutex<Option<HashSet<(u32, u32)>>> = Mutex::new(None);
static CLOUD_DISCOVERY_CACHE: Mutex<Option<HashMap<(u32, u32), CachedCloudApp>>> = Mutex::new(None);
static CLOUD_DISCOVERY_RESULT_CACHE: Mutex<Option<CachedCloudDiscoveryResult>> = Mutex::new(None);

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CloudSaveFileDto {
    pub filename: String,
    pub root_token: String,
    pub size: u64,
    pub size_formatted: String,
    pub timestamp: Option<u64>,
    pub sha1_hex: Option<String>,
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
struct CachedCloudApp {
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

#[derive(Clone, Debug)]
pub(crate) struct RemoteDriveFile {
    pub file_id: String,
    pub rel_path: String,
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
        .map(|rf| ReconciledDownloadItem {
            remote_file: rf.clone(),
            manifest_rel_path: rf.rel_path.clone(),
            root_token: cloud_manifest.default_root_token.clone(),
            expected_sha1: None,
            timestamp: rf.timestamp.unwrap_or(0),
            platforms_to_sync: 0xFFFF_FFFF,
        })
        .collect();
    items.sort_by(|a, b| a.manifest_rel_path.cmp(&b.manifest_rel_path));
    Ok(items)
}

fn collect_drive_files_recursive_from_items(
    token: &str,
    items: Vec<DriveFileItem>,
    prefix: &str,
    depth: usize,
    out: &mut Vec<RemoteDriveFile>,
) -> DriveListStatus<()> {
    if depth > MAX_CLOUD_RECURSION_DEPTH {
        return DriveListStatus::Ok(());
    }
    for item in items {
        if item.mime_type == DRIVE_FOLDER_MIME {
            if is_token_folder_name(&item.name) {
                continue;
            }
            let next_prefix = if prefix.is_empty() {
                item.name.clone()
            } else {
                format!("{}/{}", prefix, item.name)
            };
            match list_drive_files_status(token, &item.id) {
                DriveListStatus::Ok(children) => {
                    match collect_drive_files_recursive_from_items(
                        token,
                        children,
                        &next_prefix,
                        depth + 1,
                        out,
                    ) {
                        DriveListStatus::Ok(()) => {}
                        other => return other,
                    }
                }
                DriveListStatus::AuthExpired => return DriveListStatus::AuthExpired,
                DriveListStatus::Error => return DriveListStatus::Error,
            }
        } else {
            let raw_rel = if prefix.is_empty() {
                item.name.clone()
            } else {
                format!("{}/{}", prefix, item.name)
            };
            let (_, clean) = split_root_token(&raw_rel);
            let rel = sanitize_rel_path(&clean);
            if is_ignored_save_rel_path(&rel) {
                continue;
            }
            let ts = item
                .modified_time
                .as_deref()
                .and_then(parse_rfc3339_to_unix_secs);
            out.push(RemoteDriveFile {
                file_id: item.id,
                rel_path: rel,
                size: item.size,
                timestamp: ts,
            });
        }
    }
    DriveListStatus::Ok(())
}

fn inspect_cloud_app_folder(
    token: &str,
    account_id: u32,
    app_id: u32,
    app_folder_id: &str,
) -> DriveListStatus<CachedCloudApp> {
    let root_items = match list_drive_files_status(token, app_folder_id) {
        DriveListStatus::Ok(items) => items,
        DriveListStatus::AuthExpired => return DriveListStatus::AuthExpired,
        DriveListStatus::Error => return DriveListStatus::Error,
    };

    let manifest_item = root_items
        .iter()
        .find(|it| it.mime_type != DRIVE_FOLDER_MIME && it.name.eq_ignore_ascii_case("manifest.tsv"))
        .cloned();

    if let Some(ref m_item) = manifest_item {
        if let Some(bytes) = download_drive_file(token, &m_item.id) {
            if let Ok(text) = String::from_utf8(bytes) {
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
        }
    }

    // Legacy cloud folder without manifest.tsv: traverse recursively (bounded depth 10)
    let mut remote_files: Vec<RemoteDriveFile> = Vec::new();
    match collect_drive_files_recursive_from_items(token, root_items, "", 0, &mut remote_files) {
        DriveListStatus::Ok(()) => {}
        DriveListStatus::AuthExpired => return DriveListStatus::AuthExpired,
        DriveListStatus::Error => return DriveListStatus::Error,
    }

    let mut max_ts: Option<u64> = None;
    let mut files: Vec<CloudSaveFileDto> = Vec::with_capacity(remote_files.len());
    for rf in remote_files {
        if let Some(t) = rf.timestamp {
            max_ts = Some(max_ts.map_or(t, |cur| cur.max(t)));
        }
        files.push(CloudSaveFileDto {
            filename: rf.rel_path,
            root_token: String::new(),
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
    let mut names = HashMap::new();
    for lib in get_steam_library_folders(steam_path) {
        let steamapps = lib.join("steamapps");
        if let Ok(entries) = fs::read_dir(&steamapps) {
            for entry in entries.flatten() {
                let fname = entry.file_name();
                let s = fname.to_string_lossy();
                if let Some(id_str) = s
                    .strip_prefix("appmanifest_")
                    .and_then(|v| v.strip_suffix(".acf"))
                {
                    if let Ok(app_id) = id_str.parse::<u32>() {
                        if !is_system_app_id(app_id) && !names.contains_key(&app_id) {
                            if let Some(game_name) = read_game_name_from_manifest(&entry.path()) {
                                if !is_placeholder_app_name(app_id, &game_name) {
                                    names.insert(app_id, game_name);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    names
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

    if force_refresh {
        clear_folder_cache();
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
    let token = match get_access_token_checked(token_path) {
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

    let root_folder_id = match find_drive_folder_status(&token, "ChronoKeep", None) {
        DriveListStatus::Ok(Some(id)) => id,
        DriveListStatus::Ok(None) => {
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
        DriveListStatus::Error => {
            return empty_discovery_result(
                "error",
                "none",
                active_local_account,
                if is_pt {
                    "Falha ao consultar a pasta do ChronoKeep no Google Drive. Tente novamente.".to_string()
                } else {
                    "Failed to query the ChronoKeep folder on Google Drive. Please try again.".to_string()
                },
                Some("drive_root_lookup_error".to_string()),
            );
        }
    };

    let root_children = match list_drive_files_status(&token, &root_folder_id) {
        DriveListStatus::Ok(items) => items,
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
        DriveListStatus::Error => {
            return empty_discovery_result(
                "error",
                "none",
                active_local_account,
                if is_pt {
                    "Falha ao listar contas de backup no Google Drive. Tente novamente.".to_string()
                } else {
                    "Failed to list backup accounts on Google Drive. Please try again.".to_string()
                },
                Some("drive_accounts_list_error".to_string()),
            );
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

    // Check active local account first (AC-05) before scanning all accounts (AC-06)
    let mut app_folders_by_account: HashMap<u32, Vec<(u32, String)>> = HashMap::new();
    let mut account_apps_pairs: Vec<(u32, Vec<u32>)> = Vec::new();
    let mut active_account_resolved_directly = false;

    if active_local_account > 0 {
        if let Some((_, active_folder_id)) = account_folders
            .iter()
            .find(|(aid, _)| *aid == active_local_account)
        {
            match list_drive_files_status(&token, active_folder_id) {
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
                        active_account_resolved_directly = true;
                    }
                }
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
                DriveListStatus::Error => {
                    return empty_discovery_result(
                        "error",
                        "none",
                        active_local_account,
                        if is_pt {
                            "Erro ao consultar os backups da sua conta Steam no Google Drive. Tente novamente.".to_string()
                        } else {
                            "Error querying your Steam account backups on Google Drive. Please try again.".to_string()
                        },
                        Some("drive_active_account_list_error".to_string()),
                    );
                }
            }
        }
    }

    if !active_account_resolved_directly {
        let mut any_list_error = false;
        for (acct_id, acct_folder_id) in &account_folders {
            if *acct_id == active_local_account && active_local_account > 0 {
                // Already listed above and had 0 valid apps
                account_apps_pairs.push((*acct_id, Vec::new()));
                continue;
            }
            match list_drive_files_status(&token, acct_folder_id) {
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
                    app_folders_by_account.insert(*acct_id, apps);
                    account_apps_pairs.push((*acct_id, ids));
                }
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
                DriveListStatus::Error => {
                    any_list_error = true;
                }
            }
        }

        if any_list_error && app_folders_by_account.values().all(|v| v.is_empty()) {
            return empty_discovery_result(
                "error",
                "none",
                active_local_account,
                if is_pt {
                    "Erro ao consultar os jogos salvos no Google Drive. Tente novamente.".to_string()
                } else {
                    "Error querying saved games on Google Drive. Please try again.".to_string()
                },
                Some("drive_apps_list_error".to_string()),
            );
        }
    }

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

    let mut jobs: Vec<(u32, u32, String)> = Vec::new();
    for &acct_id in &selected_accounts {
        if let Some(apps) = app_folders_by_account.get(&acct_id) {
            for (app_id, folder_id) in apps {
                if !is_system_app_id(*app_id) {
                    jobs.push((acct_id, *app_id, folder_id.clone()));
                }
            }
        }
    }

    if jobs.is_empty() {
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

    // Parallel inspection bounded to MAX_CLOUD_DISCOVERY_WORKERS (4)
    let next_idx = AtomicUsize::new(0);
    let auth_expired_flag = AtomicBool::new(false);
    let inspected_results: Mutex<Vec<CachedCloudApp>> = Mutex::new(Vec::with_capacity(jobs.len()));
    let worker_count = jobs.len().min(MAX_CLOUD_DISCOVERY_WORKERS);

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let jobs_ref = &jobs;
            let token_ref = token.as_str();
            let next_ref = &next_idx;
            let auth_flag_ref = &auth_expired_flag;
            let out_ref = &inspected_results;

            scope.spawn(move || loop {
                if auth_flag_ref.load(Ordering::Relaxed) {
                    break;
                }
                let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                if idx >= jobs_ref.len() {
                    break;
                }
                let (acct_id, app_id, ref folder_id) = jobs_ref[idx];
                match inspect_cloud_app_folder(token_ref, acct_id, app_id, folder_id) {
                    DriveListStatus::Ok(app) => {
                        if let Ok(mut guard) = out_ref.lock() {
                            guard.push(app);
                        }
                    }
                    DriveListStatus::AuthExpired => {
                        auth_flag_ref.store(true, Ordering::Relaxed);
                        break;
                    }
                    DriveListStatus::Error => {}
                }
            });
        }
    });

    if auth_expired_flag.load(Ordering::Relaxed) {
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

    let inspected = inspected_results.into_inner().unwrap_or_default();
    let acf_names = build_local_acf_names_map(steam_path);
    let cached_names = load_app_names_cache();

    let mut games: Vec<CloudDiscoveredGameDto> = Vec::with_capacity(inspected.len());
    let mut total_saves: usize = 0;
    let mut total_bytes: u64 = 0;
    let mut accounts_with_games: Vec<u32> = Vec::new();

    for app in inspected {
        let file_count = app.files.len();
        let app_bytes: u64 = app.files.iter().map(|f| f.size).sum();
        total_saves = total_saves.saturating_add(file_count);
        total_bytes = total_bytes.saturating_add(app_bytes);

        if !accounts_with_games.contains(&app.account_id) {
            accounts_with_games.push(app.account_id);
        }

        let resolved_name = acf_names
            .get(&app.app_id)
            .cloned()
            .or_else(|| {
                cached_names
                    .get(&app.app_id)
                    .filter(|n| !is_placeholder_app_name(app.app_id, n))
                    .cloned()
            })
            .unwrap_or_else(|| format!("AppID {}", app.app_id));
        let name_resolved = !is_placeholder_app_name(app.app_id, &resolved_name);

        let dto = CloudDiscoveredGameDto {
            account_id: app.account_id,
            app_id: app.app_id,
            name: resolved_name,
            name_resolved,
            file_count,
            total_bytes: app_bytes,
            total_size_formatted: format_size(app_bytes),
            last_sync_ts: app.last_sync_ts,
            change_number: app.change_number,
            has_manifest: app.has_manifest,
            cover_url: format!(
                "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/library_600x900.jpg",
                app.app_id
            ),
            hero_url: format!(
                "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/library_hero.jpg",
                app.app_id
            ),
            header_url: format!(
                "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/header.jpg",
                app.app_id
            ),
        };

        cache_put_cloud_app(app);
        games.push(dto);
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

    // Fast path from discovery cache when not forcing refresh
    if !force_refresh {
        if let Some(cached) = cache_get_cloud_app(effective_account, app_id) {
            return make_dto(
                "ready",
                None,
                cached.change_number,
                cached.last_sync_ts,
                cached.files,
            );
        }
    }

    let Some(token_path) = crate::orphans::find_or_create_gdrive_token_file(steam_path) else {
        return make_dto("not_connected", None, 0, None, Vec::new());
    };

    let token = match get_access_token_checked(&token_path) {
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

    if force_refresh {
        clear_folder_cache();
    }

    let root_id = match find_drive_folder_status(&token, "ChronoKeep", None) {
        DriveListStatus::Ok(Some(id)) => id,
        DriveListStatus::Ok(None) => return make_dto("no_cloud_backup", None, 0, None, Vec::new()),
        DriveListStatus::AuthExpired => {
            return make_dto(
                "auth_expired",
                Some("auth_expired".to_string()),
                0,
                None,
                Vec::new(),
            );
        }
        DriveListStatus::Error => {
            return make_dto(
                "error",
                Some("drive_lookup_error".to_string()),
                0,
                None,
                Vec::new(),
            );
        }
    };

    let acct_id_str = effective_account.to_string();
    let acct_folder_id = match find_drive_folder_status(&token, &acct_id_str, Some(&root_id)) {
        DriveListStatus::Ok(Some(id)) => id,
        DriveListStatus::Ok(None) => return make_dto("no_cloud_backup", None, 0, None, Vec::new()),
        DriveListStatus::AuthExpired => {
            return make_dto(
                "auth_expired",
                Some("auth_expired".to_string()),
                0,
                None,
                Vec::new(),
            );
        }
        DriveListStatus::Error => {
            return make_dto(
                "error",
                Some("drive_lookup_error".to_string()),
                0,
                None,
                Vec::new(),
            );
        }
    };

    let app_id_str = app_id.to_string();
    let app_folder_id = match find_drive_folder_status(&token, &app_id_str, Some(&acct_folder_id)) {
        DriveListStatus::Ok(Some(id)) => id,
        DriveListStatus::Ok(None) => return make_dto("no_cloud_backup", None, 0, None, Vec::new()),
        DriveListStatus::AuthExpired => {
            return make_dto(
                "auth_expired",
                Some("auth_expired".to_string()),
                0,
                None,
                Vec::new(),
            );
        }
        DriveListStatus::Error => {
            return make_dto(
                "error",
                Some("drive_lookup_error".to_string()),
                0,
                None,
                Vec::new(),
            );
        }
    };

    match inspect_cloud_app_folder(&token, effective_account, app_id, &app_folder_id) {
        DriveListStatus::Ok(app) => {
            let cn = app.change_number;
            let ts = app.last_sync_ts;
            let files = app.files.clone();
            cache_put_cloud_app(app);
            make_dto("ready", None, cn, ts, files)
        }
        DriveListStatus::AuthExpired => make_dto(
            "auth_expired",
            Some("auth_expired".to_string()),
            0,
            None,
            Vec::new(),
        ),
        DriveListStatus::Error => make_dto(
            "error",
            Some("drive_inspect_error".to_string()),
            0,
            None,
            Vec::new(),
        ),
    }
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

    let root_id = match find_drive_folder_status(&token, "ChronoKeep", None) {
        DriveListStatus::Ok(Some(id)) => id,
        DriveListStatus::Ok(None) => {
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
        }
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
        DriveListStatus::Error => {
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
                    "Erro ao acessar a pasta do ChronoKeep no Google Drive. Tente novamente.".to_string()
                } else {
                    "Error accessing ChronoKeep folder on Google Drive. Please try again.".to_string()
                },
                Some("drive_root_error".to_string()),
            );
        }
    };

    let acct_id_str = effective_account.to_string();
    let acct_folder_id = match find_drive_folder_status(&token, &acct_id_str, Some(&root_id)) {
        DriveListStatus::Ok(Some(id)) => id,
        DriveListStatus::Ok(None) => {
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
                    "Nenhum arquivo de save encontrado na nuvem para esta conta.".to_string()
                } else {
                    "No save files found in the cloud for this account.".to_string()
                },
                None,
            );
        }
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
        DriveListStatus::Error => {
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
                    "Erro ao acessar os backups da conta no Google Drive. Tente novamente.".to_string()
                } else {
                    "Error accessing account backups on Google Drive. Please try again.".to_string()
                },
                Some("drive_acct_error".to_string()),
            );
        }
    };

    let app_id_str = app_id.to_string();
    let app_folder_id = match find_drive_folder_status(&token, &app_id_str, Some(&acct_folder_id)) {
        DriveListStatus::Ok(Some(id)) => id,
        DriveListStatus::Ok(None) => {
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
        }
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
        DriveListStatus::Error => {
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
                    "Erro ao localizar a pasta do jogo no Google Drive. Tente novamente.".to_string()
                } else {
                    "Error locating game folder on Google Drive. Please try again.".to_string()
                },
                Some("drive_app_error".to_string()),
            );
        }
    };

    let root_items = match list_drive_files_status(&token, &app_folder_id) {
        DriveListStatus::Ok(items) => items,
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
        DriveListStatus::Error => {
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
                    "Erro ao listar arquivos de save no Google Drive. Tente novamente.".to_string()
                } else {
                    "Error listing save files on Google Drive. Please try again.".to_string()
                },
                Some("drive_list_error".to_string()),
            );
        }
    };

    // Parse cloud manifest if present
    let manifest_item = root_items
        .iter()
        .find(|it| it.mime_type != DRIVE_FOLDER_MIME && it.name.eq_ignore_ascii_case("manifest.tsv"))
        .cloned();
    let cloud_manifest = if let Some(ref m_item) = manifest_item {
        match download_drive_file(&token, &m_item.id)
            .and_then(|b| String::from_utf8(b).ok())
        {
            Some(text) => parse_manifest(&text),
            None => {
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

    let mut remote_files: Vec<RemoteDriveFile> = Vec::new();
    match collect_drive_files_recursive_from_items(&token, root_items, "", 0, &mut remote_files) {
        DriveListStatus::Ok(()) => {}
        DriveListStatus::AuthExpired => {
            return make_download_result(
                false,
                "auth_expired",
                effective_account,
                app_id,
                0,
                0,
                cloud_manifest.change_number,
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
        DriveListStatus::Error => {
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
                    "Erro ao listar subpastas de save no Google Drive. Tente novamente.".to_string()
                } else {
                    "Error listing save subfolders on Google Drive. Please try again.".to_string()
                },
                Some("drive_recurse_error".to_string()),
            );
        }
    }

    let files_to_download = match reconcile_remote_files_with_manifest(
        manifest_item.is_some(),
        &cloud_manifest,
        &remote_files,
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
        let Some(bytes) = download_drive_file(&token, &item.remote_file.file_id) else {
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

            cache_put_cloud_app(CachedCloudApp {
                account_id: effective_account,
                app_id,
                app_folder_id,
                change_number: final_manifest.change_number,
                has_manifest: true,
                last_sync_ts,
                files: cached_files,
                manifest_opt: Some(final_manifest.clone()),
                cached_at: Instant::now(),
            });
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
                size: save_a.len() as u64,
                timestamp: Some(1_760_000_010),
            },
            RemoteDriveFile {
                file_id: "id-b".to_string(),
                rel_path: "Docs/save_b.sl2".to_string(),
                size: save_b.len() as u64,
                timestamp: Some(1_760_000_020),
            },
            RemoteDriveFile {
                file_id: "id-deleted-stale".to_string(),
                rel_path: "old_deleted_save.sav".to_string(),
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
            "gdrive.discovering_after_connect",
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
}
