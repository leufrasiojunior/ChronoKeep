//! Canonical original save location resolver, AutoCloud collector, and Orphaned Saves scanner.
//!
//! Responsibilities:
//! - Resolve the actual OS directory where a game writes saves before the ChronoKeep Local Vault
//!   (Steam `userdata/<account>/<app>/remote` or AutoCloud OS folders resolved from `root_token`).
//! - Enforce strict AutoCloud isolation (R04): AutoCloud games never fall back to `userdata/remote`
//!   and never import stale copies from `userdata/remote`.
//! - Enforce system AppID filtering (R02): Valve internal AppIDs (`0`, `7`, `760`, `241100`,
//!   `241300`, runtimes) are always excluded.
//! - Scan and classify local orphaned saves across Steam `userdata`, Local Vault, and AutoCloud
//!   directories, distinguishing `uninstalled_game` vs. `pending_migration` and excluding installed
//!   synced games.

use crate::commands::{
    get_steam_library_folders, is_system_app_id, load_app_names_cache, load_preferred_steam_dir,
    resolve_game_names_batch, resolve_target_steam_account, save_app_names_cache,
    scan_local_tool_apps, GameSaveItemDto, OperationResult,
};
use crate::i18n::Lang;
use cr_common::config::detect_default_vault_dir;
use cr_common::fs_utils::{collect_files_recursive, format_size};
use cr_common::manifest::parse_manifest;
use cr_proto::cloud_messages::{sanitize_rel_path, split_root_token};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct OsFolderEnv {
    pub user_profile: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub roaming_app_data: Option<PathBuf>,
    pub program_data: Option<PathBuf>,
    pub documents_dir: Option<PathBuf>,
    pub saved_games_dir: Option<PathBuf>,
    pub one_drive_documents_dir: Option<PathBuf>,
}

impl OsFolderEnv {
    pub fn from_system() -> Self {
        let user_profile = env::var_os("USERPROFILE")
            .or_else(|| env::var_os("HOME"))
            .map(PathBuf::from);
        let local_app_data = env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| user_profile.as_ref().map(|u| u.join("AppData").join("Local")));
        let roaming_app_data = env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| user_profile.as_ref().map(|u| u.join("AppData").join("Roaming")));
        let program_data = env::var_os("PROGRAMDATA").map(PathBuf::from);
        let documents_dir = user_profile.as_ref().map(|u| u.join("Documents"));
        let saved_games_dir = user_profile.as_ref().map(|u| u.join("Saved Games"));
        let one_drive_documents_dir = env::var_os("OneDrive")
            .or_else(|| env::var_os("OneDriveConsumer"))
            .map(|od| PathBuf::from(od).join("Documents"));

        Self {
            user_profile,
            local_app_data,
            roaming_app_data,
            program_data,
            documents_dir,
            saved_games_dir,
            one_drive_documents_dir,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct OriginalSaveLocationDto {
    pub app_id: u32,
    pub account_id: u32,
    pub exists: bool,
    pub path: Option<String>,
    /// "steam_userdata" | "autocloud" | "unknown"
    pub kind: String,
    pub root_token: Option<String>,
    /// "found" | "not_found" | "vault_only" | "system_app" | "no_account"
    pub status: String,
    pub message: String,
}

/// Maps Steam Cloud numeric root IDs (from `remotecache.vdf`) to canonical `%Token%` strings.
/// Kept aligned with `cr-service/src/vault.rs::root_id_to_token`.
pub(crate) fn root_id_to_token(root_id: u32) -> String {
    match root_id {
        1 => "%GameInstall%".to_string(),
        2 => "%WinMyDocuments%".to_string(),
        3 => "%WinAppDataLocal%".to_string(),
        4 => "%WinAppDataRoaming%".to_string(),
        5 => "%SteamUserBaseStorage%".to_string(),
        9 => "%WinSavedGames%".to_string(),
        10 => "%WinProgramData%".to_string(),
        11 => "%SteamCloudDocuments%".to_string(),
        12 => "%WinAppDataLocalLow%".to_string(),
        14 => "%LinuxHome%".to_string(),
        15 => "%LinuxXdgDataHome%".to_string(),
        16 => "%LinuxXdgConfigHome%".to_string(),
        18 => "%WindowsHome%".to_string(),
        _ => String::new(),
    }
}

/// Returns true if a relative save path should be ignored during orphaned save scanning/uploading.
pub(crate) fn is_ignored_orphan_rel_path(rel: &str) -> bool {
    let norm = rel.replace('\\', "/");
    let trimmed = norm.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with('.')
        || lower.ends_with(".tmp")
        || lower.contains(".cloudredirect")
        || lower.contains("cloudredirect")
    {
        return true;
    }

    let mut leaf = "";
    for seg in lower.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg.starts_with('.') {
            return true;
        }
        leaf = seg;
    }

    matches!(
        leaf,
        "" | "manifest.tsv"
            | "cloud_manifest.tsv"
            | "pending_manifest.tsv"
            | "remotecache.vdf"
            | "stats.json"
            | "desktop.ini"
            | "thumbs.db"
    )
}

fn normalize_root_token(raw_token: &str) -> String {
    let trimmed = raw_token.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (tok, _) = split_root_token(trimmed);
    if !tok.is_empty() {
        tok
    } else if trimmed.starts_with('%') && trimmed.ends_with('%') && trimmed.len() >= 3 {
        trimmed.to_string()
    } else {
        String::new()
    }
}

fn read_installdir_from_manifest(acf_path: &Path) -> Option<String> {
    let content = fs::read_to_string(acf_path).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.to_ascii_lowercase().starts_with("\"installdir\"") {
            let parts: Vec<&str> = trimmed
                .split('"')
                .filter(|s| !s.trim().is_empty())
                .collect();
            if parts.len() >= 2 {
                let dir = parts[1].trim();
                if !dir.is_empty() {
                    return Some(dir.to_string());
                }
            }
        }
    }
    None
}

fn resolve_game_install_dir(steam_path: &Path, app_id: u32) -> Option<PathBuf> {
    let libraries = get_steam_library_folders(steam_path);
    for lib in libraries {
        let acf = lib
            .join("steamapps")
            .join(format!("appmanifest_{}.acf", app_id));
        if let Some(installdir) = read_installdir_from_manifest(&acf) {
            let candidate = lib.join("steamapps").join("common").join(installdir);
            return Some(candidate);
        }
    }
    None
}

fn push_unique_path(out: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !out.iter().any(|existing| existing == &candidate) {
        out.push(candidate);
    }
}

fn resolve_token_base_dirs(
    root_token: &str,
    account_id: u32,
    app_id: u32,
    steam_path: &Path,
    env: &OsFolderEnv,
) -> Vec<PathBuf> {
    let clean_tok = normalize_root_token(root_token);
    let tok_lower = if !clean_tok.is_empty() {
        clean_tok.to_ascii_lowercase()
    } else {
        root_token.trim().to_ascii_lowercase()
    };

    let mut dirs = Vec::new();
    match tok_lower.as_str() {
        "" => {
            if account_id > 0 {
                push_unique_path(
                    &mut dirs,
                    steam_path
                        .join("userdata")
                        .join(account_id.to_string())
                        .join(app_id.to_string())
                        .join("remote"),
                );
            }
        }
        "%steamuserbasestorage%" => {
            if account_id > 0 {
                push_unique_path(
                    &mut dirs,
                    steam_path
                        .join("userdata")
                        .join(account_id.to_string())
                        .join(app_id.to_string()),
                );
            }
        }
        "%winappdatalocal%" => {
            if let Some(ref p) = env.local_app_data {
                push_unique_path(&mut dirs, p.clone());
            } else if let Some(ref u) = env.user_profile {
                push_unique_path(&mut dirs, u.join("AppData").join("Local"));
            }
        }
        "%winappdatalocallow%" => {
            if let Some(ref u) = env.user_profile {
                push_unique_path(&mut dirs, u.join("AppData").join("LocalLow"));
            }
        }
        "%winappdataroaming%" => {
            if let Some(ref p) = env.roaming_app_data {
                push_unique_path(&mut dirs, p.clone());
            } else if let Some(ref u) = env.user_profile {
                push_unique_path(&mut dirs, u.join("AppData").join("Roaming"));
            }
        }
        "%winmydocuments%" | "%steamclouddocuments%" => {
            if let Some(ref p) = env.documents_dir {
                push_unique_path(&mut dirs, p.clone());
            } else if let Some(ref u) = env.user_profile {
                push_unique_path(&mut dirs, u.join("Documents"));
            }
            if let Some(ref od) = env.one_drive_documents_dir {
                push_unique_path(&mut dirs, od.clone());
            }
        }
        "%winsavedgames%" => {
            if let Some(ref p) = env.saved_games_dir {
                push_unique_path(&mut dirs, p.clone());
            } else if let Some(ref u) = env.user_profile {
                push_unique_path(&mut dirs, u.join("Saved Games"));
            }
        }
        "%windowshome%" | "%linuxhome%" => {
            if let Some(ref u) = env.user_profile {
                push_unique_path(&mut dirs, u.clone());
            }
        }
        "%winprogramdata%" => {
            if let Some(ref p) = env.program_data {
                push_unique_path(&mut dirs, p.clone());
            }
        }
        "%gameinstall%" => {
            if let Some(install_dir) = resolve_game_install_dir(steam_path, app_id) {
                push_unique_path(&mut dirs, install_dir);
            }
        }
        _ => {}
    }

    dirs
}

