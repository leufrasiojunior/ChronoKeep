//! Local Vault Storage & Manifest Synchronization Engine.
//! Stores real, uncompressed save files under `<vault_dir>/<account_id>/<app_id>/files/`
//! and maintains atomic manifest metadata in `<vault_dir>/<account_id>/<app_id>/manifest.tsv`.

use cr_proto::cloud_messages::{sanitize_rel_path, CloudFileRecord};
use cr_proto::sha1::sha1_digest;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct PendingUploadIntent {
    pub base_cn: u64,
    pub assigned_cn: u64,
    pub app_build_id: u64,
    pub pending_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub created_at_unix: u64,
}

#[derive(Debug, Clone)]
pub struct AppManifest {
    pub change_number: u64,
    pub app_build_id: u64,
    pub default_root_token: String,
    pub files: HashMap<String, CloudFileRecord>,
}

impl Default for AppManifest {
    fn default() -> Self {
        Self {
            change_number: 0,
            app_build_id: 0,
            default_root_token: String::new(),
            files: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct VaultStorage {
    pub vault_root: PathBuf,
    pub steam_path: Option<PathBuf>,
}

impl VaultStorage {
    pub fn new(vault_root: PathBuf, steam_path: Option<PathBuf>) -> Self {
        let _ = fs::create_dir_all(&vault_root);
        Self {
            vault_root,
            steam_path,
        }
    }

    pub fn set_steam_path(&mut self, path: PathBuf) {
        self.steam_path = Some(path);
    }

    pub fn app_dir(&self, account_id: u32, app_id: u32) -> PathBuf {
        self.vault_root
            .join(account_id.to_string())
            .join(app_id.to_string())
    }

    pub fn files_dir(&self, account_id: u32, app_id: u32) -> PathBuf {
        self.app_dir(account_id, app_id).join("files")
    }

    pub fn manifest_path(&self, account_id: u32, app_id: u32) -> PathBuf {
        self.app_dir(account_id, app_id).join("manifest.tsv")
    }

    pub fn cloud_manifest_path(&self, account_id: u32, app_id: u32) -> PathBuf {
        self.app_dir(account_id, app_id).join("cloud_manifest.tsv")
    }

    pub fn pending_manifest_path(&self, account_id: u32, app_id: u32) -> PathBuf {
        self.app_dir(account_id, app_id).join("pending_manifest.tsv")
    }

    pub fn save_pending_manifest(
        &self,
        account_id: u32,
        app_id: u32,
        manifest: &AppManifest,
    ) -> std::io::Result<()> {
        let dir = self.app_dir(account_id, app_id);
        fs::create_dir_all(&dir)?;
        let path = self.pending_manifest_path(account_id, app_id);
        let tmp_path = path.with_extension("tsv.tmp");
        let out = Self::serialize_app_manifest(manifest);
        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(out.as_bytes())?;
            file.sync_all()?;
        }
        let mut last_err = None;
        for attempt in 0..3 {
            match fs::rename(&tmp_path, &path) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 2 {
                        std::thread::sleep(std::time::Duration::from_millis(15));
                    }
                }
            }
        }
        match fs::write(&path, out.as_bytes()) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp_path);
                Ok(())
            }
            Err(write_err) => {
                let _ = fs::remove_file(&tmp_path);
                Err(last_err.unwrap_or(write_err))
            }
        }
    }

    pub fn load_pending_manifest(&self, account_id: u32, app_id: u32) -> Option<AppManifest> {
        let path = self.pending_manifest_path(account_id, app_id);
        let mut content = fs::read_to_string(&path);
        if content.is_err() && path.exists() {
            for _ in 0..3 {
                std::thread::sleep(std::time::Duration::from_millis(15));
                content = fs::read_to_string(&path);
                if content.is_ok() {
                    break;
                }
            }
        }
        let s = content.ok()?;
        Some(Self::parse_app_manifest_str(&s))
    }

    pub fn clear_pending_manifest(&self, account_id: u32, app_id: u32) {
        let path = self.pending_manifest_path(account_id, app_id);
        let _ = fs::remove_file(path);
    }

    pub fn list_pending_manifest_apps(&self, filter_account: Option<u32>) -> Vec<(u32, u32)> {
        self.list_apps_with_marker_file("pending_manifest.tsv", filter_account)
    }

    pub fn pending_upload_path(&self, account_id: u32, app_id: u32) -> PathBuf {
        self.app_dir(account_id, app_id).join("pending_upload.json")
    }

    #[allow(dead_code)]
    pub fn save_pending_upload(
        &self,
        account_id: u32,
        app_id: u32,
        intent: &PendingUploadIntent,
    ) -> std::io::Result<()> {
        self.save_pending_upload_excluding(account_id, app_id, intent, &std::collections::HashSet::new())
    }

    pub fn save_pending_upload_excluding(
        &self,
        account_id: u32,
        app_id: u32,
        intent: &PendingUploadIntent,
        completed_files: &std::collections::HashSet<String>,
    ) -> std::io::Result<()> {
        let dir = self.app_dir(account_id, app_id);
        fs::create_dir_all(&dir)?;

        let merged = if let Some(existing) = self.load_pending_upload(account_id, app_id) {
            let mut pending_set: BTreeSet<String> = existing.pending_files.into_iter().collect();
            let mut deleted_set: BTreeSet<String> = existing.deleted_files.into_iter().collect();

            for done in completed_files {
                let clean = sanitize_rel_path(done);
                if !clean.is_empty() {
                    pending_set.remove(&clean);
                }
            }

            for f in &intent.pending_files {
                let clean = sanitize_rel_path(f);
                if !clean.is_empty() {
                    deleted_set.remove(&clean);
                    pending_set.insert(clean);
                }
            }
            for d in &intent.deleted_files {
                let clean = sanitize_rel_path(d);
                if !clean.is_empty() {
                    pending_set.remove(&clean);
                    deleted_set.insert(clean);
                }
            }

            PendingUploadIntent {
                base_cn: if existing.base_cn == 0 {
                    intent.base_cn
                } else if intent.base_cn == 0 {
                    existing.base_cn
                } else {
                    existing.base_cn.min(intent.base_cn)
                },
                assigned_cn: existing.assigned_cn.max(intent.assigned_cn),
                app_build_id: if intent.app_build_id != 0 {
                    intent.app_build_id
                } else {
                    existing.app_build_id
                },
                pending_files: pending_set.into_iter().collect(),
                deleted_files: deleted_set.into_iter().collect(),
                created_at_unix: if existing.created_at_unix > 0 {
                    existing.created_at_unix
                } else if intent.created_at_unix > 0 {
                    intent.created_at_unix
                } else {
                    now_unix()
                },
            }
        } else {
            let mut pending_set = BTreeSet::new();
            let mut deleted_set = BTreeSet::new();
            for f in &intent.pending_files {
                let clean = sanitize_rel_path(f);
                if !clean.is_empty() {
                    pending_set.insert(clean);
                }
            }
            for d in &intent.deleted_files {
                let clean = sanitize_rel_path(d);
                if !clean.is_empty() {
                    pending_set.remove(&clean);
                    deleted_set.insert(clean);
                }
            }
            PendingUploadIntent {
                base_cn: intent.base_cn,
                assigned_cn: intent.assigned_cn,
                app_build_id: intent.app_build_id,
                pending_files: pending_set.into_iter().collect(),
                deleted_files: deleted_set.into_iter().collect(),
                created_at_unix: if intent.created_at_unix > 0 {
                    intent.created_at_unix
                } else {
                    now_unix()
                },
            }
        };

        let bytes = serde_json::to_vec(&merged)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        write_bytes_atomic(&self.pending_upload_path(account_id, app_id), &bytes)
    }

    pub fn load_pending_upload(&self, account_id: u32, app_id: u32) -> Option<PendingUploadIntent> {
        let path = self.pending_upload_path(account_id, app_id);
        let content = read_string_with_retry(&path)?;
        serde_json::from_str::<PendingUploadIntent>(&content).ok()
    }

    pub fn clear_pending_upload(&self, account_id: u32, app_id: u32) {
        let _ = fs::remove_file(self.pending_upload_path(account_id, app_id));
    }

    pub fn list_pending_upload_apps(&self, filter_account: Option<u32>) -> Vec<(u32, u32)> {
        self.list_apps_with_marker_file("pending_upload.json", filter_account)
    }

    pub fn pending_stats_flag_path(&self, account_id: u32, app_id: u32) -> PathBuf {
        self.app_dir(account_id, app_id).join("pending_stats.flag")
    }

    pub fn mark_pending_stats(&self, account_id: u32, app_id: u32) -> std::io::Result<()> {
        let dir = self.app_dir(account_id, app_id);
        fs::create_dir_all(&dir)?;
        write_bytes_atomic(&self.pending_stats_flag_path(account_id, app_id), b"1")
    }

    pub fn clear_pending_stats(&self, account_id: u32, app_id: u32) {
        let _ = fs::remove_file(self.pending_stats_flag_path(account_id, app_id));
    }

    pub fn list_pending_stats_apps(&self, filter_account: Option<u32>) -> Vec<(u32, u32)> {
        self.list_apps_with_marker_file("pending_stats.flag", filter_account)
    }

    pub fn stats_synced_digest_path(&self, account_id: u32, app_id: u32) -> PathBuf {
        self.app_dir(account_id, app_id).join("stats.synced.sha256")
    }

    pub fn load_stats_synced_digest(&self, account_id: u32, app_id: u32) -> Option<String> {
        let path = self.stats_synced_digest_path(account_id, app_id);
        let raw = read_string_with_retry(&path)?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    pub fn save_stats_synced_digest(
        &self,
        account_id: u32,
        app_id: u32,
        digest: &str,
    ) -> std::io::Result<()> {
        let dir = self.app_dir(account_id, app_id);
        fs::create_dir_all(&dir)?;
        write_bytes_atomic(
            &self.stats_synced_digest_path(account_id, app_id),
            digest.trim().as_bytes(),
        )
    }

    fn list_apps_with_marker_file(
        &self,
        marker_filename: &str,
        filter_account: Option<u32>,
    ) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        let Ok(acct_entries) = fs::read_dir(&self.vault_root) else {
            return out;
        };
        for acct_ent in acct_entries.flatten() {
            let Ok(ft) = acct_ent.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let Some(acct_id) = acct_ent
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            if acct_id <= 1 {
                continue;
            }
            if let Some(target_acct) = filter_account {
                if acct_id != target_acct {
                    continue;
                }
            }
            let Ok(app_entries) = fs::read_dir(acct_ent.path()) else {
                continue;
            };
            for app_ent in app_entries.flatten() {
                let Ok(aft) = app_ent.file_type() else {
                    continue;
                };
                if !aft.is_dir() {
                    continue;
                }
                let Some(app_id) = app_ent
                    .file_name()
                    .to_str()
                    .and_then(|s| s.parse::<u32>().ok())
                else {
                    continue;
                };
                if matches!(app_id, 0 | 7 | 760 | 241100 | 241300) {
                    continue;
                }
                if app_ent.path().join(marker_filename).is_file() {
                    out.push((acct_id, app_id));
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    pub fn discover_real_accounts(&self) -> Vec<u32> {
        let mut accounts = std::collections::BTreeSet::new();
        let mut scan_dir = |dir: &Path| {
            if let Ok(entries) = fs::read_dir(dir) {
                for ent in entries.flatten() {
                    if let Ok(ft) = ent.file_type() {
                        if ft.is_dir() {
                            if let Some(id) = ent
                                .file_name()
                                .to_str()
                                .and_then(|s| s.parse::<u32>().ok())
                            {
                                if id > 1 {
                                    accounts.insert(id);
                                }
                            }
                        }
                    }
                }
            }
        };

        scan_dir(&self.vault_root);
        if let Some(ref sp) = self.steam_path {
            scan_dir(&sp.join("userdata"));
        }

        accounts.into_iter().collect()
    }

    pub fn resolve_file_disk_path(
        &self,
        account_id: u32,
        app_id: u32,
        clean_filename: &str,
    ) -> Option<PathBuf> {
        let (_, clean_name) = cr_proto::cloud_messages::split_root_token(clean_filename);
        let safe_rel = sanitize_rel_path(&clean_name);
        if safe_rel.is_empty() {
            return None;
        }
        let mut full = self.files_dir(account_id, app_id);
        for seg in safe_rel.split('/') {
            full.push(seg);
        }
        Some(full)
    }

    /// Resolves the actual local OS path where Steam / the game stores a cloud file on disk,
    /// taking `root_token` (e.g. `""` -> `userdata/.../remote`, `"%WinAppDataLocal%"`, etc.) into account.
    pub fn resolve_autocloud_local_path(
        &self,
        account_id: u32,
        app_id: u32,
        root_token: &str,
        clean_filename: &str,
    ) -> Option<PathBuf> {
        let (_, clean_name) = cr_proto::cloud_messages::split_root_token(clean_filename);
        let safe_rel = sanitize_rel_path(&clean_name);
        if safe_rel.is_empty() {
            return None;
        }

        let tok_lower = root_token.trim().to_ascii_lowercase();
        let base_dir = match tok_lower.as_str() {
            "" => self
                .steam_path
                .as_ref()?
                .join("userdata")
                .join(account_id.to_string())
                .join(app_id.to_string())
                .join("remote"),
            "%steamuserbasestorage%" => self
                .steam_path
                .as_ref()?
                .join("userdata")
                .join(account_id.to_string())
                .join(app_id.to_string()),
            "%winappdatalocal%" => std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("USERPROFILE")
                        .map(|u| PathBuf::from(u).join("AppData").join("Local"))
                })?,
            "%winappdatalocallow%" => std::env::var_os("USERPROFILE")
                .map(|u| PathBuf::from(u).join("AppData").join("LocalLow"))?,
            "%winappdataroaming%" => std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("USERPROFILE")
                        .map(|u| PathBuf::from(u).join("AppData").join("Roaming"))
                })?,
            "%winmydocuments%" | "%steamclouddocuments%" => {
                std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join("Documents"))?
            }
            "%winsavedgames%" => {
                std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join("Saved Games"))?
            }
            "%windowshome%" | "%linuxhome%" => std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)?,
            "%winprogramdata%" => std::env::var_os("PROGRAMDATA").map(PathBuf::from)?,
            _ => return None,
        };

        let mut full = base_dir;
        for seg in safe_rel.split('/') {
            full.push(seg);
        }
        Some(full)
    }

    /// Returns the effective `root_token` for `clean_filename` (`""` for standard `userdata/remote`,
    /// or e.g. `"%WinAppDataLocal%"` for AutoCloud games).
    pub fn effective_root_token_for_file(
        &self,
        account_id: u32,
        app_id: u32,
        clean_filename: &str,
    ) -> String {
        let (_, clean_name) = cr_proto::cloud_messages::split_root_token(clean_filename);
        let safe_rel = sanitize_rel_path(&clean_name);
        if let Some(cloud_m) = self.load_cloud_manifest(account_id, app_id) {
            if let Some(entry) = cloud_m.files.get(&safe_rel) {
                if !entry.root_token.is_empty() {
                    return entry.root_token.clone();
                }
            }
            if !cloud_m.default_root_token.is_empty() {
                return cloud_m.default_root_token;
            }
        }
        let manifest_raw = self.load_manifest_raw(account_id, app_id);
        if let Some(entry) = manifest_raw.files.get(&safe_rel) {
            if !entry.root_token.is_empty() {
                return entry.root_token.clone();
            }
        }
        let (_, vdf_files) = self.read_remotecache_metadata(account_id, app_id);
        if let Some((tok, _)) = vdf_files.get(&safe_rel) {
            return tok.clone();
        }
        let legacy_tokens = self.read_legacy_file_tokens(account_id, app_id);
        if let Some(tok) = legacy_tokens.get(&safe_rel) {
            if !tok.is_empty() {
                return tok.clone();
            }
        }
        manifest_raw.default_root_token
    }

    /// Loads the manifest for `(account_id, app_id)`, importing existing local Steam `userdata`
    /// and legacy `cloud_redirect\storage` saves, and reconciles with `<vault_root>/<account_id>/<app_id>/files/`.
    pub fn load_and_reconcile_manifest(&self, account_id: u32, app_id: u32) -> AppManifest {
        let is_first_seed = !self.manifest_path(account_id, app_id).exists();
        self.seed_from_steam_userdata_if_present(account_id, app_id);

        let mut manifest = self.load_manifest_raw(account_id, app_id);
        let (vdf_cn_opt, vdf_files) = self.read_remotecache_metadata(account_id, app_id);
        let legacy_tokens = self.read_legacy_file_tokens(account_id, app_id);
        let vdf_cn = vdf_cn_opt.unwrap_or(0);
        if manifest.change_number < vdf_cn {
            manifest.change_number = vdf_cn;
        }

        let files_root = self.files_dir(account_id, app_id);
        let mut disk_files = Vec::new();
        if files_root.exists() {
            collect_files_recursive(&files_root, &files_root, &mut disk_files);
        }

        let mut modified = false;
        let mut seen_on_disk = std::collections::HashSet::new();

        for (rel_name, full_path) in disk_files {
            let (tok_in_name, clean_name) = cr_proto::cloud_messages::split_root_token(&rel_name);
            let (rel_to_process, path_to_process) = if !tok_in_name.is_empty() {
                // Auto-recuperação/higienização: se existia uma pasta física de token (ex: %WinMyDocuments%),
                // migra os arquivos para a raiz correta e remove a pasta indevida do disco.
                let proper_dest = files_root.join(&clean_name);
                if !proper_dest.exists() {
                    if let Some(p) = proper_dest.parent() {
                        let _ = fs::create_dir_all(p);
                    }
                    let _ = fs::rename(&full_path, &proper_dest);
                } else {
                    let _ = fs::remove_file(&full_path);
                }
                if let Some(parent) = full_path.parent() {
                    let _ = fs::remove_dir(parent);
                }
                if !seen_on_disk.contains(&clean_name) {
                    (clean_name, proper_dest)
                } else {
                    modified = true;
                    continue;
                }
            } else {
                (rel_name, full_path)
            };

            seen_on_disk.insert(rel_to_process.clone());
            let Ok(meta) = fs::metadata(&path_to_process) else {
                continue;
            };
            let disk_size = meta.len();
            let disk_mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or_else(now_unix);

            let vdf_meta = vdf_files.get(&rel_to_process);
            let preferred_token = legacy_tokens
                .get(&rel_to_process)
                .cloned()
                .or_else(|| vdf_meta.map(|(tok, _)| tok.clone()))
                .filter(|t| !t.is_empty());

            let needs_hash = match manifest.files.get(&rel_to_process) {
                Some(entry) => {
                    let token_mismatch = preferred_token
                        .as_ref()
                        .map(|pt| entry.root_token.is_empty() && !pt.is_empty())
                        .unwrap_or(false);
                    entry.raw_size != disk_size
                        || disk_mtime > entry.timestamp
                        || entry.persist_state != 0
                        || token_mismatch
                }
                None => true,
            };

            if needs_hash {
                if let Ok(bytes) = fs::read(&path_to_process) {
                    let sha = sha1_digest(&bytes);
                    let root_token = preferred_token
                        .or_else(|| {
                            manifest
                                .files
                                .get(&rel_to_process)
                                .map(|e| e.root_token.clone())
                                .filter(|t| !t.is_empty())
                        })
                        .unwrap_or_else(|| manifest.default_root_token.clone());
                    let ts = vdf_meta
                        .map(|(_, t)| *t)
                        .filter(|&t| t > 0)
                        .unwrap_or(disk_mtime);
                    manifest.files.insert(
                        rel_to_process.clone(),
                        CloudFileRecord {
                            filename: rel_to_process,
                            root_token,
                            sha1: sha,
                            timestamp: ts,
                            raw_size: bytes.len() as u64,
                            persist_state: 0,
                            platforms_to_sync: 0xFFFF_FFFF,
                        },
                    );
                    modified = true;
                }
            }
        }

        let before_len = manifest.files.len();
        manifest.files.retain(|k, _| seen_on_disk.contains(k));
        if manifest.files.len() != before_len {
            modified = true;
        }

        if modified {
            if is_first_seed && vdf_cn > 0 {
                manifest.change_number = vdf_cn;
            } else if manifest.change_number == 0 {
                manifest.change_number = 1;
            }
            // CN nunca deve ser incrementado aqui por mudanças locais no disco.
            // O CN só avança através de upload de batch da Steam ou download do Google Drive.
            let _ = self.save_manifest(account_id, app_id, &manifest);
        }

        manifest
    }

    /// Scans local Steam `userdata` (and legacy cloud_redirect folders) for new or modified
    /// save files, syncs them into the Vault storage, and returns `Vec<(rel_name, bytes)>` of modified files.
    pub fn sync_local_saves_to_vault(
        &self,
        account_id: u32,
        app_id: u32,
    ) -> Vec<(String, Vec<u8>)> {
        let mut modified = Vec::new();
        let manifest_raw = self.load_manifest_raw(account_id, app_id);
        let (_, vdf_files) = self.read_remotecache_metadata(account_id, app_id);
        let legacy_tokens = self.read_legacy_file_tokens(account_id, app_id);

        let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
        if let Some(ref steam_root) = self.steam_path {
            candidates.push((
                steam_root
                    .join("userdata")
                    .join(account_id.to_string())
                    .join(app_id.to_string())
                    .join("remote"),
                true,
            ));
            candidates.push((
                steam_root
                    .join("cloud_redirect")
                    .join("storage")
                    .join(account_id.to_string())
                    .join(app_id.to_string()),
                false,
            ));
        }
        candidates.push((
            PathBuf::from(r"C:\Backup_CloudRedirect\Steam_Folder\cloud_redirect\storage")
                .join(account_id.to_string())
                .join(app_id.to_string()),
            false,
        ));

        for (src_dir, is_userdata_remote) in candidates {
            if !src_dir.exists() {
                continue;
            }
            let mut found = Vec::new();
            collect_files_recursive(&src_dir, &src_dir, &mut found);
            for (rel_name, src_path) in found {
                let lower = rel_name.to_lowercase();
                if lower.starts_with('.')
                    || lower.contains(".cloudredirect")
                    || lower == "cn.dat"
                    || lower == "roottoken.dat"
                    || lower == "root_token.dat"
                    || lower == "filetokens.dat"
                    || lower == "file_tokens.dat"
                    || lower == "manifest.dat"
                    || lower == "deleted.dat"
                    || lower.ends_with(".tmp")
                {
                    continue;
                }
                let (_, clean_rel) = cr_proto::cloud_messages::split_root_token(&rel_name);
                let safe_rel = sanitize_rel_path(&clean_rel);
                if safe_rel.is_empty() {
                    continue;
                }

                let Some(dest) = self.resolve_file_disk_path(account_id, app_id, &safe_rel) else {
                    continue;
                };

                if !is_userdata_remote {
                    // Pastas legadas servem apenas para migração inicial quando o arquivo ainda não existe no Vault
                    if dest.exists() {
                        continue;
                    }
                } else {
                    // Para userdata/<acct>/<app>/remote: ignorar arquivos pertencentes a AutoCloud (root_token != "")
                    let file_root_tok = manifest_raw
                        .files
                        .get(&safe_rel)
                        .map(|e| e.root_token.as_str())
                        .filter(|t| !t.is_empty())
                        .or_else(|| {
                            vdf_files
                                .get(&safe_rel)
                                .map(|(t, _)| t.as_str())
                                .filter(|t| !t.is_empty())
                        })
                        .or_else(|| {
                            legacy_tokens
                                .get(&safe_rel)
                                .map(|t| t.as_str())
                                .filter(|t| !t.is_empty())
                        })
                        .unwrap_or_else(|| {
                            if vdf_files.contains_key(&safe_rel) {
                                ""
                            } else {
                                manifest_raw.default_root_token.as_str()
                            }
                        });

                    if !file_root_tok.is_empty() {
                        continue;
                    }
                }

                let Ok(src_bytes) = fs::read(&src_path) else {
                    continue;
                };

                let should_import = if dest.exists() {
                    let bytes_differ = match fs::read(&dest) {
                        Ok(dest_bytes) => dest_bytes != src_bytes,
                        Err(_) => true,
                    };
                    if !bytes_differ {
                        false
                    } else {
                        let src_mtime = fs::metadata(&src_path)
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        let dest_mtime = fs::metadata(&dest)
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        let manifest_ts = manifest_raw
                            .files
                            .get(&safe_rel)
                            .map(|e| e.timestamp)
                            .unwrap_or(0);
                        let vault_ref_ts = dest_mtime.max(manifest_ts);
                        src_mtime > vault_ref_ts
                    }
                } else {
                    true
                };

                if should_import {
                    if self
                        .write_save_file(account_id, app_id, &safe_rel, &src_bytes)
                        .is_ok()
                    {
                        modified.push((safe_rel, src_bytes));
                    }
                }
            }
        }

        modified
    }

    /// Imports any missing or modified save files from Steam userdata into the Vault.
    fn seed_from_steam_userdata_if_present(&self, account_id: u32, app_id: u32) {
        let _ = self.sync_local_saves_to_vault(account_id, app_id);
    }

    fn read_legacy_file_tokens(&self, account_id: u32, app_id: u32) -> HashMap<String, String> {
        let mut out = HashMap::new();
        let mut dirs = Vec::new();
        if let Some(ref steam_root) = self.steam_path {
            dirs.push(
                steam_root
                    .join("cloud_redirect")
                    .join("storage")
                    .join(account_id.to_string())
                    .join(app_id.to_string()),
            );
            dirs.push(
                steam_root
                    .join("cloud_redirect")
                    .join("metadata")
                    .join(account_id.to_string())
                    .join(app_id.to_string()),
            );
        }
        dirs.push(
            PathBuf::from(r"C:\Backup_CloudRedirect\Steam_Folder\cloud_redirect\storage")
                .join(account_id.to_string())
                .join(app_id.to_string()),
        );
        dirs.push(
            PathBuf::from(r"C:\Backup_CloudRedirect\Steam_Folder\cloud_redirect\metadata")
                .join(account_id.to_string())
                .join(app_id.to_string()),
        );

        for d in dirs {
            for fname in ["file_tokens.cloudredirect", "file_tokens.dat"] {
                let p = d.join(fname);
                if let Ok(content) = fs::read_to_string(&p) {
                    for line in content.lines() {
                        let line = line.trim_end_matches(&['\r', '\n'][..]);
                        if let Some((clean, tok)) = line.split_once('\t') {
                            let clean = sanitize_rel_path(clean);
                            if !clean.is_empty() && !tok.is_empty() {
                                out.entry(clean).or_insert_with(|| tok.to_string());
                            }
                        }
                    }
                }
            }
        }
        out
    }

    pub fn read_remotecache_records(
        &self,
        account_id: u32,
        app_id: u32,
    ) -> HashMap<String, CloudFileRecord> {
        let mut out = HashMap::new();
        let Some(ref steam_root) = self.steam_path else {
            return out;
        };
        let vdf_path = steam_root
            .join("userdata")
            .join(account_id.to_string())
            .join(app_id.to_string())
            .join("remotecache.vdf");
        let Ok(content) = fs::read_to_string(vdf_path) else {
            return out;
        };

        let app_str = app_id.to_string();
        let mut current_file: Option<String> = None;
        let mut cur_root_id: u32 = 0;
        let mut cur_time: u64 = 0;
        let mut cur_size: u64 = 0;
        let mut cur_sha = [0u8; 20];

        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed == "}" {
                if let Some(fname) = current_file.take() {
                    let (tok, clean) = cr_proto::cloud_messages::split_root_token(&fname);
                    if !clean.is_empty() {
                        let effective_tok = if !tok.is_empty() {
                            tok
                        } else {
                            root_id_to_token(cur_root_id)
                        };
                        out.insert(
                            clean.clone(),
                            CloudFileRecord {
                                filename: clean,
                                root_token: effective_tok,
                                sha1: cur_sha,
                                timestamp: cur_time,
                                raw_size: cur_size,
                                persist_state: 0,
                                platforms_to_sync: 0xFFFF_FFFF,
                            },
                        );
                    }
                }
                continue;
            }
            let parts: Vec<&str> = trimmed.split('"').collect();
            if parts.len() >= 4 {
                let key = parts[1];
                let val = parts[3];
                if current_file.is_some() {
                    if key.eq_ignore_ascii_case("root") {
                        cur_root_id = val.parse::<u32>().unwrap_or(0);
                    } else if key.eq_ignore_ascii_case("remotetime")
                        || (key.eq_ignore_ascii_case("time") && cur_time == 0)
                    {
                        cur_time = val.parse::<u64>().unwrap_or(0);
                    } else if key.eq_ignore_ascii_case("size") {
                        cur_size = val.parse::<u64>().unwrap_or(0);
                    } else if key.eq_ignore_ascii_case("sha") {
                        if let Some(vec) = cr_proto::sha1::from_hex(val) {
                            if vec.len() == 20 {
                                cur_sha.copy_from_slice(&vec);
                            }
                        }
                    }
                }
            } else if parts.len() >= 2 && current_file.is_none() {
                let key = parts[1];
                if key != app_str && !key.is_empty() {
                    current_file = Some(key.to_string());
                    cur_root_id = 0;
                    cur_time = 0;
                    cur_size = 0;
                    cur_sha = [0u8; 20];
                }
            }
        }
        out
    }

    fn read_remotecache_metadata(
        &self,
        account_id: u32,
        app_id: u32,
    ) -> (Option<u64>, HashMap<String, (String, u64)>) {
        let mut cn_opt = None;
        let mut files_meta = HashMap::new();
        let Some(ref steam_root) = self.steam_path else {
            return (None, files_meta);
        };
        let vdf_path = steam_root
            .join("userdata")
            .join(account_id.to_string())
            .join(app_id.to_string())
            .join("remotecache.vdf");
        let Ok(content) = fs::read_to_string(vdf_path) else {
            return (None, files_meta);
        };

        let app_str = app_id.to_string();
        let mut current_file: Option<String> = None;
        let mut cur_root_id: u32 = 0;
        let mut cur_time: u64 = 0;

        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed == "}" {
                if let Some(fname) = current_file.take() {
                    let (tok, clean) = cr_proto::cloud_messages::split_root_token(&fname);
                    if !clean.is_empty() {
                        let effective_tok = if !tok.is_empty() {
                            tok
                        } else {
                            root_id_to_token(cur_root_id)
                        };
                        files_meta.insert(clean, (effective_tok, cur_time));
                    }
                }
                continue;
            }
            let parts: Vec<&str> = trimmed.split('"').collect();
            if parts.len() >= 4 {
                let key = parts[1];
                let val = parts[3];
                if current_file.is_none() && key.eq_ignore_ascii_case("ChangeNumber") {
                    if let Ok(cn) = val.parse::<u64>() {
                        cn_opt = Some(cn);
                    }
                } else if current_file.is_some() {
                    if key.eq_ignore_ascii_case("root") {
                        cur_root_id = val.parse::<u32>().unwrap_or(0);
                    } else if key.eq_ignore_ascii_case("remotetime")
                        || (key.eq_ignore_ascii_case("time") && cur_time == 0)
                    {
                        cur_time = val.parse::<u64>().unwrap_or(0);
                    }
                }
            } else if parts.len() >= 2 && current_file.is_none() {
                let key = parts[1];
                if key != app_str && !key.is_empty() {
                    current_file = Some(key.to_string());
                    cur_root_id = 0;
                    cur_time = 0;
                }
            }
        }
        (cn_opt, files_meta)
    }

    pub fn parse_app_manifest_str(content: &str) -> AppManifest {
        let parsed = cr_common::manifest::parse_manifest(content);
        AppManifest {
            change_number: parsed.change_number,
            app_build_id: parsed.app_build_id,
            default_root_token: parsed.default_root_token,
            files: parsed
                .files
                .into_iter()
                .map(|(k, v)| {
                    (
                        k,
                        CloudFileRecord {
                            filename: v.filename,
                            root_token: v.root_token,
                            sha1: v.sha1,
                            timestamp: v.timestamp,
                            raw_size: v.raw_size,
                            persist_state: 0,
                            platforms_to_sync: v.platforms_to_sync,
                        },
                    )
                })
                .collect(),
        }
    }

    pub fn serialize_app_manifest(manifest: &AppManifest) -> String {
        let data = cr_common::manifest::ManifestData {
            change_number: manifest.change_number,
            app_build_id: manifest.app_build_id,
            default_root_token: manifest.default_root_token.clone(),
            files: manifest
                .files
                .iter()
                .map(|(_, v)| {
                    let (tok, clean) = cr_proto::cloud_messages::split_root_token(&v.filename);
                    let filename = if !clean.is_empty() { clean } else { v.filename.clone() };
                    let root_token = if !tok.is_empty() {
                        tok
                    } else if !v.root_token.is_empty() {
                        v.root_token.clone()
                    } else {
                        manifest.default_root_token.clone()
                    };
                    (
                        filename.clone(),
                        cr_common::manifest::ManifestFileRecord {
                            filename,
                            root_token,
                            sha1: v.sha1,
                            timestamp: v.timestamp,
                            raw_size: v.raw_size,
                            platforms_to_sync: v.platforms_to_sync,
                        },
                    )
                })
                .collect(),
        };
        cr_common::manifest::serialize_manifest(&data)
    }

    pub fn load_manifest_raw(&self, account_id: u32, app_id: u32) -> AppManifest {
        let path = self.manifest_path(account_id, app_id);
        let mut content = fs::read_to_string(&path);
        if content.is_err() && path.exists() {
            // Mitigação contra corrida de I/O no Windows: reintenta brevemente se o arquivo estiver bloqueado temporariamente
            for _ in 0..3 {
                std::thread::sleep(std::time::Duration::from_millis(15));
                content = fs::read_to_string(&path);
                if content.is_ok() {
                    break;
                }
            }
        }
        let Ok(s) = content else {
            return AppManifest::default();
        };
        Self::parse_app_manifest_str(&s)
    }

    pub fn load_cloud_manifest(&self, account_id: u32, app_id: u32) -> Option<AppManifest> {
        let path = self.cloud_manifest_path(account_id, app_id);
        let mut content = fs::read_to_string(&path);
        if content.is_err() && path.exists() {
            for _ in 0..3 {
                std::thread::sleep(std::time::Duration::from_millis(15));
                content = fs::read_to_string(&path);
                if content.is_ok() {
                    break;
                }
            }
        }
        let s = content.ok()?;
        Some(Self::parse_app_manifest_str(&s))
    }

    pub fn save_cloud_manifest(
        &self,
        account_id: u32,
        app_id: u32,
        manifest: &AppManifest,
    ) -> std::io::Result<()> {
        let dir = self.app_dir(account_id, app_id);
        fs::create_dir_all(&dir)?;
        let path = self.cloud_manifest_path(account_id, app_id);
        let tmp_path = path.with_extension("tsv.tmp");
        let out = Self::serialize_app_manifest(manifest);
        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(out.as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&tmp_path, &path)?;
        Ok(())
    }

    pub fn save_manifest(
        &self,
        account_id: u32,
        app_id: u32,
        manifest: &AppManifest,
    ) -> std::io::Result<()> {
        let dir = self.app_dir(account_id, app_id);
        fs::create_dir_all(&dir)?;
        let path = self.manifest_path(account_id, app_id);
        let tmp_path = path.with_extension("tsv.tmp");
        let out = Self::serialize_app_manifest(manifest);
        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(out.as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&tmp_path, &path)?;
        Ok(())
    }

    /// Promotes `cloud_manifest.tsv` into local `manifest.tsv` (`local_cn = cloud_cn`) ONLY when
    /// 100% of files declared in `cloud_manifest` exist on disk in `vault/files/` with matching SHA-1
    /// (opportunistically seeding from the game's local path if an identical SHA-1 already exists locally).
    pub fn try_promote_cloud_manifest_if_complete(&self, account_id: u32, app_id: u32) -> bool {
        let Some(cloud_m) = self.load_cloud_manifest(account_id, app_id) else {
            return false;
        };
        let local_m = self.load_manifest_raw(account_id, app_id);
        if cloud_m.change_number <= local_m.change_number && self.manifest_path(account_id, app_id).exists() {
            return false;
        }

        for (rel_key, rec) in &cloud_m.files {
            let vault_has_exact = self
                .read_save_file(account_id, app_id, rel_key)
                .map(|b| b.len() as u64 == rec.raw_size && sha1_digest(&b) == rec.sha1)
                .unwrap_or(false);

            if vault_has_exact {
                continue;
            }

            // Se o arquivo local do jogo (AutoCloud ou userdata/remote) já tiver exatamente o mesmo SHA-1,
            // copia para o Vault sem precisar baixar novamente da nuvem.
            let seeded_from_local = self
                .resolve_autocloud_local_path(account_id, app_id, &rec.root_token, rel_key)
                .and_then(|lp| fs::read(lp).ok())
                .filter(|b| b.len() as u64 == rec.raw_size && sha1_digest(b) == rec.sha1)
                .and_then(|b| self.write_save_file(account_id, app_id, rel_key, &b).ok())
                .is_some();

            if !seeded_from_local {
                return false;
            }
        }

        self.save_manifest(account_id, app_id, &cloud_m).is_ok()
    }

    pub fn write_save_file(
        &self,
        account_id: u32,
        app_id: u32,
        clean_filename: &str,
        data: &[u8],
    ) -> std::io::Result<[u8; 20]> {
        let Some(target) = self.resolve_file_disk_path(account_id, app_id, clean_filename) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid filename",
            ));
        };
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_target = target.with_extension("cr_tmp");
        {
            let mut f = File::create(&tmp_target)?;
            f.write_all(data)?;
            f.sync_all()?;
        }
        fs::rename(&tmp_target, &target)?;
        Ok(sha1_digest(data))
    }

    pub fn read_save_file(
        &self,
        account_id: u32,
        app_id: u32,
        clean_filename: &str,
    ) -> Option<Vec<u8>> {
        let target = self.resolve_file_disk_path(account_id, app_id, clean_filename)?;
        let mut f = File::open(target).ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        Some(buf)
    }

    pub fn delete_save_file(&self, account_id: u32, app_id: u32, clean_filename: &str) -> bool {
        let Some(target) = self.resolve_file_disk_path(account_id, app_id, clean_filename) else {
            return false;
        };
        fs::remove_file(target).is_ok()
    }

    pub fn stats_path(&self, account_id: u32, app_id: u32) -> PathBuf {
        self.app_dir(account_id, app_id).join("stats.json")
    }

    pub fn load_stats(&self, account_id: u32, app_id: u32) -> Option<cr_common::stats::GameStatsData> {
        let p = self.stats_path(account_id, app_id);
        let bytes = fs::read(p).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save_stats(
        &self,
        account_id: u32,
        app_id: u32,
        stats: &cr_common::stats::GameStatsData,
    ) -> std::io::Result<()> {
        let p = self.stats_path(account_id, app_id);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(stats)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        fs::write(p, bytes)
    }
}

