#![allow(dead_code)]
//! Local save scanner and Google Drive batch upload orchestrator.

use crate::win32::*;
use cr_common::fs_utils::{collect_files_recursive, format_size};
use cr_common::gdrive::{
    get_cached_folder_entry, invalidate_cached_folder_by_id, refresh_access_token, DriveClient,
    DriveError, DriveFileItem, DriveRequestOptions,
};
use cr_common::gdrive_rate_limit;
use cr_common::http::to_wide;
use cr_common::manifest::{parse_manifest, serialize_manifest, ManifestData, ManifestFileRecord};
use cr_proto::cloud_messages::split_root_token;
use cr_proto::sha1::sha1_digest;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Debug)]
pub struct OrphanGameItem {
    pub account_id: u32,
    pub app_id: u32,
    pub file_count: usize,
    pub total_bytes: u64,
    pub source: String,
    pub files: Vec<(String, PathBuf)>,
}

pub static SCANNED_ORPHANS: Mutex<Vec<OrphanGameItem>> = Mutex::new(Vec::new());

fn ensure_gui_app_folder(
    client: &DriveClient,
    token: &str,
    account_id: u32,
    app_id: u32,
    opts: DriveRequestOptions,
) -> Result<String, DriveError> {
    let root_id = client.find_or_create_drive_folder_detailed(token, "ChronoKeep", None, opts)?;
    let acct_str = account_id.to_string();
    let acct_id = match client.find_or_create_drive_folder_detailed(
        token,
        &acct_str,
        Some(&root_id),
        opts,
    ) {
        Ok(id) => id,
        Err(DriveError::NotFound { .. }) => {
            invalidate_cached_folder_by_id(&root_id);
            let fresh_root =
                client.find_or_create_drive_folder_detailed(token, "ChronoKeep", None, opts)?;
            client.find_or_create_drive_folder_detailed(token, &acct_str, Some(&fresh_root), opts)?
        }
        Err(e) => return Err(e),
    };
    let app_str = app_id.to_string();
    match client.find_or_create_drive_folder_detailed(token, &app_str, Some(&acct_id), opts) {
        Ok(id) => Ok(id),
        Err(DriveError::NotFound { .. }) => {
            invalidate_cached_folder_by_id(&acct_id);
            let fresh_acct = client.find_or_create_drive_folder_detailed(
                token,
                &acct_str,
                Some(&root_id),
                opts,
            )?;
            client.find_or_create_drive_folder_detailed(token, &app_str, Some(&fresh_acct), opts)
        }
        Err(e) => Err(e),
    }
}

#[allow(clippy::type_complexity)]
fn prepare_gui_bfs_dirs_and_snapshots(
    client: &DriveClient,
    token: &str,
    app_folder_id: &str,
    rel_names: &[String],
    opts: DriveRequestOptions,
) -> Result<(HashMap<String, String>, HashMap<String, HashMap<String, DriveFileItem>>), DriveError>
{
    let mut dir_ids: HashMap<String, String> = HashMap::new();
    dir_ids.insert(String::new(), app_folder_id.to_string());

    let mut levels: BTreeMap<usize, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    let mut dir_file_counts: HashMap<String, usize> = HashMap::new();

    for rel in rel_names {
        let norm = rel.replace('\\', "/");
        let parts: Vec<&str> = norm.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let dir_segs = &parts[..parts.len() - 1];
        *dir_file_counts.entry(dir_segs.join("/")).or_insert(0) += 1;

        for depth in 0..dir_segs.len() {
            let parent_rel = if depth == 0 {
                String::new()
            } else {
                dir_segs[..depth].join("/")
            };
            levels
                .entry(depth)
                .or_default()
                .entry(parent_rel)
                .or_default()
                .insert(dir_segs[depth].to_string());
        }
    }

    for (_depth, parent_map) in levels {
        for (parent_rel, child_names) in parent_map {
            let Some(parent_id) = dir_ids.get(&parent_rel).cloned() else {
                continue;
            };
            let mut missing = Vec::new();
            for child in &child_names {
                let child_rel = if parent_rel.is_empty() {
                    child.clone()
                } else {
                    format!("{}/{}", parent_rel, child)
                };
                if let Some(cached) = get_cached_folder_entry(Some(&parent_id), child) {
                    dir_ids.insert(child_rel, cached);
                } else {
                    missing.push(child.clone());
                }
            }
            if !missing.is_empty() {
                let existing = client.list_drive_folders_detailed(token, &parent_id, opts)?;
                let mut by_name: HashMap<String, String> = HashMap::with_capacity(existing.len());
                for sub in existing {
                    by_name.entry(sub.name).or_insert(sub.id);
                }
                for child in missing {
                    let child_rel = if parent_rel.is_empty() {
                        child.clone()
                    } else {
                        format!("{}/{}", parent_rel, child)
                    };
                    if let Some(found) = by_name.get(&child) {
                        dir_ids.insert(child_rel, found.clone());
                    } else {
                        let created = client.find_or_create_drive_folder_detailed(
                            token,
                            &child,
                            Some(&parent_id),
                            opts,
                        )?;
                        dir_ids.insert(child_rel, created);
                    }
                }
            }
        }
    }

    let mut snapshots: HashMap<String, HashMap<String, DriveFileItem>> = HashMap::new();
    for (dir_rel, count) in dir_file_counts {
        if count >= 2 {
            if let Some(folder_id) = dir_ids.get(&dir_rel) {
                if !snapshots.contains_key(folder_id) {
                    let items = client.list_drive_files_detailed(token, folder_id, opts, false)?;
                    let mut snap = HashMap::new();
                    for it in items {
                        if it.mime_type != "application/vnd.google-apps.folder" {
                            snap.insert(it.name.clone(), it);
                        }
                    }
                    snapshots.insert(folder_id.clone(), snap);
                }
            }
        }
    }

    Ok((dir_ids, snapshots))
}

pub(crate) fn sync_orphan_file_to_drive_with_retry(
    token: &str,
    account_id: u32,
    app_id: u32,
    rel_filename: &str,
    data: &[u8],
) -> bool {
    let client = DriveClient::with_source("gui");
    let opts = DriveRequestOptions::background(25_000);
    let Ok(app_folder_id) = ensure_gui_app_folder(&client, token, account_id, app_id, opts) else {
        return false;
    };
    let normalized = rel_filename.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return false;
    }
    let mut parent_id = app_folder_id;
    for sub in &parts[..parts.len() - 1] {
        match client.find_or_create_drive_folder_detailed(token, sub, Some(&parent_id), opts) {
            Ok(next_id) => parent_id = next_id,
            Err(_) => return false,
        }
    }
    let leaf_name = parts[parts.len() - 1];
    client
        .upload_file_detailed(token, &parent_id, leaf_name, data, None)
        .is_ok()
}