fn read_remotecache_entries(
    steam_path: &Path,
    account_id: u32,
    app_id: u32,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let vdf_path = steam_path
        .join("userdata")
        .join(account_id.to_string())
        .join(app_id.to_string())
        .join("remotecache.vdf");
    let Ok(content) = fs::read_to_string(&vdf_path) else {
        return out;
    };

    let app_str = app_id.to_string();
    let mut current_file: Option<String> = None;
    let mut cur_root_id: u32 = 0;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "}" {
            if let Some(fname) = current_file.take() {
                let (tok, clean) = split_root_token(&fname);
                let safe_rel = sanitize_rel_path(&clean);
                if !safe_rel.is_empty() && !is_ignored_orphan_rel_path(&safe_rel) {
                    let effective_tok = if !tok.is_empty() {
                        tok
                    } else {
                        root_id_to_token(cur_root_id)
                    };
                    out.push((effective_tok, safe_rel));
                }
            }
            continue;
        }

        let parts: Vec<&str> = trimmed.split('"').collect();
        if parts.len() >= 4 {
            let key = parts[1];
            let val = parts[3];
            if current_file.is_some() && key.eq_ignore_ascii_case("root") {
                cur_root_id = val.parse::<u32>().unwrap_or(0);
            }
        } else if parts.len() >= 2 && current_file.is_none() {
            let key = parts[1];
            if key != app_str && !key.is_empty() {
                current_file = Some(key.to_string());
                cur_root_id = 0;
            }
        }
    }

    out
}

/// Collects `(effective_root_token, clean_rel)` metadata entries for `(account_id, app_id)`
/// across manifests, `remotecache.vdf`, and legacy token-prefixed files in the Vault.
/// Strictly read-only.
fn collect_app_token_entries(
    account_id: u32,
    app_id: u32,
    steam_path: &Path,
    vault_path: &Path,
) -> (bool, Vec<(String, String)>) {
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut default_tokens: Vec<String> = Vec::new();

    let mut push_entry = |tok: String, rel: String| {
        let norm_tok = normalize_root_token(&tok);
        let safe_rel = sanitize_rel_path(&rel);
        if safe_rel.is_empty() || is_ignored_orphan_rel_path(&safe_rel) {
            return;
        }
        let key = (norm_tok.to_ascii_lowercase(), safe_rel.to_ascii_lowercase());
        if seen.insert(key) {
            entries.push((norm_tok, safe_rel));
        }
    };

    let vault_app_dir = vault_path
        .join(account_id.to_string())
        .join(app_id.to_string());

    // 1..3: cloud_manifest.tsv -> manifest.tsv -> pending_manifest.tsv
    for manifest_name in ["cloud_manifest.tsv", "manifest.tsv", "pending_manifest.tsv"] {
        let mp = vault_app_dir.join(manifest_name);
        if let Ok(content) = fs::read_to_string(&mp) {
            let parsed = parse_manifest(&content);
            let default_tok = normalize_root_token(&parsed.default_root_token);
            if !default_tok.is_empty() && !default_tokens.iter().any(|t| t.eq_ignore_ascii_case(&default_tok)) {
                default_tokens.push(default_tok.clone());
            }

            let mut sorted_files: Vec<_> = parsed.files.values().collect();
            sorted_files.sort_by(|a, b| a.filename.cmp(&b.filename));
            for rec in sorted_files {
                let (tok_from_name, clean_name) = split_root_token(&rec.filename);
                let rec_tok = normalize_root_token(&rec.root_token);
                let effective_tok = if !rec_tok.is_empty() {
                    rec_tok
                } else if !tok_from_name.is_empty() {
                    tok_from_name
                } else {
                    default_tok.clone()
                };
                push_entry(effective_tok, clean_name);
            }
        }
    }

    // 4: Steam userdata/<acct>/<app>/remotecache.vdf
    for (tok, rel) in read_remotecache_entries(steam_path, account_id, app_id) {
        push_entry(tok, rel);
    }

    // 5: Legacy Vault files with %Token% prefix or default_root_token fallback
    let vault_files_dir = vault_app_dir.join("files");
    if vault_files_dir.is_dir() {
        let mut vault_disk_files = Vec::new();
        collect_files_recursive(&vault_files_dir, &vault_files_dir, &mut vault_disk_files);
        vault_disk_files.sort_by(|a, b| a.0.cmp(&b.0));
        let fallback_default = default_tokens.first().cloned().unwrap_or_default();
        for (rel, _) in vault_disk_files {
            let (tok_in_name, clean_rel) = split_root_token(&rel);
            if !tok_in_name.is_empty() {
                push_entry(tok_in_name, clean_rel);
            } else if !fallback_default.is_empty() {
                push_entry(fallback_default.clone(), clean_rel);
            }
        }
    }

    let has_autocloud = entries.iter().any(|(tok, _)| !tok.is_empty()) || !default_tokens.is_empty();
    (has_autocloud, entries)
}

fn join_rel_path(base: &Path, clean_rel: &str) -> PathBuf {
    let mut full = base.to_path_buf();
    for seg in clean_rel.split('/') {
        if !seg.is_empty() {
            full.push(seg);
        }
    }
    full
}

fn dir_contains_valid_save_files(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let mut found = Vec::new();
    collect_files_recursive(dir, dir, &mut found);
    found
        .iter()
        .any(|(rel, p)| p.is_file() && !is_ignored_orphan_rel_path(rel))
}

/// Computes the deepest common ancestor directory under `base` across `dirs`.
/// Protects against collapsing to the generic `base` directory (e.g., `Documents/`)
/// unless `allow_base_root` is true (i.e., an actual listed save file exists directly inside `base`).
fn compute_common_ancestor_under_base(
    base: &Path,
    dirs: &[PathBuf],
    allow_base_root: bool,
) -> Option<PathBuf> {
    let mut valid_dirs: Vec<PathBuf> = dirs
        .iter()
        .filter(|d| d.is_dir() && d.starts_with(base))
        .cloned()
        .collect();
    if valid_dirs.is_empty() {
        return None;
    }
    valid_dirs.sort();
    valid_dirs.dedup();

    let mut common_comps: Vec<Component<'_>> = valid_dirs[0].components().collect();
    for d in &valid_dirs[1..] {
        let comps: Vec<Component<'_>> = d.components().collect();
        let mut match_len = 0;
        let max_len = common_comps.len().min(comps.len());
        while match_len < max_len && common_comps[match_len] == comps[match_len] {
            match_len += 1;
        }
        common_comps.truncate(match_len);
    }

    let mut lca = PathBuf::new();
    for comp in common_comps {
        lca.push(comp.as_os_str());
    }

    if !lca.starts_with(base) || !lca.is_dir() {
        return valid_dirs.into_iter().find(|d| d != base);
    }

    if lca == base && !allow_base_root {
        return valid_dirs.into_iter().find(|d| d != base);
    }

    Some(lca)
}

