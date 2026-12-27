//! Automatic update verification and deployment for ChronoKeep components.
//! Supports decoupled updates of ChronoKeep (GUI), chrono-daemon, and chronokeep.dll.

use crate::i18n::Lang;
use crate::installer::deploy_bytes_safe;
use crate::service_mgr::{
    close_steam_and_wait, is_process_running, kill_process_and_wait, launch_steam,
    start_service_from_gui, stop_service_from_gui,
};
use cr_common::config::resolve_service_port;
use cr_common::http::https_download_url;
use cr_proto::sha256::{sha256_file, sha256_hex};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[cfg(target_os = "windows")]
use crate::win32::CREATE_NO_WINDOW;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

const STABLE_VERSIONS_URL: &str =
    "https://raw.githubusercontent.com/leufrasiojunior/ChronoKeep/main/versions.json";
const BETA_VERSIONS_URL: &str =
    "https://raw.githubusercontent.com/leufrasiojunior/ChronoKeep/beta/versions.json";

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    Stable,
    Beta,
}

impl UpdateChannel {
    pub fn as_str(&self) -> &'static str {
        match self {
            UpdateChannel::Stable => "stable",
            UpdateChannel::Beta => "beta",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("beta") {
            UpdateChannel::Beta
        } else {
            UpdateChannel::Stable
        }
    }

    pub fn is_beta(self) -> bool {
        matches!(self, UpdateChannel::Beta)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub beta: Option<u32>,
}

impl SemVer {
    pub fn is_prerelease(&self) -> bool {
        self.beta.is_some()
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.beta, other.beta) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(&b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Parses a ChronoKeep SemVer string (`vX.Y.Z`, `X.Y.Z`, `vX.Y`, or `vX.Y.Z-beta.N` with `N >= 1`
/// and no leading zeros).
/// Tolerates an optional component prefix (`gui-`, `daemon-`, `bridge-`) or trailing component
/// suffix (`-gui`, `-daemon`, `-bridge`), but not both simultaneously.
/// Rejects non-beta pre-releases (`-rc.1`, `-alpha.1`), `beta.0`, `beta.01`, and non-version strings.
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let lower_head = trimmed.to_ascii_lowercase();
    let (without_prefix, had_prefix) = if lower_head.starts_with("gui-") {
        (&trimmed[4..], true)
    } else if lower_head.starts_with("daemon-") {
        (&trimmed[7..], true)
    } else if lower_head.starts_with("bridge-") {
        (&trimmed[7..], true)
    } else {
        (trimmed, false)
    };

    let without_v = without_prefix
        .strip_prefix('v')
        .or_else(|| without_prefix.strip_prefix('V'))
        .unwrap_or(without_prefix);

    if without_v.is_empty() || !without_v.as_bytes()[0].is_ascii_digit() {
        return None;
    }

    let stripped = if had_prefix {
        without_v
    } else {
        let lower_tail = without_v.to_ascii_lowercase();
        if lower_tail.ends_with("-gui") {
            &without_v[..without_v.len() - 4]
        } else if lower_tail.ends_with("-daemon") {
            &without_v[..without_v.len() - 7]
        } else if lower_tail.ends_with("-bridge") {
            &without_v[..without_v.len() - 7]
        } else {
            without_v
        }
    };

    let (base, pre_opt) = match stripped.split_once('-') {
        Some((b, p)) => (b, Some(p)),
        None => (stripped, None),
    };

    let segs: Vec<&str> = base.split('.').collect();
    if segs.len() < 2 || segs.len() > 3 {
        return None;
    }
    if segs
        .iter()
        .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }

    let major = segs[0].parse::<u32>().ok()?;
    let minor = segs[1].parse::<u32>().ok()?;
    let patch = if segs.len() == 3 {
        segs[2].parse::<u32>().ok()?
    } else {
        0
    };

    let beta = match pre_opt {
        None => None,
        Some(pre) => {
            let (tag, num_str) = pre.split_once('.')?;
            if !tag.eq_ignore_ascii_case("beta") {
                return None;
            }
            if num_str.is_empty()
                || num_str.starts_with('0')
                || !num_str.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let n = num_str.parse::<u32>().ok()?;
            if n == 0 {
                return None;
            }
            Some(n)
        }
    };

    Some(SemVer {
        major,
        minor,
        patch,
        beta,
    })
}

pub fn is_beta_version(raw: &str) -> bool {
    parse_semver(raw).map(|v| v.is_prerelease()).unwrap_or(false)
}

pub fn is_remote_newer(current: &str, remote: &str) -> bool {
    match (parse_semver(current), parse_semver(remote)) {
        (Some(cur), Some(rem)) => rem > cur,
        _ => false,
    }
}

pub(crate) fn load_update_channel_from_paths(
    prefs_path: &Path,
    ini_path: Option<&Path>,
) -> UpdateChannel {
    if let Ok(content) = fs::read_to_string(prefs_path) {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case("update_channel") && !v.trim().is_empty() {
                    return UpdateChannel::from_str_lossy(v);
                }
            }
        }
    }

    if let Some(ini) = ini_path {
        if let Ok(content) = fs::read_to_string(ini) {
            for line in content.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("update_channel") && !v.trim().is_empty() {
                        return UpdateChannel::from_str_lossy(v);
                    }
                }
            }
        }
    }

    UpdateChannel::Stable
}

pub(crate) fn save_update_channel_to_paths(
    channel: UpdateChannel,
    prefs_path: &Path,
    ini_path: Option<&Path>,
) {
    let canonical = channel.as_str();

    if let Some(parent) = prefs_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut lines = Vec::new();
    let mut updated = false;
    if let Ok(content) = fs::read_to_string(prefs_path) {
        for line in content.lines() {
            let trimmed = line.trim();
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case("update_channel") {
                    lines.push(format!("update_channel={}", canonical));
                    updated = true;
                    continue;
                }
            }
            if !trimmed.is_empty() {
                lines.push(trimmed.to_string());
            }
        }
    }
    if !updated {
        lines.push(format!("update_channel={}", canonical));
    }
    let _ = fs::write(prefs_path, lines.join("\r\n") + "\r\n");

    if let Some(ini) = ini_path {
        if ini.exists() {
            if let Ok(content) = fs::read_to_string(ini) {
                let mut ini_lines = Vec::new();
                let mut ini_updated = false;
                for line in content.lines() {
                    let trimmed = line.trim();
                    if let Some((k, _)) = trimmed.split_once('=') {
                        if k.trim().eq_ignore_ascii_case("update_channel") {
                            ini_lines.push(format!("update_channel={}", canonical));
                            ini_updated = true;
                            continue;
                        }
                    }
                    ini_lines.push(line.to_string());
                }
                if !ini_updated {
                    ini_lines.push(format!("update_channel={}", canonical));
                }
                let _ = fs::write(ini, ini_lines.join("\r\n") + "\r\n");
            }
        }
    }
}

pub fn load_update_channel_pref(steam_dir: Option<&Path>) -> UpdateChannel {
    let prefs_file = crate::commands::get_gui_prefs_path();
    let ini_path = steam_dir.map(|s| s.join("chronokeep.ini"));
    load_update_channel_from_paths(&prefs_file, ini_path.as_deref())
}

pub fn save_update_channel_pref(channel: UpdateChannel, steam_dir: Option<&Path>) {
    let prefs_file = crate::commands::get_gui_prefs_path();
    let ini_path = steam_dir.map(|s| s.join("chronokeep.ini"));
    save_update_channel_to_paths(channel, &prefs_file, ini_path.as_deref());
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ManifestComponent {
    pub filename: String,
    pub sha256: String,
    pub download_url: String,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RemoteManifest {
    pub release_version: String,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    pub components: HashMap<String, ManifestComponent>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ComponentUpdateInfo {
    pub id: String,               // "gui", "daemon", "bridge"
    pub name: String,             // "ChronoKeep (Painel)", "chrono-daemon (Serviço)", "chronokeep.dll (Bridge Steam)"
    pub current_version: String,  // e.g. "v1.0.5", "v1.1.0-beta.1", "Instalado", "Não Instalado"
    pub latest_version: String,   // e.g. "v1.1.0"
    pub current_hash: String,     // Local SHA-256
    pub latest_hash: String,      // Remote SHA-256
    pub status: String,           // "up_to_date", "update_available", "not_installed", "error"
    pub download_url: String,
    pub filename: String,
    #[serde(default)]
    pub current_is_beta: bool,
    #[serde(default)]
    pub latest_is_beta: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct UpdateCheckResult {
    pub success: bool,
    pub message: String,
    pub release_tag: String,
    pub has_updates: bool,
    pub components: Vec<ComponentUpdateInfo>,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub has_beta_updates: bool,
    #[serde(default)]
    pub installed_is_beta: bool,
    #[serde(default)]
    pub beta_on_stable_waiting: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct UpdateApplyResult {
    pub success: bool,
    pub message: String,
    pub component_id: String,
    pub restart_required: bool,
}

#[derive(Clone, Debug)]
pub struct LocalComponentSnapshot {
    pub version: String,
    pub hash: String,
    pub installed: bool,
}

#[derive(Clone, Debug)]
pub struct LocalInstallSnapshot {
    pub gui: LocalComponentSnapshot,
    pub daemon: LocalComponentSnapshot,
    pub bridge: LocalComponentSnapshot,
}

fn manifest_component_for_key<'a>(
    manifest: &'a RemoteManifest,
    canonical_key: &str,
) -> Option<&'a ManifestComponent> {
    if canonical_key == "bridge_dll" || canonical_key == "bridge" {
        manifest
            .components
            .get("bridge")
            .or_else(|| manifest.components.get("bridge_dll"))
    } else {
        manifest.components.get(canonical_key)
    }
}

fn effective_component_version<'a>(
    manifest: &'a RemoteManifest,
    comp: &'a ManifestComponent,
) -> &'a str {
    comp.version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&manifest.release_version)
}