pub unsafe fn on_scan_orphans(hwnd: HWND) {
    let steam_dir_str = get_control_text(hwnd, ID_EDIT_STEAM);
    let vault_dir_str = get_control_text(hwnd, ID_EDIT_VAULT);
    let steam_dir = Path::new(&steam_dir_str);
    let vault_dir = Path::new(&vault_dir_str);

    let h_status = GetDlgItem(hwnd, ID_LBL_ORPHANS_STATUS as i32);
    if h_status != 0 {
        SetWindowTextW(h_status, to_wide("Escaneando pastas de saves locais no PC...").as_ptr());
    }

    let mut map: BTreeMap<(u32, u32), OrphanGameItem> = BTreeMap::new();

    // 1. Escanear Steam userdata
    let userdata_dir = steam_dir.join("userdata");
    if userdata_dir.exists() {
        if let Ok(acct_entries) = fs::read_dir(&userdata_dir) {
            for acct_entry in acct_entries.flatten() {
                let acct_path = acct_entry.path();
                if !acct_path.is_dir() {
                    continue;
                }
                let Some(acct_name) = acct_path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Ok(acct_id) = acct_name.parse::<u32>() else {
                    continue;
                };
                if acct_id == 0 {
                    continue;
                }

                if let Ok(app_entries) = fs::read_dir(&acct_path) {
                    for app_entry in app_entries.flatten() {
                        let app_path = app_entry.path();
                        if !app_path.is_dir() {
                            continue;
                        }
                        let Some(app_name) = app_path.file_name().and_then(|n| n.to_str()) else {
                            continue;
                        };
                        let Ok(app_id) = app_name.parse::<u32>() else {
                            continue;
                        };
                        if app_id == 0 || app_id == 7 || app_id == 760 || app_id == 241100 {
                            continue;
                        }

                        let remote_dir = app_path.join("remote");
                        if !remote_dir.exists() {
                            continue;
                        }

                        let mut found = Vec::new();
                        collect_files_recursive(&remote_dir, &remote_dir, &mut found);
                        let valid_files: Vec<(String, PathBuf)> = found
                            .into_iter()
                            .filter(|(rel, _)| {
                                let l = rel.to_lowercase();
                                !l.starts_with('.') && !l.ends_with(".tmp") && !l.contains(".cloudredirect")
                            })
                            .collect();

                        if !valid_files.is_empty() {
                            let entry = map.entry((acct_id, app_id)).or_insert_with(|| OrphanGameItem {
                                account_id: acct_id,
                                app_id,
                                file_count: 0,
                                total_bytes: 0,
                                source: "userdata".to_string(),
                                files: Vec::new(),
                            });
                            for (rel, path) in valid_files {
                                if !entry.files.iter().any(|(r, _)| r == &rel) {
                                    if let Ok(meta) = fs::metadata(&path) {
                                        entry.total_bytes += meta.len();
                                    }
                                    entry.files.push((rel, path));
                                }
                            }
                            entry.file_count = entry.files.len();
                        }
                    }
                }
            }
        }
    }

    // 2. Escanear Vault local
    if vault_dir.exists() {
        if let Ok(acct_entries) = fs::read_dir(vault_dir) {
            for acct_entry in acct_entries.flatten() {
                let acct_path = acct_entry.path();
                if !acct_path.is_dir() {
                    continue;
                }
                let Some(acct_name) = acct_path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Ok(acct_id) = acct_name.parse::<u32>() else {
                    continue;
                };

                if let Ok(app_entries) = fs::read_dir(&acct_path) {
                    for app_entry in app_entries.flatten() {
                        let app_path = app_entry.path();
                        if !app_path.is_dir() {
                            continue;
                        }
                        let Some(app_name) = app_path.file_name().and_then(|n| n.to_str()) else {
                            continue;
                        };
                        let Ok(app_id) = app_name.parse::<u32>() else {
                            continue;
                        };
                        if app_id == 0 || app_id == 7 || app_id == 760 || app_id == 241100 {
                            continue;
                        }

                        let files_dir = app_path.join("files");
                        if !files_dir.exists() {
                            continue;
                        }

                        let mut found = Vec::new();
                        collect_files_recursive(&files_dir, &files_dir, &mut found);
                        let valid_files: Vec<(String, PathBuf)> = found
                            .into_iter()
                            .filter(|(rel, _)| {
                                let l = rel.to_lowercase();
                                !l.starts_with('.') && !l.ends_with(".tmp") && !l.contains(".cloudredirect") && l != "manifest.tsv"
                            })
                            .collect();

                        if !valid_files.is_empty() {
                            let entry = map.entry((acct_id, app_id)).or_insert_with(|| OrphanGameItem {
                                account_id: acct_id,
                                app_id,
                                file_count: 0,
                                total_bytes: 0,
                                source: "Vault".to_string(),
                                files: Vec::new(),
                            });
                            for (rel, path) in valid_files {
                                if !entry.files.iter().any(|(r, _)| r == &rel) {
                                    if let Ok(meta) = fs::metadata(&path) {
                                        entry.total_bytes += meta.len();
                                    }
                                    entry.files.push((rel, path));
                                }
                            }
                            entry.file_count = entry.files.len();
                        }
                    }
                }
            }
        }
    }

    let items: Vec<OrphanGameItem> = map.into_values().collect();
    let count = items.len();
    if let Ok(mut guard) = SCANNED_ORPHANS.lock() {
        *guard = items.clone();
    }

    let h_list = GetDlgItem(hwnd, ID_LIST_ORPHANS as i32);
    if h_list != 0 {
        SendMessageW(h_list, LB_RESETCONTENT, 0, 0);
        for item in &items {
            let line = format!(
                "AppID: {:<8} | {:>2} arquivo(s) ({:>8}) | Conta: {:<9} | Local: {}",
                item.app_id,
                item.file_count,
                format_size(item.total_bytes),
                item.account_id,
                item.source
            );
            SendMessageW(h_list, LB_ADDSTRING, 0, to_wide(&line).as_ptr() as LPARAM);
        }
        SendMessageW(h_list, LB_SETSEL, 1, -1);
    }

    if h_status != 0 {
        let msg = format!(
            "{} jogos com saves locais encontrados no PC. Todos selecionados para envio.",
            count
        );
        SetWindowTextW(h_status, to_wide(&msg).as_ptr());
    }
}