fn vault_app_has_files(vault_path: &Path, account_id: u32, app_id: u32) -> bool {
    let app_dir = vault_path
        .join(account_id.to_string())
        .join(app_id.to_string());
    if !app_dir.is_dir() {
        return false;
    }
    let files_dir = app_dir.join("files");
    let target = if files_dir.is_dir() {
        &files_dir
    } else {
        &app_dir
    };
    dir_contains_valid_save_files(target)
}

fn localized_location_message(lang: Lang, status: &str, path: Option<&str>) -> String {
    match status {
        "found" => {
            if lang.is_pt() {
                match path {
                    Some(p) => format!("Pasta original do save localizada: {}", p),
                    None => "Pasta original do save localizada.".to_string(),
                }
            } else {
                match path {
                    Some(p) => format!("Original save folder located: {}", p),
                    None => "Original save folder located.".to_string(),
                }
            }
        }
        "vault_only" => {
            if lang.is_pt() {
                "Pasta original do save não encontrada no disco (save disponível apenas no Cofre Local).".to_string()
            } else {
                "Original save folder not found on disk (save available only in the Local Vault).".to_string()
            }
        }
        "system_app" => {
            if lang.is_pt() {
                "AppID interno de sistema da Steam ignorado pelo ChronoKeep.".to_string()
            } else {
                "Internal Steam system AppID ignored by ChronoKeep.".to_string()
            }
        }
        "no_account" => {
            if lang.is_pt() {
                "Nenhuma conta Steam local identificada para resolver a pasta original do save.".to_string()
            } else {
                "No local Steam account found to resolve the original save folder.".to_string()
            }
        }
        _ => {
            if lang.is_pt() {
                "Pasta original do save não encontrada neste PC (jogo apenas na nuvem ou pasta removida).".to_string()
            } else {
                "Original save folder not found on this PC (cloud-only game or folder removed).".to_string()
            }
        }
    }
}

fn discover_local_accounts_sorted(steam_path: &Path, vault_path: &Path) -> Vec<u32> {
    let mut accounts = BTreeSet::new();
    let mut scan_dir = |dir: &Path| {
        if let Ok(entries) = fs::read_dir(dir) {
            for ent in entries.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    if let Some(id) = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .and_then(|s| s.parse::<u32>().ok())
                    {
                        if id > 0 {
                            accounts.insert(id);
                        }
                    }
                }
            }
        }
    };
    scan_dir(&steam_path.join("userdata"));
    scan_dir(vault_path);
    accounts.into_iter().collect()
}

fn resolve_for_single_account(
    app_id: u32,
    account_id: u32,
    steam_path: &Path,
    vault_path: &Path,
    env: &OsFolderEnv,
    lang: Lang,
) -> OriginalSaveLocationDto {
    let (has_autocloud, entries) = collect_app_token_entries(account_id, app_id, steam_path, vault_path);
    let has_vault = vault_app_has_files(vault_path, account_id, app_id);

    if has_autocloud {
        // Group AutoCloud entries by (token_lower, canonical_token)
        let mut by_token: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
        for (tok, rel) in &entries {
            if tok.is_empty() {
                continue;
            }
            let key = tok.to_ascii_lowercase();
            by_token
                .entry(key)
                .or_insert_with(|| (tok.clone(), Vec::new()))
                .1
                .push(rel.clone());
        }

        let mut first_token: Option<String> = None;

        for (_, (canon_tok, rels)) in by_token {
            if first_token.is_none() {
                first_token = Some(canon_tok.clone());
            }
            let base_dirs = resolve_token_base_dirs(&canon_tok, account_id, app_id, steam_path, env);
            for base_dir in base_dirs {
                if !base_dir.is_dir() {
                    continue;
                }

                let mut existing_file_parents: Vec<PathBuf> = Vec::new();
                let mut has_direct_file_in_base = false;

                for rel in &rels {
                    let full = join_rel_path(&base_dir, rel);
                    if full.is_file() {
                        if let Some(parent) = full.parent() {
                            if parent == base_dir {
                                has_direct_file_in_base = true;
                            }
                            existing_file_parents.push(parent.to_path_buf());
                        }
                    }
                }

                if let Some(resolved_dir) = compute_common_ancestor_under_base(
                    &base_dir,
                    &existing_file_parents,
                    has_direct_file_in_base,
                ) {
                    let path_str = resolved_dir.to_string_lossy().into_owned();
                    let msg = localized_location_message(lang, "found", Some(&path_str));
                    return OriginalSaveLocationDto {
                        app_id,
                        account_id,
                        exists: true,
                        path: Some(path_str),
                        kind: "autocloud".to_string(),
                        root_token: Some(canon_tok),
                        status: "found".to_string(),
                        message: msg,
                    };
                }

                // Fallback: listed exact files might have been renamed/rotated, so check
                // strictly nested game subdirectories under base_dir that contain real save files.
                let mut candidate_subdirs: Vec<PathBuf> = Vec::new();
                for rel in &rels {
                    let full = join_rel_path(&base_dir, rel);
                    if let Some(parent) = full.parent() {
                        if parent != base_dir
                            && parent.starts_with(&base_dir)
                            && parent.is_dir()
                            && dir_contains_valid_save_files(parent)
                        {
                            candidate_subdirs.push(parent.to_path_buf());
                        }
                    }
                }

                if let Some(resolved_dir) =
                    compute_common_ancestor_under_base(&base_dir, &candidate_subdirs, false)
                {
                    let path_str = resolved_dir.to_string_lossy().into_owned();
                    let msg = localized_location_message(lang, "found", Some(&path_str));
                    return OriginalSaveLocationDto {
                        app_id,
                        account_id,
                        exists: true,
                        path: Some(path_str),
                        kind: "autocloud".to_string(),
                        root_token: Some(canon_tok),
                        status: "found".to_string(),
                        message: msg,
                    };
                }
            }
        }

        // Strict R04 isolation: AutoCloud games NEVER fall back to userdata/<acct>/<app>/remote
        let status = if has_vault { "vault_only" } else { "not_found" };
        let msg = localized_location_message(lang, status, None);
        return OriginalSaveLocationDto {
            app_id,
            account_id,
            exists: false,
            path: None,
            kind: "autocloud".to_string(),
            root_token: first_token,
            status: status.to_string(),
            message: msg,
        };
    }

    // Standard Steam userdata/<account_id>/<app_id>/remote
    let remote_dir = steam_path
        .join("userdata")
        .join(account_id.to_string())
        .join(app_id.to_string())
        .join("remote");

    if remote_dir.is_dir() {
        let path_str = remote_dir.to_string_lossy().into_owned();
        let msg = localized_location_message(lang, "found", Some(&path_str));
        OriginalSaveLocationDto {
            app_id,
            account_id,
            exists: true,
            path: Some(path_str),
            kind: "steam_userdata".to_string(),
            root_token: None,
            status: "found".to_string(),
            message: msg,
        }
    } else {
        let status = if has_vault { "vault_only" } else { "not_found" };
        let msg = localized_location_message(lang, status, None);
        OriginalSaveLocationDto {
            app_id,
            account_id,
            exists: false,
            path: None,
            kind: "steam_userdata".to_string(),
            root_token: None,
            status: status.to_string(),
            message: msg,
        }
    }
}