/// Merges Stable and Beta manifests component-by-component, selecting the strictly
/// higher SemVer per component (preferring Stable on equal versions or promotion).
pub fn merge_manifests_for_beta(
    stable: &RemoteManifest,
    beta: &RemoteManifest,
) -> RemoteManifest {
    let mut merged_components = HashMap::new();
    let mut best_ver: Option<(SemVer, String)> = None;
    let mut beta_won_any = false;

    for key in ["gui", "daemon", "bridge_dll"] {
        let stable_comp = manifest_component_for_key(stable, key);
        let beta_comp = manifest_component_for_key(beta, key);

        let chosen: Option<(ManifestComponent, String, bool)> = match (stable_comp, beta_comp) {
            (Some(sc), Some(bc)) => {
                let s_ver = effective_component_version(stable, sc);
                let b_ver = effective_component_version(beta, bc);
                let beta_wins = match (parse_semver(b_ver), parse_semver(s_ver)) {
                    (Some(b_sv), Some(s_sv)) => b_sv > s_sv,
                    (Some(_), None) => true,
                    _ => false,
                };
                if beta_wins {
                    let mut c = bc.clone();
                    c.version = Some(b_ver.to_string());
                    Some((c, b_ver.to_string(), true))
                } else {
                    let mut c = sc.clone();
                    c.version = Some(s_ver.to_string());
                    Some((c, s_ver.to_string(), false))
                }
            }
            (Some(sc), None) => {
                let s_ver = effective_component_version(stable, sc);
                let mut c = sc.clone();
                c.version = Some(s_ver.to_string());
                Some((c, s_ver.to_string(), false))
            }
            (None, Some(bc)) => {
                let b_ver = effective_component_version(beta, bc);
                let mut c = bc.clone();
                c.version = Some(b_ver.to_string());
                Some((c, b_ver.to_string(), true))
            }
            (None, None) => None,
        };

        if let Some((comp, eff_ver, from_beta)) = chosen {
            if from_beta {
                beta_won_any = true;
            }
            if let Some(sv) = parse_semver(&eff_ver) {
                let should_replace = match &best_ver {
                    None => true,
                    Some((cur_sv, _)) => sv > *cur_sv,
                };
                if should_replace {
                    best_ver = Some((sv, eff_ver));
                }
            }
            merged_components.insert(key.to_string(), comp);
        }
    }

    let release_version = if let Some((_, best_str)) = best_ver {
        best_str
    } else if is_remote_newer(&stable.release_version, &beta.release_version) {
        beta.release_version.clone()
    } else {
        stable.release_version.clone()
    };

    let published_at = if beta_won_any {
        beta.published_at.clone().or_else(|| stable.published_at.clone())
    } else {
        stable.published_at.clone().or_else(|| beta.published_at.clone())
    };

    RemoteManifest {
        release_version,
        channel: Some("beta".to_string()),
        published_at,
        components: merged_components,
    }
}

fn fetch_manifest_url(url: &str, lang: Lang) -> Result<RemoteManifest, (Option<u32>, String)> {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let full_url = format!("{}?t={}", url, ts);

    let (status, bytes) = https_download_url(&full_url, 15_000).ok_or_else(|| {
        let msg = if lang.is_pt() {
            "Não foi possível conectar ao servidor de versões do GitHub. Verifique sua conexão com a internet.".to_string()
        } else {
            "Could not connect to the GitHub version server. Please check your internet connection.".to_string()
        };
        (None, msg)
    })?;

    if status != 200 {
        let msg = if lang.is_pt() {
            format!("Servidor de atualização retornou HTTP {}.", status)
        } else {
            format!("Update server returned HTTP {}.", status)
        };
        return Err((Some(status), msg));
    }

    serde_json::from_slice::<RemoteManifest>(&bytes).map_err(|e| {
        let msg = if lang.is_pt() {
            format!("Falha ao decodificar manifesto de versões: {}", e)
        } else {
            format!("Failed to decode version manifest: {}", e)
        };
        (Some(200), msg)
    })
}

pub fn fetch_remote_manifest_for_channel(
    channel: UpdateChannel,
    lang: Lang,
) -> Result<(RemoteManifest, Option<RemoteManifest>), String> {
    match channel {
        UpdateChannel::Stable => {
            let stable = fetch_manifest_url(STABLE_VERSIONS_URL, lang).map_err(|(_, m)| m)?;
            Ok((stable, None))
        }
        UpdateChannel::Beta => {
            let stable_res = fetch_manifest_url(STABLE_VERSIONS_URL, lang);
            let beta_res = fetch_manifest_url(BETA_VERSIONS_URL, lang);

            match (stable_res, beta_res) {
                (Ok(stable), Ok(beta)) => Ok((stable, Some(beta))),
                (Ok(stable), Err((Some(404), _))) => Ok((stable, None)),
                (Ok(stable), Err(_)) => Ok((stable, None)),
                (Err(_), Ok(beta)) => Ok((beta, None)),
                (Err((_, stable_err)), Err(_)) => Err(stable_err),
            }
        }
    }
}

pub fn sanitize_windows_path(path: &Path) -> String {
    let s = path.to_string_lossy().to_string();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        s
    }
}

fn extract_marker_version(path: &Path, prefix: &[u8]) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    if let Some(pos) = bytes.windows(prefix.len()).position(|w| w == prefix) {
        let after = &bytes[pos + prefix.len()..];
        let mut ver_bytes = Vec::new();
        for &b in after {
            if b == 0 || b == b'\r' || b == b'\n' || b == b' ' {
                break;
            }
            if b.is_ascii_graphic() {
                ver_bytes.push(b);
            } else {
                break;
            }
        }
        if !ver_bytes.is_empty() {
            if let Ok(s) = String::from_utf8(ver_bytes) {
                let clean = s.trim();
                if !clean.is_empty() {
                    return Some(if clean.starts_with('v') || clean.starts_with('V') {
                        clean.to_string()
                    } else {
                        format!("v{}", clean)
                    });
                }
            }
        }
    }
    None
}

pub fn detect_daemon_version(daemon_path: &Path, remote_hash: &str, target_ver: &str, lang: Lang) -> String {
    if !daemon_path.exists() {
        return if lang.is_pt() {
            "Não instalado".to_string()
        } else {
            "Not installed".to_string()
        };
    }
    // 1. Tenta extrair a versão pelo marcador embutido no binário
    if let Some(v) = extract_marker_version(daemon_path, b"CK_DAEMON_VER:") {
        return v;
    }

    let cur_hash = sha256_file(daemon_path).unwrap_or_default().to_lowercase();
    if !cur_hash.is_empty() && !remote_hash.is_empty() && cur_hash == remote_hash {
        return target_ver.to_string();
    }
    let embedded_hash = sha256_hex(crate::embedded::get_embedded_daemon()).to_lowercase();
    if !cur_hash.is_empty() && cur_hash == embedded_hash {
        return format!("v{}", env!("CARGO_PKG_VERSION"));
    }
    match cur_hash.as_str() {
        "b6b87c9791c8ae1f182c0a64a3410d238050699a3d59a51c7b397dbdc2e7d39e" => "v1.0.0".to_string(),
        "466d7d2b51be232ec37d38dbb96f8809925722940d37ae0c85d9e4ef28a01ab3" => "v0.1.8".to_string(),
        "737f94f094f83385d6cc51a6ccfda32432b989eef25d3c57f667facff0993328" => "v0.1.8".to_string(),
        "4952f719b17bb13a90322524a64d400748d999ba34c7abfe9bdfff22ea6e037a" => "v0.1.7".to_string(),
        "bd3e9c3e9e16dbd6207dbd1bf66ac13aa8fd2c6a28f155ffa4bf006d1288b2bc" => "v0.1.6".to_string(),
        "67adff9ae4589b8060a9cd17d0a6046e7a1907ab71b59f2527ed5f6427e5a850" => "v0.1.5".to_string(),
        "24de7fd18a865a3b2b3c6a3220d511ed12b16d2011139a88acd0454860461e48" => "v0.1.5".to_string(),
        "011328eac03fd39a6fa1500649552499c717d27692868c77969fd179d7adbeb3" => "v0.1.4".to_string(),
        "2e11a572a133710fb7a550072d1171a79f18efa96a46d1961bc1eb222fca4b94" => "v0.1.4".to_string(),
        "d7c6a8dd046aaf50d6ffa4cb4935c4b32e110c435eafabd4c318470fa462f57e" => "v0.1.3".to_string(),
        _ => {
            if !target_ver.is_empty() && target_ver.starts_with('v') {
                target_ver.to_string()
            } else if lang.is_pt() {
                "Instalado".to_string()
            } else {
                "Installed".to_string()
            }
        }
    }
}