pub unsafe fn on_select_all(hwnd: HWND, select: bool) {
    let h_list = GetDlgItem(hwnd, ID_LIST_ORPHANS as i32);
    if h_list != 0 {
        SendMessageW(h_list, LB_SETSEL, if select { 1 } else { 0 }, -1);
    }
    let h_status = GetDlgItem(hwnd, ID_LBL_ORPHANS_STATUS as i32);
    if h_status != 0 {
        let count = SCANNED_ORPHANS.lock().map(|g| g.len()).unwrap_or(0);
        let msg = if select {
            format!("Todos os {} jogos foram marcados.", count)
        } else {
            "Nenhum jogo selecionado. Clique na lista para selecionar ou em 'Marcar Todos'.".to_string()
        };
        SetWindowTextW(h_status, to_wide(&msg).as_ptr());
    }
}

pub unsafe fn on_upload_orphans(hwnd: HWND) {
    let steam_dir_str = get_control_text(hwnd, ID_EDIT_STEAM);
    let vault_dir_str = get_control_text(hwnd, ID_EDIT_VAULT);
    let steam_dir = PathBuf::from(&steam_dir_str);
    let vault_dir = PathBuf::from(&vault_dir_str);

    let mut token_path = steam_dir.join("chronokeep_gdrive.json");
    if !token_path.exists() {
        if let Ok(cur) = env::current_exe() {
            if let Some(parent) = cur.parent() {
                let cand = parent.join("chronokeep_gdrive.json");
                if cand.exists() {
                    token_path = cand;
                }
            }
        }
    }

    if !token_path.exists() {
        let msg = to_wide(
            "Conta Google Drive nao conectada!\r\n\r\n\
             Por favor, volte para a aba '1. Configuracao & Instalacao' e conecte a sua conta Google antes de enviar os saves.",
        );
        let cap = to_wide("Google Drive Desconectado");
        MessageBoxW(hwnd, msg.as_ptr(), cap.as_ptr(), MB_OK | MB_ICONWARNING);
        return;
    }

    let h_list = GetDlgItem(hwnd, ID_LIST_ORPHANS as i32);
    if h_list == 0 {
        return;
    }
    let sel_count = SendMessageW(h_list, LB_GETSELCOUNT, 0, 0);
    if sel_count <= 0 {
        let msg = to_wide("Nenhum jogo selecionado na lista para envio.");
        let cap = to_wide("Aviso");
        MessageBoxW(hwnd, msg.as_ptr(), cap.as_ptr(), MB_OK | MB_ICONWARNING);
        return;
    }

    let mut indices: Vec<i32> = vec![0; sel_count as usize];
    SendMessageW(h_list, LB_GETSELITEMS, sel_count as WPARAM, indices.as_mut_ptr() as LPARAM);

    let all_scanned = match SCANNED_ORPHANS.lock() {
        Ok(guard) => guard.clone(),
        Err(_) => return,
    };

    let mut selected_games = Vec::new();
    for &idx in &indices {
        if let Some(item) = all_scanned.get(idx as usize) {
            selected_games.push(item.clone());
        }
    }

    let h_status = GetDlgItem(hwnd, ID_LBL_ORPHANS_STATUS as i32);
    if h_status != 0 {
        SetWindowTextW(h_status, to_wide("Iniciando sincronizacao com o Google Drive...").as_ptr());
    }

    let hwnd_val = hwnd;
    std::thread::spawn(move || {
        let Some(token) = refresh_access_token(&token_path) else {
            unsafe {
                if h_status != 0 {
                    SetWindowTextW(h_status, to_wide("Erro ao renovar token de acesso do Google Drive.").as_ptr());
                }
                let msg = to_wide("Falha ao autenticar com o Google Drive. Refaca o login na Aba 1.");
                let cap = to_wide("Erro Google Drive");
                MessageBoxW(hwnd_val, msg.as_ptr(), cap.as_ptr(), MB_OK | MB_ICONERROR);
            }
            return;
        };

        let total_games = selected_games.len();
        let mut total_files_uploaded = 0;
        let mut success_games = 0;

        for (i, game) in selected_games.iter().enumerate() {
            unsafe {
                if h_status != 0 {
                    let msg = format!("Enviando AppID {} ({}/{})...", game.app_id, i + 1, total_games);
                    SetWindowTextW(h_status, to_wide(&msg).as_ptr());
                }
            }

            let manifest_file = vault_dir
                .join(game.account_id.to_string())
                .join(game.app_id.to_string())
                .join("manifest.tsv");
            let mut manifest_data = if let Ok(prev) = fs::read_to_string(&manifest_file) {
                parse_manifest(&prev)
            } else {
                ManifestData::default()
            };
            if manifest_data.change_number == 0 {
                manifest_data.change_number = 1;
            }

            let mut game_uploaded = 0usize;
            let mut game_failed = false;

            for (rel_name, full_path) in &game.files {
                let (root_token, clean_filename) = split_root_token(rel_name);
                if clean_filename.is_empty() {
                    continue;
                }

                if let Ok(bytes) = fs::read(full_path) {
                    // Salva copia local no Vault sempre com caminho canônico e sem token na pasta física
                    let vault_file = vault_dir
                        .join(game.account_id.to_string())
                        .join(game.app_id.to_string())
                        .join("files")
                        .join(&clean_filename);
                    if let Some(parent) = vault_file.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let _ = fs::write(&vault_file, &bytes);

                    let ok = sync_orphan_file_to_drive_with_retry(
                        &token,
                        game.account_id,
                        game.app_id,
                        &clean_filename,
                        &bytes,
                    );
                    if ok {
                        total_files_uploaded += 1;
                        game_uploaded += 1;
                    } else {
                        game_failed = true;
                        continue;
                    }

                    let sha = sha1_digest(&bytes);
                    let file_ts = fs::metadata(full_path)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);

                    let effective_token = if !root_token.is_empty() {
                        root_token
                    } else if let Some(existing) = manifest_data.files.get(&clean_filename) {
                        if !existing.root_token.is_empty() {
                            existing.root_token.clone()
                        } else {
                            manifest_data.default_root_token.clone()
                        }
                    } else {
                        manifest_data.default_root_token.clone()
                    };

                    manifest_data.files.insert(
                        clean_filename.clone(),
                        ManifestFileRecord {
                            filename: clean_filename,
                            root_token: effective_token,
                            sha1: sha,
                            timestamp: file_ts,
                            raw_size: bytes.len() as u64,
                            platforms_to_sync: 0xFFFF_FFFF,
                        },
                    );
                }
            }

            let manifest_content = serialize_manifest(&manifest_data);
            if let Some(parent) = manifest_file.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&manifest_file, manifest_content.as_bytes());

            if !game_failed && game_uploaded > 0 {
                if sync_orphan_file_to_drive_with_retry(
                    &token,
                    game.account_id,
                    game.app_id,
                    "manifest.tsv",
                    manifest_content.as_bytes(),
                ) {
                    success_games += 1;
                }
            }
        }

        unsafe {
            let done_text = format!(
                "Concluido com sucesso! {} jogos ({} arquivos) enviados ao Google Drive.",
                success_games, total_files_uploaded
            );
            if h_status != 0 {
                SetWindowTextW(h_status, to_wide(&done_text).as_ptr());
            }
            let cap = to_wide("Sincronizacao Concluida");
            MessageBoxW(hwnd_val, to_wide(&done_text).as_ptr(), cap.as_ptr(), MB_OK | MB_ICONINFORMATION);
        }
    });
}