/// Resolves the canonical original save directory for `(app_id, account_id)` using `env`.
///
/// - When `strict_account == true` (e.g. Orphaned Saves rows), only the exact `account_id` is inspected.
/// - When `strict_account == false` (e.g. Games catalog), checks the preferred/active account first
///   and falls back to other local accounts in deterministic order if the preferred account has no
///   original save directory on disk.
pub(crate) fn resolve_original_save_location_with_env(
    app_id: u32,
    account_id: Option<u32>,
    steam_path: &Path,
    vault_path: &Path,
    env: &OsFolderEnv,
    strict_account: bool,
) -> OriginalSaveLocationDto {
    let lang = crate::i18n::current_lang(Some(steam_path));

    if is_system_app_id(app_id) {
        return OriginalSaveLocationDto {
            app_id,
            account_id: account_id.unwrap_or(0),
            exists: false,
            path: None,
            kind: "unknown".to_string(),
            root_token: None,
            status: "system_app".to_string(),
            message: localized_location_message(lang, "system_app", None),
        };
    }

    let mut candidates: Vec<u32> = Vec::new();
    if strict_account {
        if let Some(acct) = account_id {
            if acct > 0 {
                candidates.push(acct);
            }
        }
    } else {
        if let Some(acct) = account_id {
            if acct > 0 {
                candidates.push(acct);
            }
        }
        let target_acct = resolve_target_steam_account(steam_path, vault_path, None);
        if target_acct > 0 && !candidates.contains(&target_acct) {
            candidates.push(target_acct);
        }
        for acct in discover_local_accounts_sorted(steam_path, vault_path) {
            if !candidates.contains(&acct) {
                candidates.push(acct);
            }
        }
    }

    if candidates.is_empty() {
        return OriginalSaveLocationDto {
            app_id,
            account_id: 0,
            exists: false,
            path: None,
            kind: "unknown".to_string(),
            root_token: None,
            status: "no_account".to_string(),
            message: localized_location_message(lang, "no_account", None),
        };
    }

    let mut primary_diag: Option<OriginalSaveLocationDto> = None;
    for acct in candidates {
        let diag = resolve_for_single_account(app_id, acct, steam_path, vault_path, env, lang);
        if diag.exists {
            return diag;
        }
        if primary_diag.is_none() {
            primary_diag = Some(diag);
        }
    }

    primary_diag.unwrap_or_else(|| OriginalSaveLocationDto {
        app_id,
        account_id: account_id.unwrap_or(0),
        exists: false,
        path: None,
        kind: "unknown".to_string(),
        root_token: None,
        status: "not_found".to_string(),
        message: localized_location_message(lang, "not_found", None),
    })
}