pub fn detect_bridge_version(bridge_path: &Path, remote_hash: &str, target_ver: &str, lang: Lang) -> String {
    if !bridge_path.exists() {
        return if lang.is_pt() {
            "Não instalado".to_string()
        } else {
            "Not installed".to_string()
        };
    }
    // 1. Tenta extrair a versão pelo marcador embutido no binário
    if let Some(v) = extract_marker_version(bridge_path, b"CK_BRIDGE_VER:") {
        return v;
    }

    let cur_hash = sha256_file(bridge_path).unwrap_or_default().to_lowercase();
    if !cur_hash.is_empty() && !remote_hash.is_empty() && cur_hash == remote_hash {
        return target_ver.to_string();
    }
    let embedded_hash = sha256_hex(crate::embedded::get_embedded_bridge()).to_lowercase();
    if !cur_hash.is_empty() && cur_hash == embedded_hash {
        return format!("v{}", env!("CARGO_PKG_VERSION"));
    }
    match cur_hash.as_str() {
        "eaa1ac70cc86b220570ccfdd2fd945217760fd37f07f78359bde9f44010b7750" => "v1.0.0".to_string(),
        "12831a16d2196a6d288606a28cdcad763f0add737382e62803bf56d6dbcdd94e" => "v0.1.10".to_string(),
        "57ac95df3db6a2ee315df9e9ceaac756b10664ccce53c29d6c91059d42426c47" => "v0.1.9".to_string(),
        "6f1e2585b9f3d9505879799929208bed3b7d98dabe4b10912354d596964f1f46" => "v0.1.8".to_string(),
        "a7afdbd1b5d20005387d82b4cf55795c4c728b932f8ea766e0bce8e00fa6872a" => "v0.1.7".to_string(),
        "cd56c1520b8f0326c67e154ed7ab7099ccd843edd9a4ef5a56bca278960f51ec" => "v0.1.6".to_string(),
        "1a5767db4161aace8be0f7be7c05518575bafa40914b4301cac106d5e7c14e21" => "v0.1.5".to_string(),
        "8433a409012ef36ac17e48f29b1e5591793b563ed5316f0724d7da724fbf56ff" => "v0.1.5".to_string(),
        "9a883c9e39592e4934dac08c7b5aa1099116369e7b686b2bbeb674c84609a988" => "v0.1.4".to_string(),
        "daf4c9e79183632d97adeae7ea432eddf600b91197c8a2c5c51c42a2a0cd56aa" => "v0.1.4".to_string(),
        "ec4fb0630a74624d782a211846cf070e06a0e48fa8ca6e7ca0d43c620931943f" => "v0.1.3".to_string(),
        _ => {
            if !target_ver.is_empty() && target_ver.starts_with('v') {
                target_ver.to_string()
            } else if lang.is_pt() {
                "Instalado".to_string()
            } else {
                "Installed".to_string()
            }
        }
    }
}

pub fn evaluate_updates(
    channel: UpdateChannel,
    stable_manifest: &RemoteManifest,
    beta_manifest: Option<&RemoteManifest>,
    local: &LocalInstallSnapshot,
    lang: Lang,
) -> UpdateCheckResult {
    let effective_manifest = match (channel, beta_manifest) {
        (UpdateChannel::Beta, Some(beta)) => merge_manifests_for_beta(stable_manifest, beta),
        _ => stable_manifest.clone(),
    };

    let not_installed_str = if lang.is_pt() {
        "Não instalado"
    } else {
        "Not installed"
    };

    let mut components = Vec::new();

    // Helper to evaluate a single component purely
    let eval_component = |id: &str,
                          name: String,
                          default_filename: &str,
                          manifest_comp: Option<&ManifestComponent>,
                          snap: &LocalComponentSnapshot,
                          is_gui: bool|
     -> ComponentUpdateInfo {
        let latest_ver = manifest_comp
            .map(|m| effective_component_version(&effective_manifest, m).to_string())
            .unwrap_or_else(|| effective_manifest.release_version.clone());
        let remote_hash = manifest_comp
            .map(|m| m.sha256.to_lowercase())
            .unwrap_or_default();
        let cur_hash = snap.hash.to_lowercase();

        let (cur_ver, status, dl_url, filename) = if let Some(m) = manifest_comp {
            if !snap.installed {
                let v = if snap.version.trim().is_empty() {
                    not_installed_str.to_string()
                } else {
                    snap.version.clone()
                };
                (v, "not_installed".to_string(), m.download_url.clone(), m.filename.clone())
            } else if is_gui && cur_hash.is_empty() && snap.version.trim().is_empty() {
                (
                    snap.version.clone(),
                    "error".to_string(),
                    m.download_url.clone(),
                    m.filename.clone(),
                )
            } else if !remote_hash.is_empty() && cur_hash == remote_hash {
                let v = if snap.version.trim().is_empty() {
                    latest_ver.clone()
                } else {
                    snap.version.clone()
                };
                (v, "up_to_date".to_string(), m.download_url.clone(), m.filename.clone())
            } else if !channel.is_beta() && is_beta_version(&latest_ver) {
                (
                    snap.version.clone(),
                    "up_to_date".to_string(),
                    m.download_url.clone(),
                    m.filename.clone(),
                )
            } else if is_remote_newer(&snap.version, &latest_ver) {
                (
                    snap.version.clone(),
                    "update_available".to_string(),
                    m.download_url.clone(),
                    m.filename.clone(),
                )
            } else {
                (
                    snap.version.clone(),
                    "up_to_date".to_string(),
                    m.download_url.clone(),
                    m.filename.clone(),
                )
            }
        } else {
            let v = if snap.version.trim().is_empty() {
                "OK".to_string()
            } else {
                snap.version.clone()
            };
            (
                v,
                "up_to_date".to_string(),
                String::new(),
                default_filename.to_string(),
            )
        };

        let current_is_beta = is_beta_version(&cur_ver);
        let latest_is_beta = is_beta_version(&latest_ver);

        ComponentUpdateInfo {
            id: id.to_string(),
            name,
            current_version: cur_ver,
            latest_version: latest_ver,
            current_hash: cur_hash,
            latest_hash: remote_hash,
            status,
            download_url: dl_url,
            filename,
            current_is_beta,
            latest_is_beta,
        }
    };

    // 1. ChronoKeep (GUI)
    components.push(eval_component(
        "gui",
        if lang.is_pt() {
            "ChronoKeep (Painel)".to_string()
        } else {
            "ChronoKeep (GUI Panel)".to_string()
        },
        "ChronoKeep.exe",
        manifest_component_for_key(&effective_manifest, "gui"),
        &local.gui,
        true,
    ));

    // 2. chrono-daemon (Serviço)
    components.push(eval_component(
        "daemon",
        if lang.is_pt() {
            "chrono-daemon (Serviço)".to_string()
        } else {
            "chrono-daemon (Service)".to_string()
        },
        "chrono-daemon.exe",
        manifest_component_for_key(&effective_manifest, "daemon"),
        &local.daemon,
        false,
    ));

    // 3. chronokeep.dll (Bridge Steam Cloud)
    components.push(eval_component(
        "bridge",
        if lang.is_pt() {
            "chronokeep.dll (Bridge Steam Cloud)".to_string()
        } else {
            "chronokeep.dll (Steam Cloud Bridge)".to_string()
        },
        "chronokeep.dll",
        manifest_component_for_key(&effective_manifest, "bridge"),
        &local.bridge,
        false,
    ));

    let has_updates = components.iter().any(|c| c.status == "update_available");
    let has_beta_updates = components
        .iter()
        .any(|c| c.status == "update_available" && c.latest_is_beta);
    let installed_is_beta = components.iter().any(|c| c.current_is_beta);
    let beta_on_stable_waiting = channel == UpdateChannel::Stable
        && components.iter().any(|c| {
            c.current_is_beta
                && c.status == "up_to_date"
                && is_remote_newer(&c.latest_version, &c.current_version)
        });

    let message = if has_updates && has_beta_updates {
        if lang.is_pt() {
            "Pré-release Beta disponível para atualização!".to_string()
        } else {
            "Beta pre-release update available!".to_string()
        }
    } else if has_updates {
        if lang.is_pt() {
            "Atualizações disponíveis!".to_string()
        } else {
            "Updates available!".to_string()
        }
    } else if beta_on_stable_waiting {
        if lang.is_pt() {
            "Você está executando uma pré-release Beta no canal Estável. Nenhum downgrade será feito; o ChronoKeep será alinhado quando uma versão Estável superior for publicada.".to_string()
        } else {
            "You are running a Beta pre-release on the Stable channel. No downgrade will be performed; ChronoKeep will align when a newer Stable version is published.".to_string()
        }
    } else if lang.is_pt() {
        "Todos os componentes do ChronoKeep estão atualizados.".to_string()
    } else {
        "All ChronoKeep components are up to date.".to_string()
    };

    UpdateCheckResult {
        success: true,
        message,
        release_tag: effective_manifest.release_version,
        has_updates,
        components,
        channel: channel.as_str().to_string(),
        has_beta_updates,
        installed_is_beta,
        beta_on_stable_waiting,
    }
}