pub fn find_or_create_gdrive_token_file(steam_dir: &Path) -> Option<PathBuf> {
    let cand1 = steam_dir.join("chronokeep_gdrive.json");
    if cand1.exists() {
        return Some(cand1);
    }
    if let Ok(cur) = env::current_exe() {
        if let Some(parent) = cur.parent() {
            let cand2 = parent.join("chronokeep_gdrive.json");
            if cand2.exists() {
                return Some(cand2);
            }
        }
    }
    let ini_path = steam_dir.join("chronokeep.ini");
    if let Ok(content) = fs::read_to_string(&ini_path) {
        for l in content.lines() {
            if let Some((k, v)) = l.trim().split_once('=') {
                if k.trim().eq_ignore_ascii_case("gdrive_refresh_token") && !v.trim().is_empty() {
                    let json = format!(r#"{{"refresh_token":"{}"}}"#, v.trim());
                    let _ = fs::write(&cand1, &json);
                    return Some(cand1);
                }
            }
        }
    }
    None
}

fn load_max_upload_mb(steam_dir: &Path) -> u64 {
    let ini_path = steam_dir.join("chronokeep.ini");
    if let Ok(content) = fs::read_to_string(&ini_path) {
        for line in content.lines() {
            if let Some((k, v)) = line.trim().split_once('=') {
                if k.trim().eq_ignore_ascii_case("max_upload_mb") {
                    if let Ok(mb) = v.trim().parse::<u64>() {
                        if mb > 0 {
                            return mb;
                        }
                    }
                }
            }
        }
    }
    512
}

/// Collects uploadable save files for `(account_id, app_id)` using an injectable `OsFolderEnv`.
/// Strictly read-only on original files and enforces AutoCloud isolation (R04):
/// - AutoCloud games read from their resolved OS AutoCloud directory + Local Vault, NEVER from `userdata/remote`.
/// - Standard Steam games read from `userdata/remote`, `userdata/files`, and Local Vault.
pub(crate) fn collect_uploadable_save_files_with_env(
    steam_dir: &Path,
    vault_dir: &Path,
    app_id: u32,
    account_id: u32,
    env: &crate::save_location::OsFolderEnv,
) -> Vec<(String, PathBuf)> {
    let mut files_to_sync: Vec<(String, PathBuf)> = Vec::new();
    let mut seen_clean_rel: std::collections::HashSet<String> = std::collections::HashSet::new();

    let mut push_unique = |rel_with_opt_token: String, path: PathBuf| {
        let (_, clean) = split_root_token(&rel_with_opt_token);
        if clean.is_empty() || crate::save_location::is_ignored_orphan_rel_path(&clean) {
            return;
        }
        let key = clean.to_ascii_lowercase();
        if seen_clean_rel.insert(key) {
            files_to_sync.push((rel_with_opt_token, path));
        }
    };

    let (is_autocloud, autocloud_files) =
        crate::save_location::collect_autocloud_files_for_app_with_env(
            account_id, app_id, steam_dir, vault_dir, env,
        );

    if is_autocloud {
        // Strict R04: AutoCloud games NEVER read stale copies from userdata/<acct>/<app>/remote
        for (root_token, clean_rel, full_path) in autocloud_files {
            push_unique(format!("{}{}", root_token, clean_rel), full_path);
        }
    } else {
        let userdata_app = steam_dir
            .join("userdata")
            .join(account_id.to_string())
            .join(app_id.to_string());

        if userdata_app.exists() {
            let remote_dir = userdata_app.join("remote");
            if remote_dir.exists() {
                let mut found = Vec::new();
                collect_files_recursive(&remote_dir, &remote_dir, &mut found);
                for (rel, p) in found {
                    let norm = rel.replace('\\', "/");
                    push_unique(norm, p);
                }
            }
            let files_dir = userdata_app.join("files");
            if files_dir.exists() {
                let mut found = Vec::new();
                collect_files_recursive(&files_dir, &files_dir, &mut found);
                for (rel, p) in found {
                    let norm = rel.replace('\\', "/");
                    push_unique(norm, p);
                }
            }
        }
    }

    let vault_app_files = vault_dir
        .join(account_id.to_string())
        .join(app_id.to_string())
        .join("files");
    if vault_app_files.exists() {
        let mut found = Vec::new();
        collect_files_recursive(&vault_app_files, &vault_app_files, &mut found);
        for (rel, p) in found {
            let norm = rel.replace('\\', "/");
            push_unique(norm, p);
        }
    }

    files_to_sync
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatsManualSyncResult {
    Uploaded,
    Unchanged,
    DeferredRateLimited,
    NoLocalData,
}

fn rate_limit_pause_error_msg(lang: crate::i18n::Lang, remaining_secs: u64) -> String {
    let secs = remaining_secs.max(1);
    if lang.is_pt() {
        format!(
            "O Google Drive solicitou uma pausa temporária por limite de taxa. Aguarde {}s antes de tentar sincronizar novamente.",
            secs
        )
    } else {
        format!(
            "Google Drive requested a temporary rate-limit pause. Please wait {}s before syncing again.",
            secs
        )
    }
}

fn stats_synced_digest_path(vault_dir: &Path, account_id: u32, app_id: u32) -> PathBuf {
    vault_dir
        .join(account_id.to_string())
        .join(app_id.to_string())
        .join("stats.synced.sha256")
}

fn load_stats_synced_digest(vault_dir: &Path, account_id: u32, app_id: u32) -> Option<String> {
    let raw = fs::read_to_string(stats_synced_digest_path(vault_dir, account_id, app_id)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn save_stats_synced_digest_atomic(vault_dir: &Path, account_id: u32, app_id: u32, digest: &str) {
    let path = stats_synced_digest_path(vault_dir, account_id, app_id);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("sha256.tmp");
    if fs::write(&tmp, digest.trim().as_bytes()).is_ok() {
        if fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&path);
            if fs::rename(&tmp, &path).is_err() {
                let _ = fs::remove_file(&tmp);
                let _ = fs::write(&path, digest.trim().as_bytes());
            }
        }
    } else {
        let _ = fs::write(&path, digest.trim().as_bytes());
    }
}

pub fn upload_single_game_save(
    steam_dir: &Path,
    vault_dir: &Path,
    app_id: u32,
    account_id: u32,
    lang: crate::i18n::Lang,
    sync_stats: bool,
) -> Result<usize, String> {
    if matches!(app_id, 0 | 7 | 760 | 241100 | 241300) {
        return Ok(0);
    }

    // 1. Pre-check global Google Drive rate-limit cooldown (0 HTTP calls when paused)
    let rl_status = gdrive_rate_limit::current_rate_limit_status(false);
    if rl_status.paused {
        return Err(rate_limit_pause_error_msg(lang, rl_status.remaining_secs));
    }

    // 2. Acquire cross-process transfer lease so GUI never duplicates an active daemon transfer (AC-09)
    let Some(_xproc_lease) = gdrive_rate_limit::try_acquire_cross_process_transfer_lease(
        account_id,
        app_id,
        "upload",
        "gui",
    ) else {
        return Err(if lang.is_pt() {
            format!(
                "A sincronização do AppID {} já está em andamento em segundo plano. Aguarde a conclusão antes de enviar novamente.",
                app_id
            )
        } else {
            format!(
                "Sync for AppID {} is already in progress in the background. Please wait for it to finish before uploading again.",
                app_id
            )
        });
    };

    let token_path = find_or_create_gdrive_token_file(steam_dir).ok_or_else(|| {
        if lang.is_pt() {
            "Conta Google Drive não conectada. Conecte sua conta antes de sincronizar.".to_string()
        } else {
            "Google Drive account not connected. Please connect your account before syncing.".to_string()
        }
    })?;

    let token = refresh_access_token(&token_path).ok_or_else(|| {
        if gdrive_rate_limit::is_rate_limited_now() {
            let st = gdrive_rate_limit::current_rate_limit_status(false);
            return rate_limit_pause_error_msg(lang, st.remaining_secs);
        }
        if lang.is_pt() {
            "Falha ao renovar token de acesso do Google Drive. Refaça o login nas configurações.".to_string()
        } else {
            "Failed to refresh Google Drive access token. Please sign in again in Settings.".to_string()
        }
    })?;

    let os_env = crate::save_location::OsFolderEnv::from_system();
    let valid_files =
        collect_uploadable_save_files_with_env(steam_dir, vault_dir, app_id, account_id, &os_env);

    let vault_app_files = vault_dir
        .join(account_id.to_string())
        .join(app_id.to_string())
        .join("files");

    if valid_files.is_empty() {
        if sync_stats {
            match sync_game_stats_single_detailed(
                steam_dir,
                vault_dir,
                app_id,
                account_id,
                Some(&token),
                lang,
            )? {
                StatsManualSyncResult::Uploaded | StatsManualSyncResult::Unchanged => {
                    return Ok(1);
                }
                StatsManualSyncResult::DeferredRateLimited => {
                    let st = gdrive_rate_limit::current_rate_limit_status(false);
                    return Err(rate_limit_pause_error_msg(lang, st.remaining_secs));
                }
                StatsManualSyncResult::NoLocalData => {}
            }
        }
        return Ok(0);
    }

    let manifest_file = vault_dir
        .join(account_id.to_string())
        .join(app_id.to_string())
        .join("manifest.tsv");

    let mut manifest_data = if let Ok(prev) = fs::read_to_string(&manifest_file) {
        parse_manifest(&prev)
    } else {
        ManifestData::default()
    };
    if manifest_data.change_number == 0 {
        manifest_data.change_number = 1;
    } else {
        manifest_data.change_number += 1;
    }

    let max_mb = load_max_upload_mb(steam_dir);
    let max_bytes = max_mb * 1024 * 1024;

    let mut eligible_files: Vec<(String, String, PathBuf)> = Vec::new();
    let mut oversized_count = 0usize;

    for (rel_name, full_path) in &valid_files {
        let (root_token, clean_filename) = split_root_token(rel_name);
        if clean_filename.is_empty() {
            continue;
        }
        let vault_dest = vault_app_files.join(&clean_filename);
        if let Some(parent) = vault_dest.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file_len = fs::metadata(full_path).map(|m| m.len()).unwrap_or(0);
        if file_len > max_bytes {
            let _ = fs::copy(full_path, &vault_dest);
            oversized_count += 1;
            continue;
        }
        eligible_files.push((root_token, clean_filename, full_path.clone()));
    }

    if eligible_files.is_empty() {
        if oversized_count > 0 {
            return Err(if lang.is_pt() {
                format!(
                    "Nenhum arquivo enviado à nuvem: todos os {} arquivo(s) do AppID {} excedem o limite de upload manual ({} MB) e foram preservados apenas no Cofre local.",
                    valid_files.len(),
                    app_id,
                    max_mb
                )
            } else {
                format!(
                    "No files uploaded to cloud: all {} file(s) for AppID {} exceed the manual upload limit ({} MB) and were preserved in the local Vault only.",
                    valid_files.len(),
                    app_id,
                    max_mb
                )
            });
        }
        return Ok(0);
    }

    // 3. Use DriveClient with BFS directory preparation + leaf snapshots (zero global cache wipe!)
    let client = DriveClient::with_source("gui");
    let meta_opts = DriveRequestOptions::background(25_000);
    let app_folder_id = ensure_gui_app_folder(&client, &token, account_id, app_id, meta_opts)
        .map_err(|err| {
            if err.is_rate_limited() {
                rate_limit_pause_error_msg(
                    lang,
                    err.retry_after_secs()
                        .unwrap_or_else(|| gdrive_rate_limit::current_rate_limit_status(false).remaining_secs),
                )
            } else if lang.is_pt() {
                format!(
                    "Falha ao preparar pasta do AppID {} no Google Drive: {}",
                    app_id,
                    err.diagnostic()
                )
            } else {
                format!(
                    "Failed to prepare Google Drive folder for AppID {}: {}",
                    app_id,
                    err.diagnostic()
                )
            }
        })?;

    let rel_list: Vec<String> = eligible_files.iter().map(|(_, c, _)| c.clone()).collect();
    let (dir_ids, leaf_snapshots) =
        prepare_gui_bfs_dirs_and_snapshots(&client, &token, &app_folder_id, &rel_list, meta_opts)
            .map_err(|err| {
                if err.is_rate_limited() {
                    rate_limit_pause_error_msg(
                        lang,
                        err.retry_after_secs()
                            .unwrap_or_else(|| gdrive_rate_limit::current_rate_limit_status(false).remaining_secs),
                    )
                } else if lang.is_pt() {
                    format!(
                        "Falha ao preparar subpastas do AppID {} no Google Drive: {}",
                        app_id,
                        err.diagnostic()
                    )
                } else {
                    format!(
                        "Failed to prepare subfolders for AppID {} on Google Drive: {}",
                        app_id,
                        err.diagnostic()
                    )
                }
            })?;

    let mut uploaded_count = 0usize;
    let mut failed_count = 0usize;

    for (root_token, clean_filename, full_path) in &eligible_files {
        if gdrive_rate_limit::is_rate_limited_now() {
            let st = gdrive_rate_limit::current_rate_limit_status(false);
            return Err(rate_limit_pause_error_msg(lang, st.remaining_secs));
        }

        let vault_dest = vault_app_files.join(clean_filename);
        let Ok(bytes) = fs::read(full_path) else {
            failed_count += 1;
            continue;
        };
        let _ = fs::write(&vault_dest, &bytes);

        let norm = clean_filename.replace('\\', "/");
        let parts: Vec<&str> = norm.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let dir_rel = parts[..parts.len() - 1].join("/");
        let leaf = parts[parts.len() - 1];
        let Some(parent_id) = dir_ids.get(&dir_rel) else {
            failed_count += 1;
            continue;
        };
        let known_existing = leaf_snapshots
            .get(parent_id)
            .map(|snap| snap.get(leaf).cloned());

        match client.upload_file_detailed(&token, parent_id, leaf, &bytes, known_existing) {
            Ok(_) => {
                uploaded_count += 1;

                let sha = sha1_digest(&bytes);
                let file_ts = fs::metadata(full_path)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);

                let effective_token = if !root_token.is_empty() {
                    root_token.clone()
                } else if let Some(existing) = manifest_data.files.get(clean_filename) {
                    if !existing.root_token.is_empty() {
                        existing.root_token.clone()
                    } else {
                        manifest_data.default_root_token.clone()
                    }
                } else {
                    manifest_data.default_root_token.clone()
                };

                manifest_data.files.insert(
                    clean_filename.clone(),
                    ManifestFileRecord {
                        filename: clean_filename.clone(),
                        root_token: effective_token,
                        sha1: sha,
                        timestamp: file_ts,
                        raw_size: bytes.len() as u64,
                        platforms_to_sync: 0xFFFF_FFFF,
                    },
                );
            }
            Err(err) if err.is_rate_limited() => {
                // Abort immediately on rate limit without publishing partial manifest.tsv (AC-07, AC-13)
                return Err(rate_limit_pause_error_msg(
                    lang,
                    err.retry_after_secs()
                        .unwrap_or_else(|| gdrive_rate_limit::current_rate_limit_status(false).remaining_secs),
                ));
            }
            Err(_) => {
                failed_count += 1;
            }
        }
    }

    if failed_count > 0 {
        return Err(if lang.is_pt() {
            format!(
                "Sincronização parcial abortada para proteger seus saves: {} arquivo(s) do AppID {} falharam ao subir para o Google Drive (o índice 'manifest.tsv' não foi alterado na nuvem). Tente novamente.",
                failed_count, app_id
            )
        } else {
            format!(
                "Partial sync aborted to protect your saves: {} file(s) for AppID {} failed to upload to Google Drive ('manifest.tsv' was left untouched in the cloud). Please retry.",
                failed_count, app_id
            )
        });
    }

    let manifest_content = serialize_manifest(&manifest_data);

    let manifest_res = client.upload_file_detailed(
        &token,
        &app_folder_id,
        "manifest.tsv",
        manifest_content.as_bytes(),
        None,
    );
    if let Err(err) = manifest_res {
        if err.is_rate_limited() {
            return Err(rate_limit_pause_error_msg(
                lang,
                err.retry_after_secs()
                    .unwrap_or_else(|| gdrive_rate_limit::current_rate_limit_status(false).remaining_secs),
            ));
        }
        return Err(if lang.is_pt() {
            format!(
                "Os arquivos de save do AppID {} foram enviados, mas houve falha ao sincronizar o índice 'manifest.tsv' com o Google Drive.",
                app_id
            )
        } else {
            format!(
                "Save files for AppID {} were uploaded, but syncing the 'manifest.tsv' index to Google Drive failed.",
                app_id
            )
        });
    }

    if let Some(parent) = manifest_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&manifest_file, manifest_content.as_bytes());

    // 4. AC-06: Sync stats ONLY AFTER manifest.tsv succeeded and ONLY if not rate-limited
    if sync_stats && !gdrive_rate_limit::is_rate_limited_now() {
        let _ = sync_game_stats_single(steam_dir, vault_dir, app_id, account_id, Some(&token));
    }

    let target_upload_count = valid_files.len().saturating_sub(oversized_count);
    if uploaded_count < target_upload_count {
        return Err(if lang.is_pt() {
            format!(
                "Sincronização parcial: apenas {} de {} arquivo(s) do AppID {} foram enviados ao Google Drive com sucesso.",
                uploaded_count,
                target_upload_count,
                app_id
            )
        } else {
            format!(
                "Partial sync: only {} of {} file(s) for AppID {} were uploaded to Google Drive successfully.",
                uploaded_count,
                target_upload_count,
                app_id
            )
        });
    }

    Ok(uploaded_count)
}