/// Collects existing AutoCloud save files on disk for `(account_id, app_id)`.
/// Returns `(is_autocloud_game, Vec<(effective_root_token, clean_rel, full_disk_path)>)`.
/// Strictly read-only and never scans `userdata/<acct>/<app>/remote` or generic OS roots.
pub(crate) fn collect_autocloud_files_for_app_with_env(
    account_id: u32,
    app_id: u32,
    steam_path: &Path,
    vault_path: &Path,
    env: &OsFolderEnv,
) -> (bool, Vec<(String, String, PathBuf)>) {
    if account_id == 0 || is_system_app_id(app_id) {
        return (false, Vec::new());
    }

    let (has_autocloud, entries) =
        collect_app_token_entries(account_id, app_id, steam_path, vault_path);
    if !has_autocloud {
        return (false, Vec::new());
    }

    let mut by_token: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for (tok, rel) in entries {
        if tok.is_empty() {
            continue;
        }
        let key = tok.to_ascii_lowercase();
        by_token
            .entry(key)
            .or_insert_with(|| (tok.clone(), Vec::new()))
            .1
            .push(rel);
    }

    let mut files: Vec<(String, String, PathBuf)> = Vec::new();
    let mut seen_rel: HashSet<String> = HashSet::new();

    for (_, (canon_tok, rels)) in by_token {
        let base_dirs = resolve_token_base_dirs(&canon_tok, account_id, app_id, steam_path, env);
        for base_dir in base_dirs {
            if !base_dir.is_dir() {
                continue;
            }

            let mut specific_subdirs: Vec<PathBuf> = Vec::new();

            // 1. Collect exact files referenced by manifests / remotecache.vdf
            for rel in &rels {
                let full = join_rel_path(&base_dir, rel);
                if let Some(parent) = full.parent() {
                    if parent != base_dir && parent.starts_with(&base_dir) && parent.is_dir() {
                        specific_subdirs.push(parent.to_path_buf());
                    }
                }
                if full.is_file() && !is_ignored_orphan_rel_path(rel) {
                    let norm_key = rel.to_ascii_lowercase();
                    if seen_rel.insert(norm_key) {
                        files.push((canon_tok.clone(), rel.clone(), full));
                    }
                }
            }

            // 2. Also collect sibling/nested save files inside the game's specific LCA subdir
            // (strictly below base_dir — never scans generic base_dir like Documents/ directly).
            if let Some(lca_dir) =
                compute_common_ancestor_under_base(&base_dir, &specific_subdirs, false)
            {
                if lca_dir != base_dir && lca_dir.starts_with(&base_dir) && lca_dir.is_dir() {
                    let mut nested = Vec::new();
                    collect_files_recursive(&lca_dir, &lca_dir, &mut nested);
                    nested.sort_by(|a, b| a.0.cmp(&b.0));
                    for (_, full_path) in nested {
                        if !full_path.is_file() {
                            continue;
                        }
                        if let Ok(rel_from_base) = full_path.strip_prefix(&base_dir) {
                            let raw_rel = rel_from_base
                                .to_string_lossy()
                                .replace('\\', "/");
                            let clean_rel = sanitize_rel_path(&raw_rel);
                            if !clean_rel.is_empty() && !is_ignored_orphan_rel_path(&clean_rel) {
                                let norm_key = clean_rel.to_ascii_lowercase();
                                if seen_rel.insert(norm_key) {
                                    files.push((canon_tok.clone(), clean_rel, full_path));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    (true, files)
}

fn compose_source_string(
    has_steam_userdata: bool,
    has_autocloud: bool,
    has_vault: bool,
) -> (String, Vec<String>) {
    let mut local_sources = Vec::new();
    if has_steam_userdata {
        local_sources.push("steam_userdata".to_string());
    }
    if has_autocloud {
        local_sources.push("autocloud".to_string());
    }
    if has_vault {
        local_sources.push("vault_local".to_string());
    }

    let source = match (has_steam_userdata, has_autocloud, has_vault) {
        (true, false, false) => "steam_userdata",
        (false, true, false) => "autocloud",
        (false, false, true) => "vault_local",
        (true, false, true) => "steam_vault",
        (false, true, true) => "autocloud_vault",
        (true, true, false) => "steam_autocloud",
        (true, true, true) => "steam_autocloud_vault",
        (false, false, false) => "vault_local",
    }
    .to_string();

    (source, local_sources)
}

struct ScannedOrphanEntry {
    account_id: u32,
    app_id: u32,
    file_count: usize,
    total_bytes: u64,
    source: String,
    local_sources: Vec<String>,
    in_cloud: bool,
    is_installed: bool,
    orphan_reason: String,
    has_steam_or_autocloud: bool,
    original_save_path: Option<String>,
    original_save_exists: bool,
    original_save_kind: String,
}

/// Scans Steam `userdata`, Local Vault, and AutoCloud OS directories for orphaned saves,
/// crossing against installed Steam apps (Axis 1 contract).
///
/// Classification rules:
/// - `!is_installed` => INCLUDED with `orphan_reason = "uninstalled_game"`
/// - `is_installed && !in_cloud` => INCLUDED with `orphan_reason = "pending_migration"`
/// - `is_installed && in_cloud` => EXCLUDED (installed & synced normally)
/// - Empty save directories (0 valid files) and Valve system AppIDs (R02) => EXCLUDED
pub(crate) fn scan_orphan_saves_with_env(
    steam_path: &Path,
    vault_path: &Path,
    env: &OsFolderEnv,
) -> Vec<GameSaveItemDto> {
    let installed_apps = crate::games_catalog::scan_installed_steam_apps(steam_path);

    // Discover all (account_id, app_id) pairs present in userdata or vault
    let mut pairs: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut collect_pairs_from_root = |root: &Path| {
        if !root.is_dir() {
            return;
        }
        let Ok(accts) = fs::read_dir(root) else {
            return;
        };
        for acct_ent in accts.flatten() {
            let acct_p = acct_ent.path();
            if !acct_p.is_dir() {
                continue;
            }
            let Some(acct_id) = acct_p
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            if acct_id == 0 {
                continue;
            }
            let Ok(apps) = fs::read_dir(&acct_p) else {
                continue;
            };
            for app_ent in apps.flatten() {
                let app_p = app_ent.path();
                if !app_p.is_dir() {
                    continue;
                }
                let Some(app_id) = app_p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|s| s.parse::<u32>().ok())
                else {
                    continue;
                };
                if is_system_app_id(app_id) {
                    continue;
                }
                pairs.insert((acct_id, app_id));
            }
        }
    };

    collect_pairs_from_root(&steam_path.join("userdata"));
    collect_pairs_from_root(vault_path);

    let mut raw_entries: Vec<ScannedOrphanEntry> = Vec::new();

    for (account_id, app_id) in pairs {
        let (is_autocloud_game, autocloud_files) =
            collect_autocloud_files_for_app_with_env(account_id, app_id, steam_path, vault_path, env);

        let mut files_by_rel: BTreeMap<String, u64> = BTreeMap::new();
        let mut has_steam_userdata = false;
        let mut has_autocloud = false;
        let mut has_vault = false;
        let mut in_cloud = false;

        // 1. AutoCloud disk files
        for (_, clean_rel, full_path) in &autocloud_files {
            if let Ok(meta) = fs::metadata(full_path) {
                has_autocloud = true;
                let key = clean_rel.to_ascii_lowercase();
                files_by_rel
                    .entry(key)
                    .and_modify(|sz| *sz = (*sz).max(meta.len()))
                    .or_insert(meta.len());
            }
        }

        // 2. Steam userdata/<acct>/<app>/remote (STRICT R04: skipped for AutoCloud games)
        if !is_autocloud_game {
            let remote_dir = steam_path
                .join("userdata")
                .join(account_id.to_string())
                .join(app_id.to_string())
                .join("remote");
            if remote_dir.is_dir() {
                let mut found = Vec::new();
                collect_files_recursive(&remote_dir, &remote_dir, &mut found);
                for (rel, full_path) in found {
                    let (_, clean) = split_root_token(&rel);
                    let safe_rel = sanitize_rel_path(&clean);
                    if safe_rel.is_empty() || is_ignored_orphan_rel_path(&safe_rel) {
                        continue;
                    }
                    if let Ok(meta) = fs::metadata(&full_path) {
                        has_steam_userdata = true;
                        let key = safe_rel.to_ascii_lowercase();
                        files_by_rel
                            .entry(key)
                            .and_modify(|sz| *sz = (*sz).max(meta.len()))
                            .or_insert(meta.len());
                    }
                }
            }
        }

        // 3. Local Vault <vault>/<acct>/<app>/files
        let vault_app_dir = vault_path
            .join(account_id.to_string())
            .join(app_id.to_string());
        if vault_app_dir.is_dir() {
            let manifest_p = vault_app_dir.join("manifest.tsv");
            if manifest_p.is_file() {
                if let Ok(c) = fs::read_to_string(&manifest_p) {
                    let m = parse_manifest(&c);
                    in_cloud = m.change_number > 0 && !m.files.is_empty();
                }
            }

            let files_dir = vault_app_dir.join("files");
            let scan_target = if files_dir.is_dir() {
                &files_dir
            } else {
                &vault_app_dir
            };
            let mut found = Vec::new();
            collect_files_recursive(scan_target, scan_target, &mut found);
            for (rel, full_path) in found {
                let (_, clean) = split_root_token(&rel);
                let safe_rel = sanitize_rel_path(&clean);
                if safe_rel.is_empty() || is_ignored_orphan_rel_path(&safe_rel) {
                    continue;
                }
                if let Ok(meta) = fs::metadata(&full_path) {
                    has_vault = true;
                    let key = safe_rel.to_ascii_lowercase();
                    files_by_rel
                        .entry(key)
                        .and_modify(|sz| *sz = (*sz).max(meta.len()))
                        .or_insert(meta.len());
                }
            }
        }

        // Edge case: discard empty save directories with 0 real files
        if files_by_rel.is_empty() {
            continue;
        }

        let is_installed = installed_apps.contains_key(&app_id);

        // AC-03(c): installed game already synced normally is NOT an orphaned save
        if is_installed && in_cloud {
            continue;
        }

        let orphan_reason = if !is_installed {
            "uninstalled_game".to_string()
        } else {
            "pending_migration".to_string()
        };

        let file_count = files_by_rel.len();
        let total_bytes: u64 = files_by_rel.values().copied().sum();
        let (source, local_sources) =
            compose_source_string(has_steam_userdata, has_autocloud, has_vault);

        // Resolve strict per-account original save location for this row
        let orig_loc = resolve_original_save_location_with_env(
            app_id,
            Some(account_id),
            steam_path,
            vault_path,
            env,
            true,
        );

        raw_entries.push(ScannedOrphanEntry {
            account_id,
            app_id,
            file_count,
            total_bytes,
            source,
            local_sources,
            in_cloud,
            is_installed,
            orphan_reason,
            has_steam_or_autocloud: has_steam_userdata || has_autocloud,
            original_save_path: orig_loc.path,
            original_save_exists: orig_loc.exists,
            original_save_kind: orig_loc.kind,
        });
    }

    let lang = crate::i18n::current_lang(Some(steam_path));
    let libraries = get_steam_library_folders(steam_path);
    let tool_apps = scan_local_tool_apps(steam_path);
    let mut cache: HashMap<u32, String> = load_app_names_cache();

    for (&app_id, opt_name) in &installed_apps {
        if let Some(name) = opt_name {
            if !name.trim().is_empty() {
                cache.entry(app_id).or_insert_with(|| name.clone());
            }
        }
    }

    let all_app_ids: Vec<u32> = raw_entries.iter().map(|e| e.app_id).collect();
    resolve_game_names_batch(&all_app_ids, &libraries, &mut cache);
    save_app_names_cache(&cache);

    let mut items: Vec<GameSaveItemDto> = raw_entries
        .into_iter()
        .map(|entry| {
            let name = installed_apps
                .get(&entry.app_id)
                .and_then(|o| o.clone())
                .or_else(|| cache.get(&entry.app_id).cloned())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("AppID {}", entry.app_id));

            let (origin, origin_label) = if let Some(&tool_name) = tool_apps.get(&entry.app_id) {
                ("tools".to_string(), tool_name.to_string())
            } else if entry.has_steam_or_autocloud {
                (
                    "official".to_string(),
                    if lang.is_pt() {
                        "Steam Oficial".to_string()
                    } else {
                        "Official Steam".to_string()
                    },
                )
            } else {
                (
                    "vault_only".to_string(),
                    if lang.is_pt() {
                        "Arquivado".to_string()
                    } else {
                        "Archived".to_string()
                    },
                )
            };

            GameSaveItemDto {
                account_id: entry.account_id,
                app_id: entry.app_id,
                name,
                file_count: entry.file_count,
                total_bytes: entry.total_bytes,
                total_size_formatted: format_size(entry.total_bytes),
                source: entry.source,
                in_local: true,
                in_cloud: entry.in_cloud,
                origin,
                origin_label,
                is_installed: entry.is_installed,
                orphan_reason: entry.orphan_reason,
                local_sources: entry.local_sources,
                original_save_path: entry.original_save_path,
                original_save_exists: entry.original_save_exists,
                original_save_kind: entry.original_save_kind,
            }
        })
        .collect();

    // Sort: uninstalled_game first, then pending_migration; within each group by name, app_id, account_id
    items.sort_by(|a, b| {
        let rank = |r: &str| if r == "uninstalled_game" { 0u8 } else { 1u8 };
        rank(&a.orphan_reason)
            .cmp(&rank(&b.orphan_reason))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.app_id.cmp(&b.app_id))
            .then_with(|| a.account_id.cmp(&b.account_id))
    });

    items
}

#[tauri::command]
pub async fn resolve_original_save_location(
    app_id: u32,
    account_id: Option<u32>,
    steam_dir: Option<String>,
    vault_dir: Option<String>,
    strict_account: Option<bool>,
) -> OriginalSaveLocationDto {
    let fallback_lang = crate::i18n::current_lang(None);
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir.unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        let env = OsFolderEnv::from_system();
        resolve_original_save_location_with_env(
            app_id,
            account_id,
            Path::new(&s_dir),
            Path::new(&v_dir),
            &env,
            strict_account.unwrap_or(false),
        )
    })
    .await
    .unwrap_or_else(|_| OriginalSaveLocationDto {
        app_id,
        account_id: account_id.unwrap_or(0),
        exists: false,
        path: None,
        kind: "unknown".to_string(),
        root_token: None,
        status: "not_found".to_string(),
        message: localized_location_message(fallback_lang, "not_found", None),
    })
}

#[tauri::command]
pub async fn open_original_save_location(
    app_id: u32,
    account_id: Option<u32>,
    steam_dir: Option<String>,
    vault_dir: Option<String>,
    strict_account: Option<bool>,
) -> OperationResult {
    let fallback_lang = crate::i18n::current_lang(None);
    tauri::async_runtime::spawn_blocking(move || {
        let s_dir = steam_dir.unwrap_or_else(load_preferred_steam_dir);
        let v_dir = vault_dir
            .unwrap_or_else(|| detect_default_vault_dir(None).to_string_lossy().into_owned());
        let steam_path = Path::new(&s_dir);
        let vault_path = Path::new(&v_dir);
        let lang = crate::i18n::current_lang(Some(steam_path));
        let env = OsFolderEnv::from_system();

        let loc = resolve_original_save_location_with_env(
            app_id,
            account_id,
            steam_path,
            vault_path,
            &env,
            strict_account.unwrap_or(false),
        );

        let Some(ref target_path) = loc.path else {
            return OperationResult {
                success: false,
                message: loc.message,
            };
        };

        if !loc.exists || !Path::new(target_path).is_dir() {
            return OperationResult {
                success: false,
                message: localized_location_message(lang, &loc.status, None),
            };
        }

        #[cfg(target_os = "windows")]
        {
            use std::ffi::OsStr;
            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<u16> = OsStr::new(target_path)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let op: Vec<u16> = OsStr::new("explore")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                crate::win32::ShellExecuteW(
                    0,
                    op.as_ptr(),
                    wide.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                );
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = std::process::Command::new("xdg-open")
                .arg(target_path)
                .spawn();
        }

        OperationResult {
            success: true,
            message: if lang.is_pt() {
                format!("Pasta original do save aberta no Explorer: {}", target_path)
            } else {
                format!("Original save folder opened in Explorer: {}", target_path)
            },
        }
    })
    .await
    .unwrap_or_else(|e| OperationResult {
        success: false,
        message: if fallback_lang.is_pt() {
            format!("Erro interno ao abrir pasta original do save: {}", e)
        } else {
            format!("Internal error opening original save folder: {}", e)
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "chronokeep_save_location_{}_{}_{}",
            tag,
            std::process::id(),
            nanos
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn make_test_env(root: &Path) -> OsFolderEnv {
        let profile = root.join("user_profile");
        let docs = profile.join("Documents");
        let local_app = profile.join("AppData").join("Local");
        let roaming_app = profile.join("AppData").join("Roaming");
        let saved_games = profile.join("Saved Games");
        let program_data = root.join("ProgramData");
        for d in [
            &profile,
            &docs,
            &local_app,
            &roaming_app,
            &saved_games,
            &program_data,
        ] {
            let _ = fs::create_dir_all(d);
        }
        OsFolderEnv {
            user_profile: Some(profile),
            local_app_data: Some(local_app),
            roaming_app_data: Some(roaming_app),
            program_data: Some(program_data),
            documents_dir: Some(docs),
            saved_games_dir: Some(saved_games),
            one_drive_documents_dir: None,
        }
    }

    fn write_acf(lib_dir: &Path, app_id: u32, name: &str) {
        let steamapps = lib_dir.join("steamapps");
        fs::create_dir_all(&steamapps).unwrap();
        let acf = format!(
            "\"AppState\"\n{{\n\t\"appid\"\t\t\"{}\"\n\t\"name\"\t\t\"{}\"\n\t\"StateFlags\"\t\t\"4\"\n}}\n",
            app_id, name
        );
        fs::write(steamapps.join(format!("appmanifest_{}.acf", app_id)), acf).unwrap();
    }

    fn write_libraryfolders_vdf(steam_dir: &Path, secondary_lib: &Path) {
        let steamapps = steam_dir.join("steamapps");
        fs::create_dir_all(&steamapps).unwrap();
        let escaped = secondary_lib.to_string_lossy().replace('\\', "\\\\");
        let vdf = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
            escaped
        );
        fs::write(steamapps.join("libraryfolders.vdf"), vdf).unwrap();
    }

    fn write_manifest(
        vault_dir: &Path,
        account_id: u32,
        app_id: u32,
        cn: u64,
        default_token: &str,
        files: &[(&str, &str, u64)],
    ) {
        let app_dir = vault_dir
            .join(account_id.to_string())
            .join(app_id.to_string());
        fs::create_dir_all(&app_dir).unwrap();
        let mut lines = vec![
            "# cr-clone vault manifest v1".to_string(),
            format!("META\t{}\t100\t{}", cn, default_token),
        ];
        for (fname, tok, size) in files {
            lines.push(format!(
                "FILE\t{}\t{}\t0102030405060708090a0b0c0d0e0f1011121314\t1700000000\t{}\t4294967295",
                fname, tok, size
            ));
        }
        fs::write(app_dir.join("manifest.tsv"), lines.join("\n") + "\n").unwrap();
    }

    // S-1 (AC-01, AC-03): uninstalled_game vs pending_migration vs installed+synced excluded
    #[test]
    fn test_scan_orphans_classifies_uninstalled_pending_and_excludes_installed_synced() {
        let root = make_temp_test_dir("s1_classify");
        let steam_dir = root.join("steam");
        let secondary_lib = root.join("lib2");
        let vault_dir = root.join("vault");
        let env = make_test_env(&root);
        let acct = 111111u32;

        fs::create_dir_all(&steam_dir).unwrap();
        fs::create_dir_all(&secondary_lib).unwrap();
        fs::create_dir_all(&vault_dir).unwrap();
        write_libraryfolders_vdf(&steam_dir, &secondary_lib);

        // (a) Uninstalled game 400001 with local save in userdata AND manifest (even if in_cloud=true, still uninstalled!)
        let uninst_remote = steam_dir.join("userdata").join(acct.to_string()).join("400001").join("remote");
        fs::create_dir_all(&uninst_remote).unwrap();
        fs::write(uninst_remote.join("slot0.sav"), vec![1u8; 64]).unwrap();

        // (b) Installed game 400002 (on secondary library!) with local save NOT in cloud -> pending_migration
        write_acf(&secondary_lib, 400002, "Installed Pending Game");
        let pending_remote = steam_dir.join("userdata").join(acct.to_string()).join("400002").join("remote");
        fs::create_dir_all(&pending_remote).unwrap();
        fs::write(pending_remote.join("progress.sav"), vec![2u8; 128]).unwrap();

        // (c) Installed game 400003 (on primary library) with vault manifest cn > 0 -> EXCLUDED
        write_acf(&steam_dir, 400003, "Installed Synced Game");
        let synced_remote = steam_dir.join("userdata").join(acct.to_string()).join("400003").join("remote");
        fs::create_dir_all(&synced_remote).unwrap();
        fs::write(synced_remote.join("synced.sav"), vec![3u8; 32]).unwrap();
        let synced_vault_files = vault_dir.join(acct.to_string()).join("400003").join("files");
        fs::create_dir_all(&synced_vault_files).unwrap();
        fs::write(synced_vault_files.join("synced.sav"), vec![3u8; 32]).unwrap();
        write_manifest(&vault_dir, acct, 400003, 5, "", &[("synced.sav", "", 32)]);

        let items = scan_orphan_saves_with_env(&steam_dir, &vault_dir, &env);

        assert_eq!(items.len(), 2, "expected only uninstalled + pending_migration items");
        // Uninstalled comes first
        assert_eq!(items[0].app_id, 400001);
        assert_eq!(items[0].is_installed, false);
        assert_eq!(items[0].orphan_reason, "uninstalled_game");
        assert_eq!(items[0].account_id, acct);
        assert_eq!(items[0].file_count, 1);
        assert_eq!(items[0].total_bytes, 64);

        assert_eq!(items[1].app_id, 400002);
        assert_eq!(items[1].is_installed, true);
        assert_eq!(items[1].orphan_reason, "pending_migration");
        assert_eq!(items[1].name, "Installed Pending Game");

        assert!(
            !items.iter().any(|i| i.app_id == 400003),
            "installed synced game must NOT appear in orphaned saves"
        );

        let _ = fs::remove_dir_all(&root);
    }

    // S-2 (AC-02): multi-source consolidation without duplicate rows or double-counted files
    #[test]
    fn test_scan_orphans_consolidates_multi_source_without_duplicates() {
        let root = make_temp_test_dir("s2_consolidate");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let env = make_test_env(&root);
        let acct = 123456u32;
        let app_id = 400010u32;

        let remote_dir = steam_dir.join("userdata").join(acct.to_string()).join(app_id.to_string()).join("remote");
        fs::create_dir_all(&remote_dir).unwrap();
        fs::write(remote_dir.join("save1.dat"), vec![0xAAu8; 100]).unwrap();

        let vault_files = vault_dir.join(acct.to_string()).join(app_id.to_string()).join("files");
        fs::create_dir_all(&vault_files).unwrap();
        fs::write(vault_files.join("save1.dat"), vec![0xAAu8; 100]).unwrap();
        fs::write(vault_files.join("save2.dat"), vec![0xBBu8; 50]).unwrap();

        let items = scan_orphan_saves_with_env(&steam_dir, &vault_dir, &env);
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.app_id, app_id);
        assert_eq!(item.account_id, acct);
        assert_eq!(item.file_count, 2);
        assert_eq!(item.total_bytes, 150);
        assert_eq!(item.source, "steam_vault");
        assert_eq!(
            item.local_sources,
            vec!["steam_userdata".to_string(), "vault_local".to_string()]
        );
        assert_eq!(item.orphan_reason, "uninstalled_game");
        assert!(item.original_save_exists);

        let _ = fs::remove_dir_all(&root);
    }

    // S-3 (AC-01, AC-07, AC-10): AutoCloud disk detection + strict R04 isolation from userdata/remote
    #[test]
    fn test_scan_orphans_autocloud_disk_and_vault_isolation_r04() {
        let root = make_temp_test_dir("s3_autocloud_r04");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let env = make_test_env(&root);
        let acct = 555555u32;
        let app_id = 400020u32;

        // Real AutoCloud file in Documents/MyGame/slot1.sav
        let docs_game = env.documents_dir.as_ref().unwrap().join("MyGame");
        fs::create_dir_all(&docs_game).unwrap();
        fs::write(docs_game.join("slot1.sav"), vec![7u8; 200]).unwrap();

        // Vault manifest references %WinMyDocuments%
        write_manifest(
            &vault_dir,
            acct,
            app_id,
            2,
            "%WinMyDocuments%",
            &[("MyGame/slot1.sav", "%WinMyDocuments%", 200)],
        );

        // Stale/improper file inside userdata/remote MUST be ignored for AutoCloud games (R04)
        let stale_remote = steam_dir.join("userdata").join(acct.to_string()).join(app_id.to_string()).join("remote");
        fs::create_dir_all(&stale_remote).unwrap();
        fs::write(stale_remote.join("stale.sav"), vec![9u8; 999]).unwrap();

        let items = scan_orphan_saves_with_env(&steam_dir, &vault_dir, &env);
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.source, "autocloud");
        assert_eq!(item.local_sources, vec!["autocloud".to_string()]);
        assert_eq!(item.file_count, 1);
        assert_eq!(item.total_bytes, 200);
        assert!(item.original_save_exists);
        assert_eq!(item.original_save_kind, "autocloud");
        assert_eq!(
            item.original_save_path.as_deref(),
            Some(docs_game.to_string_lossy().as_ref())
        );

        let _ = fs::remove_dir_all(&root);
    }

    // S-4 (AC-07 + Edge Cases): LCA across nested AutoCloud subfolders + duplicated token sanitization
    #[test]
    fn test_resolve_original_save_autocloud_lca_subfolders_and_duplicate_tokens() {
        let root = make_temp_test_dir("s4_lca_tokens");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let env = make_test_env(&root);
        let acct = 666666u32;
        let app_id = 400030u32;

        let docs = env.documents_dir.as_ref().unwrap();
        let game_root = docs.join("MeuJogo");
        let slot1 = game_root.join("Slot1");
        let slot2 = game_root.join("Slot2");
        fs::create_dir_all(&slot1).unwrap();
        fs::create_dir_all(&slot2).unwrap();
        fs::write(slot1.join("a.sav"), b"slot1").unwrap();
        fs::write(slot2.join("b.sav"), b"slot2").unwrap();

        // Manifest with duplicated root token in filename and token column
        write_manifest(
            &vault_dir,
            acct,
            app_id,
            3,
            "%WinMyDocuments%%WinMyDocuments%",
            &[
                ("%WinMyDocuments%%WinMyDocuments%MeuJogo/Slot1/a.sav", "", 5),
                ("%WinMyDocuments%MeuJogo/Slot2/b.sav", "%WinMyDocuments%%WinMyDocuments%", 5),
            ],
        );

        let loc = resolve_original_save_location_with_env(
            app_id,
            Some(acct),
            &steam_dir,
            &vault_dir,
            &env,
            true,
        );

        assert!(loc.exists);
        assert_eq!(loc.kind, "autocloud");
        assert_eq!(loc.status, "found");
        assert_eq!(
            loc.path.as_deref(),
            Some(game_root.to_string_lossy().as_ref()),
            "LCA must resolve to Documents/MeuJogo (neither Documents/ nor Slot1)"
        );

        let _ = fs::remove_dir_all(&root);
    }

    // S-5 (AC-07, AC-09, AC-10): missing AutoCloud folder never falls back to userdata/remote or Documents/
    #[test]
    fn test_resolve_original_save_autocloud_missing_never_falls_back_to_userdata_or_generic_root() {
        let root = make_temp_test_dir("s5_autocloud_missing");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let env = make_test_env(&root);
        let acct = 777777u32;
        let app_id = 400040u32;

        // Vault copy exists, AutoCloud folder Documents/RemovedGame does NOT exist
        let vault_files = vault_dir.join(acct.to_string()).join(app_id.to_string()).join("files");
        fs::create_dir_all(&vault_files).unwrap();
        fs::write(vault_files.join("RemovedGame_save.bin"), b"vault_copy").unwrap();
        write_manifest(
            &vault_dir,
            acct,
            app_id,
            4,
            "%WinMyDocuments%",
            &[("RemovedGame/save.bin", "%WinMyDocuments%", 10)],
        );

        // Even if userdata/remote exists with stale files, R04 forbids falling back to it
        let stale_remote = steam_dir.join("userdata").join(acct.to_string()).join(app_id.to_string()).join("remote");
        fs::create_dir_all(&stale_remote).unwrap();
        fs::write(stale_remote.join("stale.bin"), b"stale").unwrap();

        let loc = resolve_original_save_location_with_env(
            app_id,
            Some(acct),
            &steam_dir,
            &vault_dir,
            &env,
            true,
        );

        assert!(!loc.exists);
        assert_eq!(loc.kind, "autocloud");
        assert_eq!(loc.status, "vault_only");
        assert_eq!(loc.path, None);

        let _ = fs::remove_dir_all(&root);
    }

    // S-6 (AC-10 + Edge Case): system AppIDs (0, 7, 760, 241100, 241300) and empty folders excluded
    #[test]
    fn test_scan_orphans_filters_system_appids_and_empty_folders() {
        let root = make_temp_test_dir("s6_sys_empty");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let env = make_test_env(&root);
        let acct = 888888u32;

        for sys_id in [0u32, 7, 760, 241100, 241300] {
            let remote = steam_dir
                .join("userdata")
                .join(acct.to_string())
                .join(sys_id.to_string())
                .join("remote");
            fs::create_dir_all(&remote).unwrap();
            fs::write(remote.join("sys.dat"), b"system").unwrap();

            let loc = resolve_original_save_location_with_env(
                sys_id,
                Some(acct),
                &steam_dir,
                &vault_dir,
                &env,
                true,
            );
            assert!(!loc.exists);
            assert_eq!(loc.status, "system_app");
        }

        // Empty folder (0 files) for uninstalled game 999001
        let empty_remote = steam_dir
            .join("userdata")
            .join(acct.to_string())
            .join("999001")
            .join("remote");
        fs::create_dir_all(&empty_remote).unwrap();

        let items = scan_orphan_saves_with_env(&steam_dir, &vault_dir, &env);
        assert!(
            items.is_empty(),
            "system AppIDs and empty directories must not produce orphaned save entries, got: {:?}",
            items.iter().map(|i| i.app_id).collect::<Vec<_>>()
        );

        let _ = fs::remove_dir_all(&root);
    }

    // S-7 (AC-01, AC-08 + Edge Case): multi-account strict vs non-strict resolution
    #[test]
    fn test_multi_account_strict_vs_non_strict_resolution() {
        let root = make_temp_test_dir("s7_multi_acct");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let env = make_test_env(&root);
        let acct1 = 111111u32;
        let acct2 = 222222u32;
        let app_id = 400050u32;

        let remote1 = steam_dir.join("userdata").join(acct1.to_string()).join(app_id.to_string()).join("remote");
        let remote2 = steam_dir.join("userdata").join(acct2.to_string()).join(app_id.to_string()).join("remote");
        fs::create_dir_all(&remote1).unwrap();
        fs::create_dir_all(&remote2).unwrap();
        fs::write(remote1.join("a1.sav"), b"acct1").unwrap();
        fs::write(remote2.join("a2.sav"), b"acct2data").unwrap();

        let items = scan_orphan_saves_with_env(&steam_dir, &vault_dir, &env);
        assert_eq!(items.len(), 2);
        let item1 = items.iter().find(|i| i.account_id == acct1).unwrap();
        let item2 = items.iter().find(|i| i.account_id == acct2).unwrap();
        assert_eq!(item1.original_save_path.as_deref(), Some(remote1.to_string_lossy().as_ref()));
        assert_eq!(item2.original_save_path.as_deref(), Some(remote2.to_string_lossy().as_ref()));

        // Remove acct1 remote folder: strict=true for acct1 returns exists=false; strict=false falls back to acct2
        fs::remove_dir_all(&remote1).unwrap();

        let strict_res = resolve_original_save_location_with_env(
            app_id,
            Some(acct1),
            &steam_dir,
            &vault_dir,
            &env,
            true,
        );
        assert!(!strict_res.exists);
        assert_eq!(strict_res.account_id, acct1);

        let non_strict_res = resolve_original_save_location_with_env(
            app_id,
            Some(acct1),
            &steam_dir,
            &vault_dir,
            &env,
            false,
        );
        assert!(non_strict_res.exists);
        assert_eq!(non_strict_res.account_id, acct2);
        assert_eq!(
            non_strict_res.path.as_deref(),
            Some(remote2.to_string_lossy().as_ref())
        );

        let _ = fs::remove_dir_all(&root);
    }

    // S-8 (AC-03 + Edge Case): uninstalling or reinstalling updates classification immediately
    #[test]
    fn test_reinstall_or_uninstall_changes_orphan_classification_immediately() {
        let root = make_temp_test_dir("s8_reinstall");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let env = make_test_env(&root);
        let acct = 333333u32;
        let app_id = 400060u32;

        let vault_files = vault_dir.join(acct.to_string()).join(app_id.to_string()).join("files");
        fs::create_dir_all(&vault_files).unwrap();
        fs::write(vault_files.join("hero.sav"), b"hero_save").unwrap();
        write_manifest(&vault_dir, acct, app_id, 3, "", &[("hero.sav", "", 9)]);

        // Initially not installed -> listed as uninstalled_game
        let before = scan_orphan_saves_with_env(&steam_dir, &vault_dir, &env);
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].orphan_reason, "uninstalled_game");
        assert!(!before[0].is_installed);

        // Reinstall game (create appmanifest) -> now installed & in_cloud -> excluded from orphans
        write_acf(&steam_dir, app_id, "Reinstalled Hero");
        let after_install = scan_orphan_saves_with_env(&steam_dir, &vault_dir, &env);
        assert!(
            after_install.is_empty(),
            "reinstalled synced game must immediately stop being listed as uninstalled_game"
        );

        // Uninstall game (remove appmanifest) -> immediately returns as uninstalled_game
        fs::remove_file(
            steam_dir
                .join("steamapps")
                .join(format!("appmanifest_{}.acf", app_id)),
        )
        .unwrap();
        let after_uninstall = scan_orphan_saves_with_env(&steam_dir, &vault_dir, &env);
        assert_eq!(after_uninstall.len(), 1);
        assert_eq!(after_uninstall[0].orphan_reason, "uninstalled_game");

        let _ = fs::remove_dir_all(&root);
    }

    // S-9 (AC-07): remotecache.vdf token resolution without Vault manifest.tsv
    #[test]
    fn test_resolve_original_save_remotecache_vdf_tokens() {
        let root = make_temp_test_dir("s9_remotecache");
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let env = make_test_env(&root);
        let acct = 444444u32;

        // App 1: root "3" -> %WinAppDataLocal%
        let app1 = 400071u32;
        let local_game = env.local_app_data.as_ref().unwrap().join("StudioA").join("Saves");
        fs::create_dir_all(&local_game).unwrap();
        fs::write(local_game.join("profile.sav"), b"local_profile").unwrap();
        let app1_ud = steam_dir.join("userdata").join(acct.to_string()).join(app1.to_string());
        fs::create_dir_all(&app1_ud).unwrap();
        fs::write(
            app1_ud.join("remotecache.vdf"),
            format!(
                "\"{}\"\n{{\n\t\"ChangeNumber\"\t\t\"10\"\n\t\"StudioA/Saves/profile.sav\"\n\t{{\n\t\t\"root\"\t\t\"3\"\n\t\t\"size\"\t\t\"13\"\n\t}}\n}}\n",
                app1
            ),
        )
        .unwrap();

        let loc1 = resolve_original_save_location_with_env(
            app1,
            Some(acct),
            &steam_dir,
            &vault_dir,
            &env,
            true,
        );
        assert!(loc1.exists);
        assert_eq!(loc1.kind, "autocloud");
        assert_eq!(loc1.root_token.as_deref(), Some("%WinAppDataLocal%"));
        assert_eq!(
            loc1.path.as_deref(),
            Some(local_game.to_string_lossy().as_ref())
        );

        // App 2: root "9" -> %WinSavedGames%
        let app2 = 400072u32;
        let saved_game = env.saved_games_dir.as_ref().unwrap().join("StudioB");
        fs::create_dir_all(&saved_game).unwrap();
        fs::write(saved_game.join("slot.bin"), b"saved_games_slot").unwrap();
        let app2_ud = steam_dir.join("userdata").join(acct.to_string()).join(app2.to_string());
        fs::create_dir_all(&app2_ud).unwrap();
        fs::write(
            app2_ud.join("remotecache.vdf"),
            format!(
                "\"{}\"\n{{\n\t\"ChangeNumber\"\t\t\"4\"\n\t\"StudioB/slot.bin\"\n\t{{\n\t\t\"root\"\t\t\"9\"\n\t\t\"size\"\t\t\"16\"\n\t}}\n}}\n",
                app2
            ),
        )
        .unwrap();

        let loc2 = resolve_original_save_location_with_env(
            app2,
            Some(acct),
            &steam_dir,
            &vault_dir,
            &env,
            true,
        );
        assert!(loc2.exists);
        assert_eq!(loc2.kind, "autocloud");
        assert_eq!(loc2.root_token.as_deref(), Some("%WinSavedGames%"));
        assert_eq!(
            loc2.path.as_deref(),
            Some(saved_game.to_string_lossy().as_ref())
        );

        let _ = fs::remove_dir_all(&root);
    }
}