pub fn check_updates(steam_dir: &Path, channel: UpdateChannel, lang: Lang) -> UpdateCheckResult {
    let (stable_manifest, beta_manifest) = match fetch_remote_manifest_for_channel(channel, lang) {
        Ok(pair) => pair,
        Err(e) => {
            return UpdateCheckResult {
                success: false,
                message: e,
                release_tag: String::new(),
                has_updates: false,
                components: Vec::new(),
                channel: channel.as_str().to_string(),
                has_beta_updates: false,
                installed_is_beta: is_beta_version(&format!("v{}", env!("CARGO_PKG_VERSION"))),
                beta_on_stable_waiting: false,
            };
        }
    };

    let effective_manifest = match (channel, beta_manifest.as_ref()) {
        (UpdateChannel::Beta, Some(beta)) => merge_manifests_for_beta(&stable_manifest, beta),
        _ => stable_manifest.clone(),
    };

    let not_installed_str = if lang.is_pt() {
        "Não instalado"
    } else {
        "Not installed"
    };

    // 1. GUI snapshot
    let gui_manifest = manifest_component_for_key(&effective_manifest, "gui");
    let gui_latest_ver = gui_manifest
        .map(|m| effective_component_version(&effective_manifest, m).to_string())
        .unwrap_or_else(|| effective_manifest.release_version.clone());
    let gui_remote_hash = gui_manifest
        .map(|m| m.sha256.to_lowercase())
        .unwrap_or_default();
    let gui_current_hash = std::env::current_exe()
        .ok()
        .and_then(|p| sha256_file(&p).ok())
        .unwrap_or_default()
        .to_lowercase();
    let gui_cur_ver = if !gui_remote_hash.is_empty() && gui_current_hash == gui_remote_hash {
        gui_latest_ver
    } else {
        format!("v{}", env!("CARGO_PKG_VERSION"))
    };
    let gui_snap = LocalComponentSnapshot {
        version: gui_cur_ver,
        hash: gui_current_hash,
        installed: true,
    };

    // 2. Daemon snapshot
    let daemon_manifest = manifest_component_for_key(&effective_manifest, "daemon");
    let daemon_latest_ver = daemon_manifest
        .map(|m| effective_component_version(&effective_manifest, m).to_string())
        .unwrap_or_else(|| effective_manifest.release_version.clone());
    let daemon_remote_hash = daemon_manifest
        .map(|m| m.sha256.to_lowercase())
        .unwrap_or_default();
    let daemon_path = steam_dir.join("chrono-daemon.exe");
    let daemon_snap = if daemon_path.exists() {
        let cur_hash = sha256_file(&daemon_path).unwrap_or_default().to_lowercase();
        let ver = detect_daemon_version(&daemon_path, &daemon_remote_hash, &daemon_latest_ver, lang);
        LocalComponentSnapshot {
            version: ver,
            hash: cur_hash,
            installed: true,
        }
    } else {
        LocalComponentSnapshot {
            version: not_installed_str.to_string(),
            hash: String::new(),
            installed: false,
        }
    };

    // 3. Bridge DLL snapshot
    let bridge_manifest = manifest_component_for_key(&effective_manifest, "bridge");
    let bridge_latest_ver = bridge_manifest
        .map(|m| effective_component_version(&effective_manifest, m).to_string())
        .unwrap_or_else(|| effective_manifest.release_version.clone());
    let bridge_remote_hash = bridge_manifest
        .map(|m| m.sha256.to_lowercase())
        .unwrap_or_default();
    let bridge_path = steam_dir.join("chronokeep.dll");
    let redirect_path = steam_dir.join("cloud_redirect.dll");
    let bridge_snap = if bridge_path.exists() || redirect_path.exists() {
        let active_bridge = if bridge_path.exists() {
            &bridge_path
        } else {
            &redirect_path
        };
        let cur_hash = sha256_file(active_bridge).unwrap_or_default().to_lowercase();
        let ver = detect_bridge_version(active_bridge, &bridge_remote_hash, &bridge_latest_ver, lang);
        LocalComponentSnapshot {
            version: ver,
            hash: cur_hash,
            installed: true,
        }
    } else {
        LocalComponentSnapshot {
            version: not_installed_str.to_string(),
            hash: String::new(),
            installed: false,
        }
    };

    let local = LocalInstallSnapshot {
        gui: gui_snap,
        daemon: daemon_snap,
        bridge: bridge_snap,
    };

    evaluate_updates(
        channel,
        &stable_manifest,
        beta_manifest.as_ref(),
        &local,
        lang,
    )
}

pub(crate) fn guard_component_update(
    component_id: &str,
    local_installed: bool,
    local_version: &str,
    remote_version: &str,
    lang: Lang,
) -> Result<(), String> {
    if !local_installed {
        return Ok(());
    }

    if is_remote_newer(local_version, remote_version) {
        return Ok(());
    }

    if let (Some(local_sv), Some(remote_sv)) =
        (parse_semver(local_version), parse_semver(remote_version))
    {
        if remote_sv < local_sv {
            return Err(if lang.is_pt() {
                format!(
                    "Downgrade bloqueado para '{}': a versão local ({}) é mais recente que a versão remota ({}).",
                    component_id, local_version, remote_version
                )
            } else {
                format!(
                    "Downgrade blocked for '{}': local version ({}) is newer than remote version ({}).",
                    component_id, local_version, remote_version
                )
            });
        }
        return Err(if lang.is_pt() {
            format!(
                "Atualização ignorada para '{}': o componente já está na versão {} (remota: {}).",
                component_id, local_version, remote_version
            )
        } else {
            format!(
                "Update skipped for '{}': component is already on version {} (remote: {}).",
                component_id, local_version, remote_version
            )
        });
    }

    Err(if lang.is_pt() {
        format!(
            "Atualização bloqueada para '{}': versão remota ({}) não é superior à versão local ({}).",
            component_id, remote_version, local_version
        )
    } else {
        format!(
            "Update blocked for '{}': remote version ({}) is not newer than local version ({}).",
            component_id, remote_version, local_version
        )
    })
}

pub(crate) fn guard_component_update_for_channel(
    component_id: &str,
    channel: UpdateChannel,
    local_installed: bool,
    local_version: &str,
    remote_version: &str,
    lang: Lang,
) -> Result<(), String> {
    if !channel.is_beta() && is_beta_version(remote_version) {
        return Err(if lang.is_pt() {
            format!(
                "Atualização bloqueada para '{}': versão pré-release Beta ({}) não permitida no canal Estável.",
                component_id, remote_version
            )
        } else {
            format!(
                "Update blocked for '{}': Beta pre-release ({}) is not allowed on the Stable channel.",
                component_id, remote_version
            )
        });
    }

    guard_component_update(component_id, local_installed, local_version, remote_version, lang)
}