pub(crate) fn sync_game_stats_single_detailed(
    steam_dir: &Path,
    vault_dir: &Path,
    app_id: u32,
    account_id: u32,
    token_opt: Option<&str>,
    lang: crate::i18n::Lang,
) -> Result<StatsManualSyncResult, String> {
    // R02: Never sync Valve system AppIDs or Official Steam games to Vault / Google Drive
    if matches!(app_id, 0 | 7 | 760 | 241100 | 241300) {
        return Ok(StatsManualSyncResult::NoLocalData);
    }
    match crate::achievements::classify_game_origin(steam_dir, vault_dir, account_id, app_id) {
        Ok(false) => {}
        _ => return Ok(StatsManualSyncResult::NoLocalData),
    }

    let stats_path = vault_dir
        .join(account_id.to_string())
        .join(app_id.to_string())
        .join("stats.json");

    let local_stats = cr_common::stats::capture_local_game_stats(steam_dir, account_id, app_id);
    let vault_stats = fs::read(&stats_path)
        .ok()
        .and_then(|b| serde_json::from_slice::<cr_common::stats::GameStatsData>(&b).ok());

    let (mut current_stats, local_needs_restore_from_vault) = match (local_stats, vault_stats) {
        (Some(l), Some(v)) => {
            let mut merged = v.clone();
            merged.merge_with(&l);
            if v.has_same_canonical_content(&merged) {
                merged.updated_at = v.updated_at;
            }
            let needs_restore = !l.has_same_canonical_content(&merged);
            (Some(merged), needs_restore)
        }
        (Some(l), None) => (Some(l), false),
        (None, Some(v)) => (Some(v), true),
        (None, None) => (None, false),
    };

    // Fast path AC-05: If canonical content SHA-256 matches last synced digest, make 0 Drive calls!
    if let Some(ref curr) = current_stats {
        let local_digest = curr.canonical_content_sha256();
        if load_stats_synced_digest(vault_dir, account_id, app_id).as_deref()
            == Some(local_digest.as_str())
        {
            if let Some(parent) = stats_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(stats_bytes) = serde_json::to_vec_pretty(curr) {
                let _ = fs::write(&stats_path, &stats_bytes);
            }
            if local_needs_restore_from_vault
                && !crate::service_mgr::is_process_running("steam.exe")
            {
                let _ = cr_common::stats::restore_local_game_stats(
                    steam_dir, account_id, app_id, curr,
                );
            }
            return Ok(StatsManualSyncResult::Unchanged);
        }
    }

    // Check rate limit BEFORE opening network (preserve locally only if paused)
    let rate_limited_now = token_opt.is_some() && gdrive_rate_limit::is_rate_limited_now();

    if let (Some(token), false) = (token_opt, rate_limited_now) {
        let client = DriveClient::with_source("gui");
        let opts = DriveRequestOptions::background(20_000);
        if let Ok(app_folder_id) = ensure_gui_app_folder(&client, token, account_id, app_id, opts)
        {
            if let Ok(Some((meta, _))) =
                client.find_drive_file_in_folder_detailed(token, &app_folder_id, "stats.json", opts, false)
            {
                if let Ok(cloud_bytes) = client.download_drive_file_detailed(token, &meta.id, opts)
                {
                    if let Ok(cloud_stats) =
                        serde_json::from_slice::<cr_common::stats::GameStatsData>(&cloud_bytes)
                    {
                        match current_stats.as_mut() {
                            Some(curr) => curr.merge_with(&cloud_stats),
                            None => current_stats = Some(cloud_stats),
                        }
                    }
                }
            }
        }
    }

    let Some(final_stats) = current_stats else {
        return Ok(StatsManualSyncResult::NoLocalData);
    };

    // 1. Save locally in Vault
    if let Some(parent) = stats_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(stats_bytes) = serde_json::to_vec_pretty(&final_stats) else {
        return Err(if lang.is_pt() {
            "Falha ao serializar stats.json localmente.".to_string()
        } else {
            "Failed to serialize stats.json locally.".to_string()
        });
    };
    let _ = fs::write(&stats_path, &stats_bytes);

    // 2. Restaura no Steam local apenas quando a Steam estiver fechada (AC-10: nunca sobrescrever UserGameStats_*.bin com Steam aberta)
    if !crate::service_mgr::is_process_running("steam.exe") {
        let _ = cr_common::stats::restore_local_game_stats(steam_dir, account_id, app_id, &final_stats);
    }

    if token_opt.is_none() {
        return Ok(StatsManualSyncResult::Unchanged);
    }

    let final_digest = final_stats.canonical_content_sha256();
    if load_stats_synced_digest(vault_dir, account_id, app_id).as_deref()
        == Some(final_digest.as_str())
    {
        return Ok(StatsManualSyncResult::Unchanged);
    }

    if rate_limited_now || gdrive_rate_limit::is_rate_limited_now() {
        return Ok(StatsManualSyncResult::DeferredRateLimited);
    }

    // 3. Upload to Google Drive via DriveClient ("gui") and persist canonical synced digest
    if let Some(token) = token_opt {
        let client = DriveClient::with_source("gui");
        let opts = DriveRequestOptions::background(25_000);
        let app_folder_id = match ensure_gui_app_folder(&client, token, account_id, app_id, opts) {
            Ok(id) => id,
            Err(e) if e.is_rate_limited() => {
                return Ok(StatsManualSyncResult::DeferredRateLimited);
            }
            Err(e) => {
                return Err(if lang.is_pt() {
                    format!("Erro ao preparar pasta no Google Drive: {}", e.diagnostic())
                } else {
                    format!("Failed to prepare Google Drive folder: {}", e.diagnostic())
                });
            }
        };

        match client.upload_file_detailed(token, &app_folder_id, "stats.json", &stats_bytes, None) {
            Ok(_) => {
                save_stats_synced_digest_atomic(vault_dir, account_id, app_id, &final_digest);
                return Ok(StatsManualSyncResult::Uploaded);
            }
            Err(e) if e.is_rate_limited() => {
                return Ok(StatsManualSyncResult::DeferredRateLimited);
            }
            Err(e) => {
                return Err(if lang.is_pt() {
                    format!("Erro ao enviar stats.json ao Google Drive: {}", e.diagnostic())
                } else {
                    format!("Failed to upload stats.json to Google Drive: {}", e.diagnostic())
                });
            }
        }
    }

    Ok(StatsManualSyncResult::Unchanged)
}