fn write_bytes_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp_path = path.with_extension("tmp");
    {
        let mut file = File::create(&tmp_path)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    let mut last_err = None;
    for attempt in 0..3 {
        match fs::rename(&tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
            }
        }
    }
    match fs::write(path, data) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp_path);
            Ok(())
        }
        Err(write_err) => {
            let _ = fs::remove_file(&tmp_path);
            Err(last_err.unwrap_or(write_err))
        }
    }
}

fn read_string_with_retry(path: &Path) -> Option<String> {
    let mut content = fs::read_to_string(path);
    if content.is_err() && path.exists() {
        for _ in 0..3 {
            std::thread::sleep(std::time::Duration::from_millis(15));
            content = fs::read_to_string(path);
            if content.is_ok() {
                break;
            }
        }
    }
    content.ok()
}

fn collect_files_recursive(base: &Path, current: &Path, out: &mut Vec<(String, PathBuf)>) {
    cr_common::fs_utils::collect_files_recursive(base, current, out);
}

pub fn root_id_to_token(root_id: u32) -> String {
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

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_700_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_autocloud_ignores_stale_userdata_remote() {
        let base = std::env::temp_dir().join(format!("ck_vault_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let vault_dir = base.join("vault");
        let steam_dir = base.join("steam");
        let acct = 182447275u32;
        let app = 3010850u32;

        let vault = VaultStorage::new(vault_dir, Some(steam_dir.clone()));
        let rel = "Microsoft/Gears of War E-Day/Saves/76561198142713003/GearsCheckpoint0_1.sav";

        // Grava save novo no Vault com root_token %WinAppDataLocal%
        let new_bytes = b"NEW_AUTOCLOUD_SAVE_V2";
        let sha = vault.write_save_file(acct, app, rel, new_bytes).unwrap();
        let mut manifest = AppManifest {
            change_number: 5,
            app_build_id: 100,
            default_root_token: "%WinAppDataLocal%".to_string(),
            files: HashMap::new(),
        };
        manifest.files.insert(
            rel.to_string(),
            CloudFileRecord {
                filename: rel.to_string(),
                root_token: "%WinAppDataLocal%".to_string(),
                sha1: sha,
                timestamp: now_unix(),
                raw_size: new_bytes.len() as u64,
                persist_state: 0,
                platforms_to_sync: 0xFFFF_FFFF,
            },
        );
        vault.save_manifest(acct, app, &manifest).unwrap();

        // Cria cópia órfã antiga dentro de Steam/userdata/<acct>/<app>/remote/
        let remote_copy = steam_dir
            .join("userdata")
            .join(acct.to_string())
            .join(app.to_string())
            .join("remote")
            .join(rel);
        fs::create_dir_all(remote_copy.parent().unwrap()).unwrap();
        fs::write(&remote_copy, b"STALE_USERDATA_COPY_V1").unwrap();

        // sync_local_saves_to_vault deve ignorar completamente userdata/remote para jogos AutoCloud
        let modified = vault.sync_local_saves_to_vault(acct, app);
        assert!(modified.is_empty());
        assert_eq!(
            vault.read_save_file(acct, app, rel).unwrap(),
            new_bytes.to_vec()
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_legacy_backup_does_not_overwrite_existing_vault_save() {
        let base = std::env::temp_dir().join(format!("ck_legacy_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let vault_dir = base.join("vault");
        let steam_dir = base.join("steam");
        let acct = 12345u32;
        let app = 480u32;

        let vault = VaultStorage::new(vault_dir, Some(steam_dir.clone()));
        vault
            .write_save_file(acct, app, "save01.dat", b"CURRENT_VAULT_SAVE")
            .unwrap();

        let legacy_file = steam_dir
            .join("cloud_redirect")
            .join("storage")
            .join(acct.to_string())
            .join(app.to_string())
            .join("save01.dat");
        fs::create_dir_all(legacy_file.parent().unwrap()).unwrap();
        fs::write(&legacy_file, b"OLD_LEGACY_SAVE").unwrap();

        let modified = vault.sync_local_saves_to_vault(acct, app);
        assert!(modified.is_empty());
        assert_eq!(
            vault.read_save_file(acct, app, "save01.dat").unwrap(),
            b"CURRENT_VAULT_SAVE".to_vec()
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_pending_manifest_atomic_roundtrip_list_and_clear() {
        let base = std::env::temp_dir().join(format!(
            "ck_pending_manifest_s1_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let vault = VaultStorage::new(base.join("vault"), None);

        let acct = 182447275u32;
        let app = 3010850u32;
        let mut manifest = AppManifest {
            change_number: 42,
            app_build_id: 19482711,
            default_root_token: "%WinAppDataLocal%".to_string(),
            files: HashMap::new(),
        };
        manifest.files.insert(
            "slot0.sav".to_string(),
            CloudFileRecord {
                filename: "slot0.sav".to_string(),
                root_token: "%WinAppDataLocal%".to_string(),
                sha1: sha1_digest(b"SAVE_DATA"),
                timestamp: 1_700_000_123,
                raw_size: 9,
                persist_state: 0,
                platforms_to_sync: 0xFFFF_FFFF,
            },
        );

        vault.save_pending_manifest(acct, app, &manifest).unwrap();
        assert!(vault.pending_manifest_path(acct, app).is_file());

        let loaded = vault
            .load_pending_manifest(acct, app)
            .expect("pending_manifest.tsv must load");
        assert_eq!(loaded.change_number, 42);
        assert_eq!(loaded.app_build_id, 19482711);
        assert_eq!(loaded.default_root_token, "%WinAppDataLocal%");
        assert_eq!(loaded.files.len(), 1);
        assert_eq!(loaded.files["slot0.sav"].raw_size, 9);

        assert_eq!(vault.list_pending_manifest_apps(None), vec![(acct, app)]);
        assert_eq!(
            vault.list_pending_manifest_apps(Some(acct)),
            vec![(acct, app)]
        );
        assert!(vault.list_pending_manifest_apps(Some(999999)).is_empty());

        vault.clear_pending_manifest(acct, app);
        assert!(!vault.pending_manifest_path(acct, app).exists());
        assert!(vault.load_pending_manifest(acct, app).is_none());
        assert!(vault.list_pending_manifest_apps(None).is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_discover_real_accounts_ignores_0_and_1_and_detects_ambiguity() {
        let base = std::env::temp_dir().join(format!(
            "ck_discover_accts_s2_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let vault_dir = base.join("vault");
        let steam_dir = base.join("steam");
        let vault = VaultStorage::new(vault_dir.clone(), Some(steam_dir.clone()));

        // (a) No accounts
        assert!(vault.discover_real_accounts().is_empty());

        // (b) Folders 0, 1, and 182447275 -> only [182447275]
        fs::create_dir_all(vault_dir.join("0")).unwrap();
        fs::create_dir_all(vault_dir.join("1")).unwrap();
        fs::create_dir_all(vault_dir.join("182447275")).unwrap();
        fs::create_dir_all(steam_dir.join("userdata").join("0")).unwrap();
        fs::create_dir_all(steam_dir.join("userdata").join("1")).unwrap();
        assert_eq!(vault.discover_real_accounts(), vec![182447275]);

        // (c) Two real accounts (one in vault, one in steam/userdata) -> sorted both
        fs::create_dir_all(steam_dir.join("userdata").join("99887766")).unwrap();
        assert_eq!(vault.discover_real_accounts(), vec![99887766, 182447275]);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_s9_pending_upload_stats_flag_and_digest_consolidation_and_valve_filtering() {
        let base = std::env::temp_dir().join(format!(
            "ck_pending_s9_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let vault = VaultStorage::new(base.join("vault"), None);

        let acct = 182447275u32;
        let app = 457140u32;

        // First intent: upload a.sav, b.sav; delete old.sav
        let intent1 = PendingUploadIntent {
            base_cn: 5,
            assigned_cn: 6,
            app_build_id: 100,
            pending_files: vec!["saves/a.sav".into(), "saves/b.sav".into(), "saves/a.sav".into()],
            deleted_files: vec!["saves/old.sav".into()],
            created_at_unix: 1_700_000_000,
        };
        vault.save_pending_upload(acct, app, &intent1).unwrap();

        // Second rapid event on same game: recreate old.sav, delete b.sav, add c.sav, CN=7
        let intent2 = PendingUploadIntent {
            base_cn: 6,
            assigned_cn: 7,
            app_build_id: 101,
            pending_files: vec!["saves/old.sav".into(), "saves/c.sav".into()],
            deleted_files: vec!["saves/b.sav".into()],
            created_at_unix: 1_700_000_010,
        };
        vault.save_pending_upload(acct, app, &intent2).unwrap();

        let consolidated = vault.load_pending_upload(acct, app).expect("consolidated intent");
        assert_eq!(consolidated.base_cn, 5, "must preserve lowest base_cn");
        assert_eq!(consolidated.assigned_cn, 7, "must advance to highest assigned_cn");
        assert_eq!(consolidated.app_build_id, 101);
        assert_eq!(
            consolidated.pending_files,
            vec!["saves/a.sav", "saves/c.sav", "saves/old.sav"]
        );
        assert_eq!(consolidated.deleted_files, vec!["saves/b.sav"]);

        // Valve system AppIDs & account <= 1 must be ignored by listing functions (R02)
        for sys_app in [0u32, 7, 760, 241100, 241300] {
            vault.save_pending_upload(acct, sys_app, &intent1).unwrap();
            vault.mark_pending_stats(acct, sys_app).unwrap();
        }
        vault.save_pending_upload(0, app, &intent1).unwrap();
        vault.save_pending_upload(1, app, &intent1).unwrap();
        vault.mark_pending_stats(acct, app).unwrap();

        assert_eq!(vault.list_pending_upload_apps(None), vec![(acct, app)]);
        assert_eq!(vault.list_pending_upload_apps(Some(acct)), vec![(acct, app)]);
        assert!(vault.list_pending_upload_apps(Some(99999)).is_empty());
        assert_eq!(vault.list_pending_stats_apps(None), vec![(acct, app)]);
        assert_eq!(vault.list_pending_stats_apps(Some(acct)), vec![(acct, app)]);

        // Stats synced digest atomic roundtrip
        vault.save_stats_synced_digest(acct, app, "abcdef0123456789").unwrap();
        assert_eq!(
            vault.load_stats_synced_digest(acct, app).as_deref(),
            Some("abcdef0123456789")
        );

        // Clearing removes files cleanly and never contaminates files/ or manifest.tsv
        vault.clear_pending_upload(acct, app);
        vault.clear_pending_stats(acct, app);
        assert!(vault.load_pending_upload(acct, app).is_none());
        assert!(vault.list_pending_upload_apps(None).is_empty());
        assert!(vault.list_pending_stats_apps(None).is_empty());
        assert!(!vault.files_dir(acct, app).exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_g2_save_pending_upload_excluding_removes_completed_files() {
        let base = std::env::temp_dir().join(format!(
            "chronokeep_vault_g2_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let vault = VaultStorage::new(base.clone(), None);
        let acct = 550002u32;
        let app = 457140u32;

        let initial = PendingUploadIntent {
            base_cn: 10,
            assigned_cn: 11,
            app_build_id: 1,
            pending_files: vec!["a.sav".into(), "b.sav".into(), "c.sav".into()],
            deleted_files: Vec::new(),
            created_at_unix: 1000,
        };
        vault.save_pending_upload(acct, app, &initial).unwrap();

        // Partial retry uploaded a.sav and b.sav; only c.sav remains + a new d.sav arrived
        let mut done = std::collections::HashSet::new();
        done.insert("a.sav".to_string());
        done.insert("b.sav".to_string());
        let remaining = PendingUploadIntent {
            base_cn: 10,
            assigned_cn: 12,
            app_build_id: 1,
            pending_files: vec!["c.sav".into(), "d.sav".into()],
            deleted_files: Vec::new(),
            created_at_unix: 1001,
        };
        vault
            .save_pending_upload_excluding(acct, app, &remaining, &done)
            .unwrap();

        let loaded = vault.load_pending_upload(acct, app).unwrap();
        assert_eq!(loaded.pending_files, vec!["c.sav", "d.sav"]);
        let _ = fs::remove_dir_all(&base);
    }
}