pub fn apply_update(
    component_id: &str,
    steam_dir: &Path,
    channel: UpdateChannel,
    steam_was_running_override: Option<bool>,
    reopen_steam: bool,
    lang: Lang,
) -> Result<UpdateApplyResult, String> {
    let (stable_manifest, beta_manifest) = fetch_remote_manifest_for_channel(channel, lang)?;
    let manifest = match (channel, beta_manifest.as_ref()) {
        (UpdateChannel::Beta, Some(beta)) => merge_manifests_for_beta(&stable_manifest, beta),
        _ => stable_manifest,
    };

    match component_id {
        "daemon" => {
            let comp = manifest.components.get("daemon").ok_or_else(|| {
                if lang.is_pt() {
                    "Componente 'daemon' não encontrado no manifesto remoto.".to_string()
                } else {
                    "Component 'daemon' not found in remote manifest.".to_string()
                }
            })?;

            let remote_ver = effective_component_version(&manifest, comp);
            let remote_hash = comp.sha256.trim().to_lowercase();
            let daemon_path = steam_dir.join("chrono-daemon.exe");
            let (local_installed, local_ver) = if daemon_path.exists() {
                (
                    true,
                    detect_daemon_version(&daemon_path, &remote_hash, remote_ver, lang),
                )
            } else {
                (false, String::new())
            };
            guard_component_update_for_channel(
                "daemon",
                channel,
                local_installed,
                &local_ver,
                remote_ver,
                lang,
            )?;

            let (status, bytes) = https_download_url(&comp.download_url, 60_000).ok_or_else(|| {
                if lang.is_pt() {
                    format!("Falha no download de {}", comp.filename)
                } else {
                    format!("Failed to download {}", comp.filename)
                }
            })?;

            if status != 200 {
                return Err(if lang.is_pt() {
                    format!("Download de {} falhou com status HTTP {}.", comp.filename, status)
                } else {
                    format!("Download of {} failed with HTTP status {}.", comp.filename, status)
                });
            }

            let hash = sha256_hex(&bytes).to_lowercase();
            let expected_hash = comp.sha256.trim().to_lowercase();
            if expected_hash.is_empty() {
                return Err(if lang.is_pt() {
                    format!("O manifesto remoto não forneceu o hash de verificação (SHA-256) para {}. Atualização cancelada por segurança.", comp.filename)
                } else {
                    format!("Remote manifest lacks SHA-256 verification hash for {}. Update aborted for security.", comp.filename)
                });
            }
            if hash != expected_hash {
                return Err(if lang.is_pt() {
                    format!("Falha de integridade SHA-256 no arquivo baixado: {} (esperado: {}, obtido: {})", comp.filename, expected_hash, hash)
                } else {
                    format!("SHA-256 integrity check failed for downloaded file: {} (expected: {}, got: {})", comp.filename, expected_hash, hash)
                });
            }

            let steam_currently_running = is_process_running("steam.exe");
            let steam_was_running = steam_was_running_override.unwrap_or(steam_currently_running);

            if steam_currently_running {
                close_steam_and_wait(steam_dir, 5000);
            }

            let port = resolve_service_port(&steam_dir.to_string_lossy());
            stop_service_from_gui(port);
            kill_process_and_wait("chrono-daemon.exe", 2000);

            let dst = steam_dir.join("chrono-daemon.exe");
            if !deploy_bytes_safe(&bytes, &dst) {
                return Err(if lang.is_pt() {
                    "Falha ao gravar novo chrono-daemon.exe em disco.".to_string()
                } else {
                    "Failed to write new chrono-daemon.exe to disk.".to_string()
                });
            }

            let restarted = start_service_from_gui(steam_dir, port);

            if steam_was_running && reopen_steam {
                launch_steam(steam_dir);
            }

            let msg = if steam_was_running && reopen_steam {
                if lang.is_pt() {
                    "chrono-daemon.exe atualizado! A Steam foi reiniciada.".to_string()
                } else {
                    "chrono-daemon.exe updated! Steam has been restarted.".to_string()
                }
            } else if steam_was_running {
                if lang.is_pt() {
                    "chrono-daemon.exe atualizado com sucesso!".to_string()
                } else {
                    "chrono-daemon.exe updated successfully!".to_string()
                }
            } else if restarted {
                if lang.is_pt() {
                    "chrono-daemon.exe atualizado e reiniciado com sucesso!".to_string()
                } else {
                    "chrono-daemon.exe updated and restarted successfully!".to_string()
                }
            } else if lang.is_pt() {
                "chrono-daemon.exe atualizado com sucesso!".to_string()
            } else {
                "chrono-daemon.exe updated successfully!".to_string()
            };

            Ok(UpdateApplyResult {
                success: true,
                message: msg,
                component_id: "daemon".to_string(),
                restart_required: false,
            })
        }
        "bridge" => {
            let comp = manifest
                .components
                .get("bridge")
                .or_else(|| manifest.components.get("bridge_dll"))
                .ok_or_else(|| {
                    if lang.is_pt() {
                        "Componente 'bridge' não encontrado no manifesto remoto.".to_string()
                    } else {
                        "Component 'bridge' not found in remote manifest.".to_string()
                    }
                })?;

            let remote_ver = effective_component_version(&manifest, comp);
            let remote_hash = comp.sha256.trim().to_lowercase();
            let bridge_path = steam_dir.join("chronokeep.dll");
            let redirect_path = steam_dir.join("cloud_redirect.dll");
            let (local_installed, local_ver) = if bridge_path.exists() || redirect_path.exists() {
                let active_bridge = if bridge_path.exists() {
                    &bridge_path
                } else {
                    &redirect_path
                };
                (
                    true,
                    detect_bridge_version(active_bridge, &remote_hash, remote_ver, lang),
                )
            } else {
                (false, String::new())
            };
            guard_component_update_for_channel(
                "bridge",
                channel,
                local_installed,
                &local_ver,
                remote_ver,
                lang,
            )?;

            let (status, bytes) = https_download_url(&comp.download_url, 60_000).ok_or_else(|| {
                if lang.is_pt() {
                    format!("Falha no download de {}", comp.filename)
                } else {
                    format!("Failed to download {}", comp.filename)
                }
            })?;

            if status != 200 {
                return Err(if lang.is_pt() {
                    format!("Download de {} falhou com status HTTP {}.", comp.filename, status)
                } else {
                    format!("Download of {} failed with HTTP status {}.", comp.filename, status)
                });
            }

            let hash = sha256_hex(&bytes).to_lowercase();
            let expected_hash = comp.sha256.trim().to_lowercase();
            if expected_hash.is_empty() {
                return Err(if lang.is_pt() {
                    format!("O manifesto remoto não forneceu o hash de verificação (SHA-256) para {}. Atualização cancelada por segurança.", comp.filename)
                } else {
                    format!("Remote manifest lacks SHA-256 verification hash for {}. Update aborted for security.", comp.filename)
                });
            }
            if hash != expected_hash {
                return Err(if lang.is_pt() {
                    format!("Falha de integridade SHA-256 no arquivo baixado: {} (esperado: {}, obtido: {})", comp.filename, expected_hash, hash)
                } else {
                    format!("SHA-256 integrity check failed for downloaded file: {} (expected: {}, got: {})", comp.filename, expected_hash, hash)
                });
            }

            let steam_currently_running = is_process_running("steam.exe");
            let steam_was_running = steam_was_running_override.unwrap_or(steam_currently_running);

            if steam_currently_running {
                close_steam_and_wait(steam_dir, 5000);
            }

            let dst_chronokeep = steam_dir.join("chronokeep.dll");
            let dst_redirect = steam_dir.join("cloud_redirect.dll");

            let ok1 = deploy_bytes_safe(&bytes, &dst_chronokeep);
            let ok2 = deploy_bytes_safe(&bytes, &dst_redirect);
            if ok2 {
                cr_common::config::lock_file_readonly(&dst_redirect);
            }

            if !ok1 {
                return Err(if lang.is_pt() {
                    "Falha ao gravar chronokeep.dll no diretório da Steam.".to_string()
                } else {
                    "Failed to write chronokeep.dll to Steam directory.".to_string()
                });
            }

            if steam_was_running && reopen_steam {
                launch_steam(steam_dir);
            }

            let msg = if steam_was_running && reopen_steam {
                if lang.is_pt() {
                    "chronokeep.dll atualizada! A Steam foi reiniciada.".to_string()
                } else {
                    "chronokeep.dll updated! Steam has been restarted.".to_string()
                }
            } else if lang.is_pt() {
                "chronokeep.dll atualizada com sucesso!".to_string()
            } else {
                "chronokeep.dll updated successfully!".to_string()
            };

            Ok(UpdateApplyResult {
                success: true,
                message: msg,
                component_id: "bridge".to_string(),
                restart_required: false,
            })
        }
        "gui" => {
            let comp = manifest.components.get("gui").ok_or_else(|| {
                if lang.is_pt() {
                    "Componente 'gui' não encontrado no manifesto remoto.".to_string()
                } else {
                    "Component 'gui' not found in remote manifest.".to_string()
                }
            })?;

            let remote_ver = effective_component_version(&manifest, comp);
            let remote_hash = comp.sha256.trim().to_lowercase();
            let gui_current_hash = std::env::current_exe()
                .ok()
                .and_then(|p| sha256_file(&p).ok())
                .unwrap_or_default()
                .to_lowercase();
            let local_ver = if !remote_hash.is_empty() && gui_current_hash == remote_hash {
                remote_ver.to_string()
            } else {
                format!("v{}", env!("CARGO_PKG_VERSION"))
            };
            guard_component_update_for_channel("gui", channel, true, &local_ver, remote_ver, lang)?;

            let (status, bytes) = https_download_url(&comp.download_url, 120_000).ok_or_else(|| {
                if lang.is_pt() {
                    format!("Falha no download de {}", comp.filename)
                } else {
                    format!("Failed to download {}", comp.filename)
                }
            })?;

            if status != 200 {
                return Err(if lang.is_pt() {
                    format!("Download de {} falhou com status HTTP {}.", comp.filename, status)
                } else {
                    format!("Download of {} failed with HTTP status {}.", comp.filename, status)
                });
            }

            let hash = sha256_hex(&bytes).to_lowercase();
            let expected_hash = comp.sha256.trim().to_lowercase();
            if expected_hash.is_empty() {
                return Err(if lang.is_pt() {
                    format!("O manifesto remoto não forneceu o hash de verificação (SHA-256) para {}. Atualização cancelada por segurança.", comp.filename)
                } else {
                    format!("Remote manifest lacks SHA-256 verification hash for {}. Update aborted for security.", comp.filename)
                });
            }
            if hash != expected_hash {
                return Err(if lang.is_pt() {
                    format!("Falha de integridade SHA-256 no arquivo baixado: {} (esperado: {}, obtido: {})", comp.filename, expected_hash, hash)
                } else {
                    format!("SHA-256 integrity check failed for downloaded file: {} (expected: {}, got: {})", comp.filename, expected_hash, hash)
                });
            }

            let cur_exe = std::env::current_exe().map_err(|e| {
                if lang.is_pt() {
                    format!("Não foi possível determinar caminho do executável atual: {}", e)
                } else {
                    format!("Could not determine current executable path: {}", e)
                }
            })?;

            let new_exe = cur_exe.with_extension("new.exe");
            std::fs::write(&new_exe, &bytes).map_err(|e| {
                if lang.is_pt() {
                    format!("Falha ao salvar {} temporariamente: {}", comp.filename, e)
                } else {
                    format!("Failed to save temporary {}: {}", comp.filename, e)
                }
            })?;

            #[cfg(target_os = "windows")]
            {
                let cur_str = sanitize_windows_path(&cur_exe);
                let new_str = sanitize_windows_path(&new_exe);
                let pid = std::process::id();
                let bat_path = std::env::temp_dir().join(format!("chronokeep_swap_{}.bat", pid));

                let bat_script = format!(
                    "@echo off\r\n\
                    chcp 65001 >nul\r\n\
                    timeout /t 2 /nobreak >nul\r\n\
                    :retry_del\r\n\
                    del /f /q \"{cur}\" >nul 2>&1\r\n\
                    if exist \"{cur}\" (\r\n\
                        timeout /t 1 /nobreak >nul\r\n\
                        goto retry_del\r\n\
                    )\r\n\
                    move /y \"{new}\" \"{cur}\" >nul 2>&1\r\n\
                    start \"\" \"{cur}\"\r\n\
                    (goto) 2>nul & del \"%~f0\"\r\n",
                    cur = cur_str,
                    new = new_str
                );

                if let Err(e) = std::fs::write(&bat_path, bat_script) {
                    return Err(if lang.is_pt() {
                        format!("Falha ao criar script de atualização: {}", e)
                    } else {
                        format!("Failed to create update script: {}", e)
                    });
                }

                let mut cmd = std::process::Command::new("cmd.exe");
                cmd.args(&["/c", &bat_path.to_string_lossy().to_string()]);
                cmd.creation_flags(CREATE_NO_WINDOW);
                if let Err(e) = cmd.spawn() {
                    return Err(if lang.is_pt() {
                        format!("Falha ao executar script de atualização: {}", e)
                    } else {
                        format!("Failed to launch update script: {}", e)
                    });
                }
            }

            Ok(UpdateApplyResult {
                success: true,
                message: if lang.is_pt() {
                    "ChronoKeep atualizado! Reiniciando o aplicativo em instantes...".to_string()
                } else {
                    "ChronoKeep updated! Restarting the application shortly...".to_string()
                },
                component_id: "gui".to_string(),
                restart_required: true,
            })
        }
        _ => Err(if lang.is_pt() {
            format!("Componente desconhecido: {}", component_id)
        } else {
            format!("Unknown component: {}", component_id)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn make_manifest(
        release_version: &str,
        channel: Option<&str>,
        gui_ver: &str,
        gui_hash: &str,
        daemon_ver: &str,
        daemon_hash: &str,
        bridge_ver: &str,
        bridge_hash: &str,
    ) -> RemoteManifest {
        let mut components = HashMap::new();
        components.insert(
            "gui".to_string(),
            ManifestComponent {
                filename: "ChronoKeep.exe".to_string(),
                sha256: gui_hash.to_string(),
                download_url: format!("https://example.invalid/{}/ChronoKeep.exe", gui_ver),
                version: Some(gui_ver.to_string()),
            },
        );
        components.insert(
            "daemon".to_string(),
            ManifestComponent {
                filename: "chrono-daemon.exe".to_string(),
                sha256: daemon_hash.to_string(),
                download_url: format!("https://example.invalid/{}/chrono-daemon.exe", daemon_ver),
                version: Some(daemon_ver.to_string()),
            },
        );
        components.insert(
            "bridge_dll".to_string(),
            ManifestComponent {
                filename: "chronokeep.dll".to_string(),
                sha256: bridge_hash.to_string(),
                download_url: format!("https://example.invalid/{}/chronokeep.dll", bridge_ver),
                version: Some(bridge_ver.to_string()),
            },
        );
        RemoteManifest {
            release_version: release_version.to_string(),
            channel: channel.map(|s| s.to_string()),
            published_at: Some("2026-12-26T00:00:00Z".to_string()),
            components,
        }
    }

    fn make_uniform_manifest(ver: &str, channel: Option<&str>, hash_prefix: &str) -> RemoteManifest {
        make_manifest(
            ver,
            channel,
            ver,
            &format!("{}_gui", hash_prefix),
            ver,
            &format!("{}_daemon", hash_prefix),
            ver,
            &format!("{}_bridge", hash_prefix),
        )
    }

    fn make_local_snapshot(ver: &str, hash_prefix: &str) -> LocalInstallSnapshot {
        LocalInstallSnapshot {
            gui: LocalComponentSnapshot {
                version: ver.to_string(),
                hash: format!("{}_gui", hash_prefix),
                installed: true,
            },
            daemon: LocalComponentSnapshot {
                version: ver.to_string(),
                hash: format!("{}_daemon", hash_prefix),
                installed: true,
            },
            bridge: LocalComponentSnapshot {
                version: ver.to_string(),
                hash: format!("{}_bridge", hash_prefix),
                installed: true,
            },
        }
    }

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "chronokeep_updater_test_{}_{}_{}",
            name,
            std::process::id(),
            nanos
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn s14_semver_precedence_suffixes_and_rejection() {
        let chain = [
            "1.0.5",
            "1.1.0-beta.1",
            "1.1.0-beta.2",
            "1.1.0-beta.10",
            "1.1.0",
            "1.1.1-beta.1",
        ];
        let parsed: Vec<SemVer> = chain
            .iter()
            .map(|s| parse_semver(s).expect("valid semver"))
            .collect();
        for w in parsed.windows(2) {
            assert!(w[0] < w[1], "expected {:?} < {:?}", w[0], w[1]);
        }
        assert!(is_remote_newer("v1.1.0-beta.2", "v1.1.0-beta.10"));
        assert!(!is_remote_newer("v1.1.0-beta.10", "v1.1.0-beta.2"));
        assert!(is_remote_newer("v1.1.0-beta.10", "v1.1.0"));
        assert!(!is_remote_newer("v1.1.0", "v1.1.0-beta.10"));

        // Component suffixes tolerated
        assert_eq!(
            parse_semver("v1.1.0-beta.2-daemon"),
            Some(SemVer {
                major: 1,
                minor: 1,
                patch: 0,
                beta: Some(2)
            })
        );
        assert_eq!(
            parse_semver("v1.0.5-bridge"),
            Some(SemVer {
                major: 1,
                minor: 0,
                patch: 5,
                beta: None
            })
        );
        assert!(is_beta_version("v1.1.0-beta.2-daemon"));
        assert!(!is_beta_version("v1.0.5-bridge"));

        // Component prefixes tolerated
        assert_eq!(
            parse_semver("daemon-v1.1.0-beta.2"),
            Some(SemVer {
                major: 1,
                minor: 1,
                patch: 0,
                beta: Some(2)
            })
        );
        assert_eq!(
            parse_semver("gui-v1.1.0-beta.1"),
            Some(SemVer {
                major: 1,
                minor: 1,
                patch: 0,
                beta: Some(1)
            })
        );
        assert_eq!(
            parse_semver("bridge-v1.0.5"),
            Some(SemVer {
                major: 1,
                minor: 0,
                patch: 5,
                beta: None
            })
        );
        assert_eq!(
            parse_semver("DAEMON-v1.1.0-beta.10"),
            Some(SemVer {
                major: 1,
                minor: 1,
                patch: 0,
                beta: Some(10)
            })
        );
        assert!(is_beta_version("daemon-v1.1.0-beta.2"));
        assert!(!is_beta_version("bridge-v1.0.5"));

        // Reject non-beta prereleases, beta.0, leading zeros in beta.N, double affix, and non-version strings
        for invalid in [
            "1.1.0-rc.1",
            "1.1.0-alpha.1",
            "1.1.0-beta.0",
            "1.1.0-beta.01",
            "v1.1.0-beta.00",
            "daemon-v1.1.0-beta.02",
            "daemon-v1.1.0-daemon",
            "Não instalado",
            "Instalado",
            "",
        ] {
            assert_eq!(
                parse_semver(invalid),
                None,
                "expected None for '{}'",
                invalid
            );
        }
    }

    #[test]
    fn s26_apply_update_anti_downgrade_guard_bilingual() {
        // 1. Missing component (not_installed) is allowed to install
        assert!(guard_component_update("daemon", false, "", "v1.0.5", Lang::PtBr).is_ok());
        assert!(guard_component_update("bridge", false, "Not installed", "v1.1.0-beta.1", Lang::EnUs).is_ok());

        // 2. Strictly newer remote version is allowed
        assert!(guard_component_update("gui", true, "v1.0.5", "v1.1.0-beta.1", Lang::PtBr).is_ok());
        assert!(guard_component_update("daemon", true, "v1.1.0-beta.2", "v1.1.0-beta.10", Lang::EnUs).is_ok());
        assert!(guard_component_update("bridge", true, "v1.1.0-beta.2", "v1.1.0", Lang::PtBr).is_ok());

        // 3. Downgrade blocked with bilingual messages (e.g., Beta -> older Stable, Stable -> same-line Beta, beta.10 -> beta.2)
        for (comp, local_v, remote_v) in [
            ("gui", "v1.1.0-beta.2", "v1.0.5"),
            ("daemon", "v1.1.0", "v1.1.0-beta.2"),
            ("bridge", "v1.1.0-beta.10", "v1.1.0-beta.2"),
        ] {
            let err_pt = guard_component_update(comp, true, local_v, remote_v, Lang::PtBr)
                .expect_err("expected downgrade error (pt-BR)");
            let err_en = guard_component_update(comp, true, local_v, remote_v, Lang::EnUs)
                .expect_err("expected downgrade error (en-US)");
            assert!(err_pt.contains("Downgrade bloqueado"), "pt msg: {}", err_pt);
            assert!(err_en.contains("Downgrade blocked"), "en msg: {}", err_en);
            assert_ne!(err_pt, err_en);
        }

        // 4. Equal version blocked with bilingual messages
        let eq_pt = guard_component_update("daemon", true, "v1.1.0-beta.2", "v1.1.0-beta.2", Lang::PtBr)
            .expect_err("expected equal-version rejection (pt-BR)");
        let eq_en = guard_component_update("daemon", true, "v1.1.0-beta.2", "v1.1.0-beta.2", Lang::EnUs)
            .expect_err("expected equal-version rejection (en-US)");
        assert!(eq_pt.contains("já está na versão"), "pt msg: {}", eq_pt);
        assert!(eq_en.contains("already on version"), "en msg: {}", eq_en);
        assert_ne!(eq_pt, eq_en);

        // 5. Installed component with unparseable version is blocked (R09: strict SemVer required)
        let unp_pt = guard_component_update("bridge", true, "Instalado", "v1.0.5", Lang::PtBr)
            .expect_err("expected unparseable local version rejection (pt-BR)");
        let unp_en = guard_component_update("bridge", true, "Installed", "v1.0.5", Lang::EnUs)
            .expect_err("expected unparseable local version rejection (en-US)");
        assert!(unp_pt.contains("Atualização bloqueada"), "pt msg: {}", unp_pt);
        assert!(unp_en.contains("Update blocked"), "en msg: {}", unp_en);
        assert_ne!(unp_pt, unp_en);
    }

    #[test]
    fn s15_stable_channel_ignores_beta_manifest() {
        let stable = make_uniform_manifest("v1.0.5", Some("stable"), "h105");
        let beta = make_uniform_manifest("v1.1.0-beta.2", Some("beta"), "h110b2");
        let local = make_local_snapshot("v1.0.5", "h105");

        let res = evaluate_updates(UpdateChannel::Stable, &stable, Some(&beta), &local, Lang::PtBr);
        assert!(res.success);
        assert_eq!(res.channel, "stable");
        assert!(!res.has_updates);
        assert!(!res.has_beta_updates);
        assert!(!res.installed_is_beta);
        assert!(!res.beta_on_stable_waiting);
        assert!(res.components.iter().all(|c| c.status == "up_to_date"));
    }

    #[test]
    fn s16_stable_channel_offers_promoted_stable_update() {
        let stable = make_uniform_manifest("v1.1.0", Some("stable"), "h110");
        let local = make_local_snapshot("v1.0.5", "h105");

        let res = evaluate_updates(UpdateChannel::Stable, &stable, None, &local, Lang::EnUs);
        assert!(res.success);
        assert!(res.has_updates);
        assert!(!res.has_beta_updates);
        assert_eq!(res.components.len(), 3);
        for c in &res.components {
            assert_eq!(c.status, "update_available");
            assert!(!c.latest_is_beta);
            assert_eq!(c.latest_version, "v1.1.0");
        }
    }

    #[test]
    fn s17_beta_channel_offers_beta_updates_and_numeric_progression() {
        let stable = make_uniform_manifest("v1.0.5", Some("stable"), "h105");
        let beta1 = make_uniform_manifest("v1.1.0-beta.1", Some("beta"), "h110b1");
        let local105 = make_local_snapshot("v1.0.5", "h105");

        let res1 = evaluate_updates(
            UpdateChannel::Beta,
            &stable,
            Some(&beta1),
            &local105,
            Lang::PtBr,
        );
        assert!(res1.has_updates);
        assert!(res1.has_beta_updates);
        assert_eq!(res1.channel, "beta");
        assert!(res1.components.iter().all(|c| {
            c.status == "update_available" && c.latest_is_beta && c.latest_version == "v1.1.0-beta.1"
        }));

        // Numeric ordering: v1.1.0-beta.2 -> v1.1.0-beta.10
        let beta10 = make_uniform_manifest("v1.1.0-beta.10", Some("beta"), "h110b10");
        let local_b2 = make_local_snapshot("v1.1.0-beta.2", "h110b2");
        let res2 = evaluate_updates(
            UpdateChannel::Beta,
            &stable,
            Some(&beta10),
            &local_b2,
            Lang::EnUs,
        );
        assert!(res2.has_updates);
        assert!(res2.has_beta_updates);
        assert!(res2.installed_is_beta);
        assert!(res2
            .components
            .iter()
            .all(|c| c.status == "update_available" && c.latest_version == "v1.1.0-beta.10"));
    }

    #[test]
    fn s18_beta_channel_promotes_to_newer_stable_keeping_beta_channel() {
        let stable = make_uniform_manifest("v1.1.0", Some("stable"), "h110");
        let beta = make_uniform_manifest("v1.1.0-beta.2", Some("beta"), "h110b2");
        let local = make_local_snapshot("v1.1.0-beta.2", "h110b2");

        let merged = merge_manifests_for_beta(&stable, &beta);
        assert_eq!(merged.release_version, "v1.1.0");

        let res = evaluate_updates(
            UpdateChannel::Beta,
            &stable,
            Some(&beta),
            &local,
            Lang::PtBr,
        );
        assert!(res.has_updates);
        assert!(!res.has_beta_updates);
        assert_eq!(res.channel, "beta");
        assert!(res.installed_is_beta);
        assert!(!res.beta_on_stable_waiting);
        assert!(res
            .components
            .iter()
            .all(|c| c.status == "update_available" && c.latest_version == "v1.1.0" && !c.latest_is_beta));
    }

    #[test]
    fn s19_beta_channel_graceful_fallback_when_no_beta_manifest_exists() {
        let stable = make_uniform_manifest("v1.0.5", Some("stable"), "h105");
        let local_same = make_local_snapshot("v1.0.5", "h105");
        let res_same = evaluate_updates(UpdateChannel::Beta, &stable, None, &local_same, Lang::PtBr);
        assert!(res_same.success);
        assert!(!res_same.has_updates);
        assert!(!res_same.has_beta_updates);

        let local_older = make_local_snapshot("v1.0.4", "h104");
        let res_older = evaluate_updates(UpdateChannel::Beta, &stable, None, &local_older, Lang::EnUs);
        assert!(res_older.success);
        assert!(res_older.has_updates);
        assert!(!res_older.has_beta_updates);
        assert!(res_older
            .components
            .iter()
            .all(|c| c.status == "update_available" && c.latest_version == "v1.0.5"));
    }

    #[test]
    fn s20_beta_installed_returned_to_stable_no_downgrade_and_waiting_flag() {
        let stable = make_uniform_manifest("v1.0.5", Some("stable"), "h105");
        let local = make_local_snapshot("v1.1.0-beta.2", "h110b2");

        let res = evaluate_updates(UpdateChannel::Stable, &stable, None, &local, Lang::PtBr);
        assert!(res.success);
        assert!(!res.has_updates);
        assert!(res.installed_is_beta);
        assert!(res.beta_on_stable_waiting);
        assert!(res.components.iter().all(|c| c.status == "up_to_date"));
    }

    #[test]
    fn s21_beta_on_stable_aligns_when_stable_promoted_and_clears_after_update() {
        let stable = make_uniform_manifest("v1.1.0", Some("stable"), "h110");
        let local_beta = make_local_snapshot("v1.1.0-beta.2", "h110b2");

        let res_before =
            evaluate_updates(UpdateChannel::Stable, &stable, None, &local_beta, Lang::EnUs);
        assert!(res_before.has_updates);
        assert!(res_before.installed_is_beta);
        assert!(!res_before.beta_on_stable_waiting);
        assert!(res_before
            .components
            .iter()
            .all(|c| c.status == "update_available" && c.latest_version == "v1.1.0"));

        let local_after = make_local_snapshot("v1.1.0", "h110");
        let res_after =
            evaluate_updates(UpdateChannel::Stable, &stable, None, &local_after, Lang::EnUs);
        assert!(!res_after.has_updates);
        assert!(!res_after.installed_is_beta);
        assert!(!res_after.beta_on_stable_waiting);
    }

    #[test]
    fn s22_mixed_component_versions_on_beta_updates_only_newer_component() {
        let stable = make_uniform_manifest("v1.0.5", Some("stable"), "h105");
        let beta = make_manifest(
            "v1.1.0-beta.2-daemon",
            Some("beta"),
            "v1.1.0-beta.1",
            "remote_diff_gui",
            "v1.1.0-beta.2",
            "remote_diff_daemon",
            "v1.1.0-beta.1",
            "remote_diff_bridge",
        );
        // Local has all components at v1.1.0-beta.1 with DIFFERENT hashes (R09: must not update by hash mismatch)
        let local = make_local_snapshot("v1.1.0-beta.1", "local_custom_hash");

        let res = evaluate_updates(UpdateChannel::Beta, &stable, Some(&beta), &local, Lang::PtBr);
        assert!(res.has_updates);
        assert!(res.has_beta_updates);

        let gui = res.components.iter().find(|c| c.id == "gui").unwrap();
        let daemon = res.components.iter().find(|c| c.id == "daemon").unwrap();
        let bridge = res.components.iter().find(|c| c.id == "bridge").unwrap();

        assert_eq!(gui.status, "up_to_date");
        assert_eq!(daemon.status, "update_available");
        assert_eq!(daemon.latest_version, "v1.1.0-beta.2");
        assert_eq!(bridge.status, "up_to_date");
    }

    #[test]
    fn s23_local_version_ahead_of_remote_never_downgrades_in_either_channel() {
        let stable = make_uniform_manifest("v1.1.0", Some("stable"), "h110");
        let beta = make_uniform_manifest("v1.1.0-beta.3", Some("beta"), "h110b3");

        for local_ver in ["v1.2.0", "v1.2.0-beta.1"] {
            let local = make_local_snapshot(local_ver, "local_dev");
            let res_stable =
                evaluate_updates(UpdateChannel::Stable, &stable, Some(&beta), &local, Lang::EnUs);
            let res_beta =
                evaluate_updates(UpdateChannel::Beta, &stable, Some(&beta), &local, Lang::EnUs);
            assert!(!res_stable.has_updates, "stable should not offer update for {}", local_ver);
            assert!(!res_beta.has_updates, "beta should not offer update for {}", local_ver);
        }
    }

    #[test]
    fn s24_ini_persistence_defaults_preserves_siblings_and_syncs_chronokeep_ini() {
        let dir = unique_temp_dir("s24");
        let prefs_path = dir.join("gui_prefs.ini");
        let ini_path = dir.join("chronokeep.ini");

        // 1. Default Stable when missing
        assert_eq!(
            load_update_channel_from_paths(&prefs_path, Some(&ini_path)),
            UpdateChannel::Stable
        );

        // 2. Unknown value defaults to Stable
        fs::write(&prefs_path, "update_channel=canary\r\n").unwrap();
        assert_eq!(
            load_update_channel_from_paths(&prefs_path, Some(&ini_path)),
            UpdateChannel::Stable
        );

        // 3. Save Beta preserves sibling keys in gui_prefs.ini and syncs chronokeep.ini
        fs::write(
            &prefs_path,
            "language=pt-BR\r\nlast_steam_dir=C:\\Steam\r\nsteam_api_key=SECRET123\r\n",
        )
        .unwrap();
        fs::write(&ini_path, "port=39771\r\ntheme=dark\r\n").unwrap();

        save_update_channel_to_paths(UpdateChannel::Beta, &prefs_path, Some(&ini_path));
        assert_eq!(
            load_update_channel_from_paths(&prefs_path, Some(&ini_path)),
            UpdateChannel::Beta
        );

        let prefs_text = fs::read_to_string(&prefs_path).unwrap();
        assert!(prefs_text.contains("language=pt-BR"));
        assert!(prefs_text.contains("last_steam_dir=C:\\Steam"));
        assert!(prefs_text.contains("steam_api_key=SECRET123"));
        assert!(prefs_text.contains("update_channel=beta"));

        let ini_text = fs::read_to_string(&ini_path).unwrap();
        assert!(ini_text.contains("port=39771"));
        assert!(ini_text.contains("update_channel=beta"));

        // 4. Switch back to Stable
        save_update_channel_to_paths(UpdateChannel::Stable, &prefs_path, Some(&ini_path));
        assert_eq!(
            load_update_channel_from_paths(&prefs_path, Some(&ini_path)),
            UpdateChannel::Stable
        );
        let ini_text_after = fs::read_to_string(&ini_path).unwrap();
        assert!(ini_text_after.contains("update_channel=stable"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn s25_bilingual_messages_pt_br_and_en_us() {
        let stable = make_uniform_manifest("v1.0.5", Some("stable"), "h105");
        let beta = make_uniform_manifest("v1.1.0-beta.1", Some("beta"), "h110b1");
        let local105 = make_local_snapshot("v1.0.5", "h105");

        let res_beta_pt =
            evaluate_updates(UpdateChannel::Beta, &stable, Some(&beta), &local105, Lang::PtBr);
        let res_beta_en =
            evaluate_updates(UpdateChannel::Beta, &stable, Some(&beta), &local105, Lang::EnUs);
        assert!(res_beta_pt.message.contains("Beta"));
        assert!(res_beta_pt.message.contains("Pré-release"));
        assert!(res_beta_en.message.contains("Beta"));
        assert!(res_beta_en.message.contains("pre-release"));
        assert_ne!(res_beta_pt.message, res_beta_en.message);

        let local_beta = make_local_snapshot("v1.1.0-beta.2", "h110b2");
        let res_wait_pt =
            evaluate_updates(UpdateChannel::Stable, &stable, None, &local_beta, Lang::PtBr);
        let res_wait_en =
            evaluate_updates(UpdateChannel::Stable, &stable, None, &local_beta, Lang::EnUs);
        assert!(res_wait_pt.beta_on_stable_waiting);
        assert!(res_wait_en.beta_on_stable_waiting);
        assert!(res_wait_pt.message.contains("Estável"));
        assert!(res_wait_en.message.contains("Stable"));
        assert_ne!(res_wait_pt.message, res_wait_en.message);
    }

    #[test]
    fn s27_stable_channel_defensively_blocks_beta_version_in_manifest_and_apply() {
        let contaminated_stable = make_uniform_manifest("v1.1.0-beta.2", Some("beta"), "h110b2");
        let clean_stable = make_uniform_manifest("v1.0.5", Some("stable"), "h105");
        let local_105 = make_local_snapshot("v1.0.5", "h105");

        // Stable channel must NEVER offer v1.1.0-beta.2 over v1.0.5 even if main/versions.json is contaminated
        let res_stable = evaluate_updates(
            UpdateChannel::Stable,
            &contaminated_stable,
            None,
            &local_105,
            Lang::PtBr,
        );
        assert!(res_stable.success);
        assert_eq!(res_stable.channel, "stable");
        assert!(!res_stable.has_updates);
        assert!(!res_stable.has_beta_updates);
        assert!(res_stable.components.iter().all(|c| c.status == "up_to_date"));

        // apply_update channel guard must also block pre-releases on Stable (installed or not)
        for installed in [true, false] {
            let err_pt = guard_component_update_for_channel(
                "daemon",
                UpdateChannel::Stable,
                installed,
                "v1.0.5",
                "v1.1.0-beta.2",
                Lang::PtBr,
            )
            .expect_err("Stable channel must reject beta pre-release apply (pt-BR)");
            let err_en = guard_component_update_for_channel(
                "daemon",
                UpdateChannel::Stable,
                installed,
                "v1.0.5",
                "v1.1.0-beta.2",
                Lang::EnUs,
            )
            .expect_err("Stable channel must reject beta pre-release apply (en-US)");
            assert!(err_pt.contains("Estável"), "pt msg: {}", err_pt);
            assert!(err_en.contains("Stable"), "en msg: {}", err_en);
            assert_ne!(err_pt, err_en);
        }

        // Beta channel accepts v1.1.0-beta.2 over v1.0.5 normally
        let res_beta = evaluate_updates(
            UpdateChannel::Beta,
            &clean_stable,
            Some(&contaminated_stable),
            &local_105,
            Lang::EnUs,
        );
        assert!(res_beta.success);
        assert!(res_beta.has_updates);
        assert!(res_beta.has_beta_updates);
        assert!(res_beta.components.iter().all(|c| {
            c.status == "update_available" && c.latest_version == "v1.1.0-beta.2"
        }));
        assert!(guard_component_update_for_channel(
            "daemon",
            UpdateChannel::Beta,
            true,
            "v1.0.5",
            "v1.1.0-beta.2",
            Lang::EnUs,
        )
        .is_ok());
    }
}