pub fn sync_game_stats_single(
    steam_dir: &Path,
    vault_dir: &Path,
    app_id: u32,
    account_id: u32,
    token_opt: Option<&str>,
) -> bool {
    match sync_game_stats_single_detailed(
        steam_dir,
        vault_dir,
        app_id,
        account_id,
        token_opt,
        crate::i18n::Lang::EnUs,
    ) {
        Ok(StatsManualSyncResult::Uploaded | StatsManualSyncResult::Unchanged) => true,
        Ok(StatsManualSyncResult::DeferredRateLimited | StatsManualSyncResult::NoLocalData)
        | Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save_location::OsFolderEnv;
    use std::time::{SystemTime, UNIX_EPOCH};

    // S-12 (AC-04, AC-10): AutoCloud upload collection respects R04 and leaves original files intact
    #[test]
    fn test_collect_uploadable_files_autocloud_respects_r04_and_preserves_originals() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "chronokeep_orphans_s12_{}_{}",
            std::process::id(),
            nanos
        ));
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        let docs_dir = root.join("profile").join("Documents");
        let my_game_dir = docs_dir.join("MyGame");
        fs::create_dir_all(&my_game_dir).unwrap();

        let original_save = my_game_dir.join("slot1.sav");
        let original_bytes = b"AUTOCLOUD_ORIGINAL_PROGRESS_V1";
        fs::write(&original_save, original_bytes).unwrap();

        let acct = 777111u32;
        let app_id = 600001u32;

        // remotecache.vdf registers MyGame/slot1.sav under root "2" (%WinMyDocuments%)
        let ud_app = steam_dir
            .join("userdata")
            .join(acct.to_string())
            .join(app_id.to_string());
        fs::create_dir_all(&ud_app).unwrap();
        fs::write(
            ud_app.join("remotecache.vdf"),
            format!(
                "\"{}\"\n{{\n\t\"ChangeNumber\"\t\t\"1\"\n\t\"MyGame/slot1.sav\"\n\t{{\n\t\t\"root\"\t\t\"2\"\n\t\t\"size\"\t\t\"{}\"\n\t}}\n}}\n",
                app_id,
                original_bytes.len()
            ),
        )
        .unwrap();

        // Stale file in userdata/remote MUST be excluded (R04)
        let stale_remote = ud_app.join("remote");
        fs::create_dir_all(&stale_remote).unwrap();
        fs::write(stale_remote.join("stale.sav"), b"STALE_USERDATA_COPY").unwrap();

        let env = OsFolderEnv {
            user_profile: Some(root.join("profile")),
            documents_dir: Some(docs_dir),
            ..OsFolderEnv::default()
        };

        let collected =
            collect_uploadable_save_files_with_env(&steam_dir, &vault_dir, app_id, acct, &env);

        assert_eq!(collected.len(), 1);
        assert_eq!(collected[0].0, "%WinMyDocuments%MyGame/slot1.sav");
        assert_eq!(collected[0].1, original_save);
        assert!(
            !collected.iter().any(|(rel, _)| rel.contains("stale.sav")),
            "stale userdata/remote file must NEVER be collected for AutoCloud games (R04)"
        );

        // Original file on disk must remain byte-for-byte untouched
        assert_eq!(fs::read(&original_save).unwrap(), original_bytes);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_s17_manual_upload_and_stats_respect_global_pause_xproc_lease_and_canonical_digest() {
        let _rl_lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "chronokeep_orphans_s17_{}_{}",
            std::process::id(),
            nanos
        ));
        let steam_dir = root.join("steam");
        let vault_dir = root.join("vault");
        fs::create_dir_all(&steam_dir).unwrap();
        fs::create_dir_all(&vault_dir).unwrap();

        let rl_path = root.join("gdrive_rate_limit.json");
        gdrive_rate_limit::set_shared_state_path_override(Some(rl_path));
        gdrive_rate_limit::reset_rate_limit_state_for_tests();

        let acct = 182447275u32;
        let app = 457140u32;

        // Mark app as Tools-managed (R02 isolates Official Steam games from Vault/Drive)
        let stplugin_dir = steam_dir.join("config").join("stplug-in");
        fs::create_dir_all(&stplugin_dir).unwrap();
        fs::write(
            stplugin_dir.join(format!("{}.lua", app)),
            format!("addappid({})", app),
        )
        .unwrap();

        // Seed local playtime so capture_local_game_stats finds real stats
        let lc_path = steam_dir
            .join("userdata")
            .join(acct.to_string())
            .join("config")
            .join("localconfig.vdf");
        fs::create_dir_all(lc_path.parent().unwrap()).unwrap();
        fs::write(
            &lc_path,
            cr_common::stats::update_localconfig_playtime("", app, 180, 1_730_500_000),
        )
        .unwrap();

        // 1) Under active global rate limit pause -> upload_single_game_save returns localized error immediately (0 HTTP)
        let _ = gdrive_rate_limit::record_rate_limit_hit(
            Some("rateLimitExceeded"),
            Some(45),
            "daemon",
        );
        let err_pt = upload_single_game_save(
            &steam_dir,
            &vault_dir,
            app,
            acct,
            crate::i18n::Lang::PtBr,
            true,
        )
        .unwrap_err();
        assert!(err_pt.contains("pausa"), "expected pt-BR pause msg, got: {}", err_pt);

        // sync_game_stats_single under pause returns false / DeferredRateLimited (0 HTTP)
        assert!(!sync_game_stats_single(
            &steam_dir,
            &vault_dir,
            app,
            acct,
            Some("fake_token")
        ));
        let stats_res = sync_game_stats_single_detailed(
            &steam_dir,
            &vault_dir,
            app,
            acct,
            Some("fake_token"),
            crate::i18n::Lang::EnUs,
        )
        .unwrap();
        assert_eq!(stats_res, StatsManualSyncResult::DeferredRateLimited);

        // 2) Clear pause; hold daemon cross-process lease -> upload_single_game_save returns localized already-in-progress error (AC-09)
        gdrive_rate_limit::reset_rate_limit_state_for_tests();
        let daemon_lease = gdrive_rate_limit::try_acquire_cross_process_transfer_lease(
            acct, app, "upload", "daemon",
        )
        .expect("daemon lease");
        let err_lease = upload_single_game_save(
            &steam_dir,
            &vault_dir,
            app,
            acct,
            crate::i18n::Lang::EnUs,
            false,
        )
        .unwrap_err();
        assert!(
            err_lease.to_ascii_lowercase().contains("already in progress"),
            "expected already-in-progress msg, got: {}",
            err_lease
        );
        drop(daemon_lease);

        // 3) Matching canonical digest in stats.synced.sha256 -> sync_game_stats_single returns true / Unchanged with 0 Drive calls (AC-05)
        let captured =
            cr_common::stats::capture_local_game_stats(&steam_dir, acct, app).expect("captured");
        let digest = captured.canonical_content_sha256();
        save_stats_synced_digest_atomic(&vault_dir, acct, app, &digest);

        let unchanged = sync_game_stats_single_detailed(
            &steam_dir,
            &vault_dir,
            app,
            acct,
            Some("fake_token_never_used"),
            crate::i18n::Lang::EnUs,
        )
        .unwrap();
        assert_eq!(unchanged, StatsManualSyncResult::Unchanged);
        assert!(sync_game_stats_single(
            &steam_dir,
            &vault_dir,
            app,
            acct,
            Some("fake_token_never_used")
        ));

        gdrive_rate_limit::reset_rate_limit_state_for_tests();
        gdrive_rate_limit::set_shared_state_path_override(None);
        let _ = fs::remove_dir_all(&root);
    }
}
