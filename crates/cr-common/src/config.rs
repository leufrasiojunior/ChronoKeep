//! System configuration, port discovery, and directory detection utilities.

pub use cr_proto::cloud_messages::DEFAULT_SERVICE_PORT;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub fn resolve_service_port(steam_path: &str) -> u16 {
    let base = Path::new(steam_path);

    // 1. Tenta chrono_port.dat (gravado dinamicamente pelo daemon com a porta real)
    let port_dat = base.join("chrono_port.dat");
    if let Ok(content) = fs::read_to_string(&port_dat) {
        if let Ok(p) = content.trim().parse::<u16>() {
            if p > 0 {
                return p;
            }
        }
    }

    // 2. Tenta chronokeep.ini ou cr_clone_config.ini
    let candidates = ["chronokeep.ini", "cr_clone_config.ini"];
    for name in candidates {
        let ini_path = base.join(name);
        if let Ok(content) = fs::read_to_string(ini_path) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("port") {
                        if let Ok(p) = v.trim().parse::<u16>() {
                            if p > 0 {
                                return p;
                            }
                        }
                    }
                }
            }
        }
    }

    DEFAULT_SERVICE_PORT
}

pub fn detect_default_steam_dir() -> String {
    let candidates = [
        r"C:\Program Files (x86)\Steam",
        r"C:\Program Files\Steam",
        r"D:\Steam",
        r"E:\Steam",
    ];
    for p in candidates {
        if Path::new(p).exists() {
            return p.to_string();
        }
    }
    r"C:\Program Files (x86)\Steam".to_string()
}

pub fn detect_default_vault_dir(exe_dir: Option<&Path>) -> PathBuf {
    if let Ok(user_profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(user_profile)
            .join("Saved Games")
            .join("ChronoKeepVault");
        return p;
    }
    exe_dir
        .map(|d| d.join("ChronoKeepVault"))
        .unwrap_or_else(|| PathBuf::from("ChronoKeepVault"))
}

pub fn is_gdrive_connected(steam_dir: &Path) -> bool {
    let token_file = steam_dir.join("chronokeep_gdrive.json");
    if token_file.exists() {
        return true;
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            if parent.join("chrono-daemon.exe").exists() && parent.join("chronokeep_gdrive.json").exists() {
                return true;
            }
        }
    }
    let ini_path = steam_dir.join("chronokeep.ini");
    if let Ok(content) = std::fs::read_to_string(&ini_path) {
        for line in content.lines() {
            if let Some((k, v)) = line.trim().split_once('=') {
                if k.trim().eq_ignore_ascii_case("gdrive_refresh_token") && !v.trim().is_empty() {
                    return true;
                }
            }
        }
    }
    false
}

pub fn load_debug_mode(steam_dir: &Path) -> bool {
    let ini_path = steam_dir.join("chronokeep.ini");
    if let Ok(content) = fs::read_to_string(&ini_path) {
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case("debug") {
                    let val = v.trim();
                    return val.eq_ignore_ascii_case("true") || val == "1";
                }
            }
        }
    }
    false
}

pub fn save_debug_mode(steam_dir: &Path, enabled: bool) -> Result<(), std::io::Error> {
    let ini_path = steam_dir.join("chronokeep.ini");
    let content = fs::read_to_string(&ini_path).unwrap_or_default();
    let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
    let mut found = false;
    for line in &mut lines {
        let trimmed = line.trim();
        if let Some((k, _)) = trimmed.split_once('=') {
            if k.trim().eq_ignore_ascii_case("debug") {
                *line = format!("debug={}", enabled);
                found = true;
                break;
            }
        }
    }
    if !found {
        lines.push(format!("debug={}", enabled));
    }
    let updated = lines.join("\r\n") + "\r\n";
    fs::write(&ini_path, updated)
}

pub fn load_steam_api_key(steam_dir: &Path) -> Option<String> {
    let ini_path = steam_dir.join("chronokeep.ini");
    if let Ok(content) = fs::read_to_string(&ini_path) {
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case("steam_api_key") || k.trim().eq_ignore_ascii_case("api_key") {
                    let val = v.trim().trim_matches('"').trim_matches('\'').trim();
                    if !val.is_empty() {
                        return Some(val.to_string());
                    }
                }
            }
        }
    }
    None
}

pub fn save_steam_api_key(steam_dir: &Path, key: &str) -> Result<(), std::io::Error> {
    let ini_path = steam_dir.join("chronokeep.ini");
    let content = fs::read_to_string(&ini_path).unwrap_or_default();
    let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
    let mut found = false;
    let clean_key = key.trim().trim_matches('"').trim_matches('\'').trim();
    for line in &mut lines {
        let trimmed = line.trim();
        if let Some((k, _)) = trimmed.split_once('=') {
            if k.trim().eq_ignore_ascii_case("steam_api_key") || k.trim().eq_ignore_ascii_case("api_key") {
                if clean_key.is_empty() {
                    *line = String::new();
                } else {
                    *line = format!("steam_api_key={}", clean_key);
                }
                found = true;
                break;
            }
        }
    }
    if !found && !clean_key.is_empty() {
        lines.push(format!("steam_api_key={}", clean_key));
    }
    lines.retain(|l| !l.trim().is_empty());
    let updated = lines.join("\r\n") + "\r\n";
    fs::write(&ini_path, updated)
}

pub fn load_notifications_enabled(steam_dir: Option<&Path>) -> bool {
    let check_dir = |dir: &Path| -> Option<bool> {
        let ini_path = dir.join("chronokeep.ini");
        if let Ok(content) = fs::read_to_string(&ini_path) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    let k = k.trim().to_ascii_lowercase();
                    if k == "notifications" || k == "notify" {
                        let val = v.trim();
                        return Some(val.eq_ignore_ascii_case("true") || val == "1");
                    }
                }
            }
        }
        None
    };

    if let Some(dir) = steam_dir {
        if let Some(enabled) = check_dir(dir) {
            return enabled;
        }
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            if let Some(enabled) = check_dir(parent) {
                return enabled;
            }
        }
    }
    true
}

pub fn is_portuguese_language(steam_dir: Option<&Path>) -> bool {
    let check_dir = |dir: &Path| -> Option<bool> {
        let ini_path = dir.join("chronokeep.ini");
        if let Ok(content) = fs::read_to_string(&ini_path) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("language") {
                        let val = v.trim().to_ascii_lowercase();
                        if val.starts_with("pt") {
                            return Some(true);
                        } else if !val.is_empty() && val != "system" {
                            return Some(false);
                        }
                    }
                }
            }
        }
        None
    };

    if let Some(dir) = steam_dir {
        if let Some(is_pt) = check_dir(dir) {
            return is_pt;
        }
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            if let Some(is_pt) = check_dir(parent) {
                return is_pt;
            }
        }
    }

    #[cfg(target_os = "windows")]
    unsafe {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
        }
        let lang_id = GetUserDefaultUILanguage();
        (lang_id & 0x03ff) == 0x16
    }
    #[cfg(not(target_os = "windows"))]
    {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(val) = std::env::var(var) {
                let clean = val.trim().to_ascii_lowercase();
                if clean.starts_with("pt") {
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AppPlaytimeInfo {
    pub playtime_minutes: u64,
    pub last_played_ts: u64,
}

pub fn parse_localconfig_playtime(content: &str) -> HashMap<u32, AppPlaytimeInfo> {
    let mut apps: HashMap<u32, AppPlaytimeInfo> = HashMap::new();
    let mut current_app: Option<u32> = None;
    let mut depth: i32 = 0;
    let mut app_depth: i32 = 0;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.contains('{') {
            depth += 1;
        }
        if trimmed.contains('}') {
            if current_app.is_some() && depth == app_depth {
                current_app = None;
            }
            depth = (depth - 1).max(0);
            continue;
        }

        // Split by quotes
        let parts: Vec<&str> = trimmed.split('"').collect();
        // format: "key" \t\t "val" -> parts: ["", key, " \t\t ", val, ""]
        if parts.len() >= 2 {
            let key = parts[1].trim();
            if parts.len() >= 4 {
                let val = parts[3].trim();
                if let Some(app_id) = current_app {
                    if key.eq_ignore_ascii_case("playtime") {
                        if let Ok(m) = val.parse::<u64>() {
                            apps.entry(app_id).or_default().playtime_minutes = m;
                        }
                    } else if key.eq_ignore_ascii_case("lastplayed") {
                        if let Ok(ts) = val.parse::<u64>() {
                            apps.entry(app_id).or_default().last_played_ts = ts;
                        }
                    }
                }
            } else if let Ok(app_id) = key.parse::<u32>() {
                if app_id > 0 {
                    current_app = Some(app_id);
                    app_depth = depth;
                    apps.entry(app_id).or_default();
                }
            }
        }
    }
    apps
}

pub fn load_all_local_playtime(
    steam_dir: &Path,
    account_id: Option<u32>,
) -> HashMap<u32, AppPlaytimeInfo> {
    let mut result: HashMap<u32, AppPlaytimeInfo> = HashMap::new();
    let userdata = steam_dir.join("userdata");
    if !userdata.exists() {
        return result;
    }

    let mut target_dirs = Vec::new();
    if let Some(acct) = account_id {
        if acct != 0 {
            target_dirs.push(userdata.join(acct.to_string()));
        }
    }

    if target_dirs.is_empty() {
        if let Ok(entries) = fs::read_dir(&userdata) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    target_dirs.push(p);
                }
            }
        }
    }

    for dir in target_dirs {
        let vdf = dir.join("config").join("localconfig.vdf");
        if let Ok(content) = fs::read_to_string(vdf) {
            let parsed = parse_localconfig_playtime(&content);
            for (app, info) in parsed {
                let entry = result.entry(app).or_default();
                entry.playtime_minutes = entry.playtime_minutes.max(info.playtime_minutes);
                entry.last_played_ts = entry.last_played_ts.max(info.last_played_ts);
            }
        }
    }
    result
}

pub fn check_daemon_health(port: u16) -> bool {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(200)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    let req = format!(
        "GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        port
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut resp = [0u8; 256];
    let Ok(n) = stream.read(&mut resp) else {
        return false;
    };
    let text = String::from_utf8_lossy(&resp[..n]);
    text.contains("200 OK") || text.starts_with("HTTP/1.1 200")
}

pub fn find_companion_binary(bin_name: &str) -> Option<PathBuf> {
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            let candidate = parent.join(bin_name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let candidate = cwd.join(bin_name);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

/// Checks if the given DLL file is an official ChronoKeep bridge DLL by searching
/// for its primary export signature (`CK_AttachRuntime`).
/// Returns `false` if the file does not exist, cannot be read, or belongs to a legacy/foreign tool.
pub fn is_chronokeep_bridge(dll_path: &Path) -> bool {
    if !dll_path.exists() {
        return false;
    }
    let Ok(bytes) = fs::read(dll_path) else {
        return false;
    };
    bytes.windows(16).any(|w| w == b"CK_AttachRuntime")
}

/// Sets the read-only attribute on a file (on Windows NTFS) to prevent unprivileged external tools
/// from silently overwriting critical bridge DLLs.
pub fn lock_file_readonly(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_readonly(true);
        let _ = fs::set_permissions(path, perms);
    }
}

/// Clears the read-only attribute on a file so ChronoKeep can safely upgrade or remove it.
pub fn unlock_file_readonly(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

pub fn load_bool_key_from_ini(ini_path: &Path, key: &str) -> Option<bool> {
    let content = fs::read_to_string(ini_path).ok()?;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim().eq_ignore_ascii_case(key) {
                let val = v.trim();
                if val.eq_ignore_ascii_case("true") || val == "1" {
                    return Some(true);
                }
                if val.eq_ignore_ascii_case("false") || val == "0" {
                    return Some(false);
                }
            }
        }
    }
    None
}

pub fn load_string_key_from_ini(ini_path: &Path, key: &str) -> Option<String> {
    let content = fs::read_to_string(ini_path).ok()?;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim().eq_ignore_ascii_case(key) {
                let val = v.trim().trim_matches('"').trim_matches('\'').trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn load_bool_with_fallback(steam_dir: Option<&Path>, keys: &[&str], default: bool) -> bool {
    let check_dir = |dir: &Path| -> Option<bool> {
        let ini_path = dir.join("chronokeep.ini");
        for key in keys {
            if let Some(val) = load_bool_key_from_ini(&ini_path, key) {
                return Some(val);
            }
        }
        None
    };

    if let Some(dir) = steam_dir {
        if let Some(enabled) = check_dir(dir) {
            return enabled;
        }
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            if let Some(enabled) = check_dir(parent) {
                return enabled;
            }
        }
    }
    default
}

pub fn load_guardian_enabled(steam_dir: Option<&Path>) -> bool {
    load_bool_with_fallback(steam_dir, &["guardian"], true)
}

pub fn load_minimize_to_tray_enabled(steam_dir: Option<&Path>) -> bool {
    load_bool_with_fallback(steam_dir, &["minimize_to_tray"], true)
}

pub fn load_notify_close_to_tray_enabled(steam_dir: Option<&Path>) -> bool {
    load_bool_with_fallback(steam_dir, &["notify_close_to_tray"], true)
}

pub fn load_launch_gui_with_steam(steam_dir: Option<&Path>) -> bool {
    load_bool_with_fallback(steam_dir, &["launch_gui_with_steam"], true)
}

pub fn load_gui_exe_path(steam_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = steam_dir {
        if let Some(val) = load_string_key_from_ini(&dir.join("chronokeep.ini"), "gui_exe_path") {
            return Some(PathBuf::from(val));
        }
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            if let Some(val) =
                load_string_key_from_ini(&parent.join("chronokeep.ini"), "gui_exe_path")
            {
                return Some(PathBuf::from(val));
            }
        }
    }
    None
}

pub fn save_bool_key_to_ini(ini_path: &Path, key: &str, value: bool) -> Result<(), std::io::Error> {
    if let Some(parent) = ini_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let content = fs::read_to_string(ini_path).unwrap_or_default();
    let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
    let mut found = false;
    for line in &mut lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some((k, _)) = trimmed.split_once('=') {
            if k.trim().eq_ignore_ascii_case(key) {
                *line = format!("{}={}", key, value);
                found = true;
                break;
            }
        }
    }
    if !found {
        lines.push(format!("{}={}", key, value));
    }
    let updated = lines.join("\r\n") + "\r\n";
    fs::write(ini_path, updated)
}

pub fn save_gui_exe_path(steam_dir: &Path, exe_path: &Path) -> Result<bool, std::io::Error> {
    let exe_str = exe_path.to_string_lossy().trim().to_string();
    if exe_str.is_empty() {
        return Ok(false);
    }

    let ini_path = steam_dir.join("chronokeep.ini");
    if let Some(existing) = load_string_key_from_ini(&ini_path, "gui_exe_path") {
        if existing == exe_str {
            return Ok(false);
        }
    }

    let content = fs::read_to_string(&ini_path).unwrap_or_default();
    let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
    let mut found = false;
    for line in &mut lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some((k, _)) = trimmed.split_once('=') {
            if k.trim().eq_ignore_ascii_case("gui_exe_path") {
                *line = format!("gui_exe_path={}", exe_str);
                found = true;
                break;
            }
        }
    }
    if !found {
        lines.push(format!("gui_exe_path={}", exe_str));
    }

    let updated = lines.join("\r\n") + "\r\n";
    fs::write(&ini_path, updated)?;
    Ok(true)
}

pub fn load_autostart_enabled(steam_dir: Option<&Path>) -> bool {
    let check_dir = |dir: &Path| -> Option<bool> {
        let ini_path = dir.join("chronokeep.ini");
        if let Ok(content) = fs::read_to_string(&ini_path) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    let k = k.trim().to_ascii_lowercase();
                    if k == "autostart" || k == "start_with_windows" {
                        let val = v.trim();
                        return Some(val.eq_ignore_ascii_case("true") || val == "1");
                    }
                }
            }
        }
        None
    };

    if let Some(dir) = steam_dir {
        if let Some(enabled) = check_dir(dir) {
            return enabled;
        }
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            if let Some(enabled) = check_dir(parent) {
                return enabled;
            }
        }
    }
    false
}

/// Ensures `opensteamtool.toml` in `steam_dir` has `[cloud]` configured with
/// `enabled = true` and `library = "chronokeep.dll"`.
/// Returns `true` if the file was created or updated, `false` if already properly configured.
pub fn ensure_opensteamtool_cloud_enabled(steam_dir: &Path) -> bool {
    let toml_path = steam_dir.join("opensteamtool.toml");
    if !toml_path.exists() {
        let initial_content = "# OpenSteamTool configuration generated by ChronoKeep\r\n\r\n[cloud]\r\nenabled = true\r\nlibrary = \"chronokeep.dll\"\r\n";
        return fs::write(&toml_path, initial_content).is_ok();
    }
    let Ok(content) = fs::read_to_string(&toml_path) else {
        return false;
    };

    let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
    let mut in_cloud_section = false;
    let mut cloud_header_idx: Option<usize> = None;
    let mut enabled_found = false;
    let mut enabled_idx: Option<usize> = None;
    let mut library_found = false;
    let mut changed = false;

    for i in 0..lines.len() {
        let trimmed = lines[i].trim().to_string();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let code_part = trimmed.split('#').next().unwrap_or("").trim();
        if code_part.starts_with('[') && code_part.ends_with(']') {
            in_cloud_section = code_part.eq_ignore_ascii_case("[cloud]");
            if in_cloud_section && cloud_header_idx.is_none() {
                cloud_header_idx = Some(i);
            }
            continue;
        }

        if in_cloud_section {
            if let Some((k, v)) = code_part.split_once('=') {
                let key = k.trim();
                let val = v.trim().trim_matches('"').trim_matches('\'').trim();
                if key.eq_ignore_ascii_case("enabled") {
                    if !val.eq_ignore_ascii_case("true") {
                        lines[i] = "enabled = true".to_string();
                        changed = true;
                    }
                    enabled_found = true;
                    enabled_idx = Some(i);
                } else if key.eq_ignore_ascii_case("library") {
                    if !val.eq_ignore_ascii_case("chronokeep.dll") {
                        lines[i] = "library = \"chronokeep.dll\"".to_string();
                        changed = true;
                    }
                    library_found = true;
                }
            }
        }
    }

    match cloud_header_idx {
        None => {
            lines.push(String::new());
            lines.push("[cloud]".to_string());
            lines.push("enabled = true".to_string());
            lines.push("library = \"chronokeep.dll\"".to_string());
            changed = true;
        }
        Some(hdr_idx) => {
            if !enabled_found {
                lines.insert(hdr_idx + 1, "enabled = true".to_string());
                enabled_idx = Some(hdr_idx + 1);
                changed = true;
            }
            if !library_found {
                let insert_pos = enabled_idx.unwrap_or(hdr_idx) + 1;
                lines.insert(insert_pos, "library = \"chronokeep.dll\"".to_string());
                changed = true;
            }
        }
    }

    if changed {
        unlock_file_readonly(&toml_path);
        let updated = lines.join("\r\n") + "\r\n";
        return fs::write(&toml_path, updated).is_ok();
    }
    false
}

/// Checks if `opensteamtool.toml` exists and is missing either `enabled = true`
/// or `library = "chronokeep.dll"` under `[cloud]`.
pub fn is_opensteamtool_cloud_disabled(steam_dir: &Path) -> bool {
    let toml_path = steam_dir.join("opensteamtool.toml");
    if !toml_path.exists() {
        return false;
    }
    let Ok(content) = fs::read_to_string(&toml_path) else {
        return false;
    };
    let mut in_cloud = false;
    let mut enabled_ok = false;
    let mut library_ok = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let code_part = trimmed.split('#').next().unwrap_or("").trim();
        if code_part.starts_with('[') && code_part.ends_with(']') {
            in_cloud = code_part.eq_ignore_ascii_case("[cloud]");
            continue;
        }
        if in_cloud {
            if let Some((k, v)) = code_part.split_once('=') {
                let key = k.trim();
                let val = v.trim().trim_matches('"').trim_matches('\'').trim();
                if key.eq_ignore_ascii_case("enabled") {
                    enabled_ok = val.eq_ignore_ascii_case("true");
                } else if key.eq_ignore_ascii_case("library") {
                    library_ok = val.eq_ignore_ascii_case("chronokeep.dll");
                }
            }
        }
    }
    !(enabled_ok && library_ok)
}

/// Disables `[cloud]` redirection to `chronokeep.dll` in `opensteamtool.toml` when uninstalling.
pub fn disable_opensteamtool_chronokeep(steam_dir: &Path) {
    let toml_path = steam_dir.join("opensteamtool.toml");
    if !toml_path.exists() {
        return;
    }
    let Ok(content) = fs::read_to_string(&toml_path) else {
        return;
    };
    let mut lines: Vec<String> = Vec::new();
    let mut in_cloud = false;
    let mut changed = false;

    for line in content.lines() {
        let trimmed = line.trim();
        let code_part = trimmed.split('#').next().unwrap_or("").trim();
        if !trimmed.starts_with('#')
            && !trimmed.starts_with(';')
            && code_part.starts_with('[')
            && code_part.ends_with(']')
        {
            in_cloud = code_part.eq_ignore_ascii_case("[cloud]");
            lines.push(line.to_string());
            continue;
        }
        if in_cloud && !trimmed.starts_with('#') && !trimmed.starts_with(';') {
            if let Some((k, v)) = code_part.split_once('=') {
                let key = k.trim();
                let val = v.trim().trim_matches('"').trim_matches('\'').trim();
                if key.eq_ignore_ascii_case("enabled") && val.eq_ignore_ascii_case("true") {
                    lines.push("enabled = false".to_string());
                    changed = true;
                    continue;
                } else if key.eq_ignore_ascii_case("library")
                    && val.eq_ignore_ascii_case("chronokeep.dll")
                {
                    changed = true;
                    continue;
                }
            }
        }
        lines.push(line.to_string());
    }

    if changed {
        unlock_file_readonly(&toml_path);
        let updated = lines.join("\r\n") + "\r\n";
        let _ = fs::write(&toml_path, updated);
    }
}

/// Automatically heals `opensteamtool.toml` (`enabled = true`, `library = "chronokeep.dll"`)
/// and `cloud_redirect.dll` in `steam_dir` if ChronoKeep (`chronokeep.dll`) is installed.
/// Returns `(toml_healed, dll_healed)`.
pub fn auto_heal_steam_dir(steam_dir: &Path) -> (bool, bool) {
    let ck_dll = steam_dir.join("chronokeep.dll");
    if !ck_dll.exists() || !is_chronokeep_bridge(&ck_dll) {
        return (false, false);
    }

    let mut toml_healed = false;
    let toml_path = steam_dir.join("opensteamtool.toml");
    if toml_path.exists() && is_opensteamtool_cloud_disabled(steam_dir) {
        toml_healed = ensure_opensteamtool_cloud_enabled(steam_dir);
    }

    let mut dll_healed = false;
    let redir_dll = steam_dir.join("cloud_redirect.dll");
    if !redir_dll.exists() || !is_chronokeep_bridge(&redir_dll) {
        unlock_file_readonly(&redir_dll);
        if let Ok(bytes) = fs::read(&ck_dll) {
            if fs::write(&redir_dll, &bytes).is_ok() {
                lock_file_readonly(&redir_dll);
                dll_healed = true;
            }
        }
    }

    (toml_healed, dll_healed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_localconfig_playtime() {
        let vdf = r#"
"UserLocalConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"apps"
				{
					"2868840"
					{
						"LastPlayed"		"1793577105"
						"Playtime"		"78"
					}
					"1794680"
					{
						"LastPlayed"		"1792808878"
						"Playtime"		"64"
					}
				}
			}
		}
	}
}
"#;
        let map = parse_localconfig_playtime(vdf);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&2868840).unwrap().playtime_minutes, 78);
        assert_eq!(map.get(&2868840).unwrap().last_played_ts, 1793577105);
        assert_eq!(map.get(&1794680).unwrap().playtime_minutes, 64);
        assert_eq!(map.get(&1794680).unwrap().last_played_ts, 1792808878);
    }

    #[test]
    fn test_api_key_save_and_load() {
        let dir = std::env::temp_dir().join(format!("ck_test_key_{}", now_unix()));
        let _ = fs::create_dir_all(&dir);
        assert_eq!(load_steam_api_key(&dir), None);
        assert!(save_steam_api_key(&dir, "ABC123456789XYZ").is_ok());
        assert_eq!(load_steam_api_key(&dir), Some("ABC123456789XYZ".to_string()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_opensteamtool_toml_immunization() {
        let dir = std::env::temp_dir().join(format!("ck_test_ost_{}", now_unix()));
        let _ = fs::create_dir_all(&dir);
        let toml_path = dir.join("opensteamtool.toml");

        // 1. Overwritten by LuaTools with enabled = true but missing library
        let luatools_toml = "[general]\r\ndebug = false\r\n\r\n[cloud]\r\nenabled = true\r\n# library = \"cloud_redirect.dll\"\r\n";
        fs::write(&toml_path, luatools_toml).unwrap();
        assert!(is_opensteamtool_cloud_disabled(&dir));

        // 2. Immunize with ensure_opensteamtool_cloud_enabled
        assert!(ensure_opensteamtool_cloud_enabled(&dir));
        assert!(!is_opensteamtool_cloud_disabled(&dir));

        // 3. Second call is a no-op (returns false)
        assert!(!ensure_opensteamtool_cloud_enabled(&dir));

        let updated = fs::read_to_string(&toml_path).unwrap();
        assert!(updated.contains("enabled = true"));
        assert!(updated.contains("library = \"chronokeep.dll\""));

        // 4. Disable on uninstall
        disable_opensteamtool_chronokeep(&dir);
        assert!(is_opensteamtool_cloud_disabled(&dir));
        let disabled = fs::read_to_string(&toml_path).unwrap();
        assert!(disabled.contains("enabled = false"));
        assert!(!disabled.contains("library = \"chronokeep.dll\""));

        let _ = fs::remove_dir_all(&dir);
    }

    fn make_temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ck_test_cfg_{}_{}_{}",
            tag,
            std::process::id(),
            nanos
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn test_guardian_and_minimize_to_tray_are_decoupled_and_retrocompatible() {
        let dir = make_temp_dir("s1_decoupled");
        let ini_path = dir.join("chronokeep.ini");

        // Legacy INI with only guardian=false -> guardian=false, new keys default to true
        fs::write(&ini_path, "# Legacy config\r\nguardian=false\r\n").unwrap();
        assert!(!load_guardian_enabled(Some(&dir)));
        assert!(load_minimize_to_tray_enabled(Some(&dir)));
        assert!(load_notify_close_to_tray_enabled(Some(&dir)));
        assert!(load_launch_gui_with_steam(Some(&dir)));

        // guardian=true and minimize_to_tray=false -> strictly independent
        fs::write(&ini_path, "guardian=true\r\nminimize_to_tray=false\r\n").unwrap();
        assert!(load_guardian_enabled(Some(&dir)));
        assert!(!load_minimize_to_tray_enabled(Some(&dir)));

        // guardian=false and minimize_to_tray=true -> strictly independent
        fs::write(&ini_path, "guardian=false\r\nminimize_to_tray=true\r\n").unwrap();
        assert!(!load_guardian_enabled(Some(&dir)));
        assert!(load_minimize_to_tray_enabled(Some(&dir)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_tray_notification_and_steam_autolaunch_ini_parsing() {
        let dir = make_temp_dir("s2_parsing");
        let ini_path = dir.join("chronokeep.ini");

        // Missing file -> defaults true
        assert!(load_minimize_to_tray_enabled(Some(&dir)));
        assert!(load_notify_close_to_tray_enabled(Some(&dir)));
        assert!(load_launch_gui_with_steam(Some(&dir)));

        // Comments (# and ;) ignored, false/0 and true/1 parsed cleanly
        fs::write(
            &ini_path,
            "# notify_close_to_tray=true\r\n\
             ; launch_gui_with_steam=true\r\n\
             notify_close_to_tray=false\r\n\
             launch_gui_with_steam=0\r\n",
        )
        .unwrap();
        assert!(!load_notify_close_to_tray_enabled(Some(&dir)));
        assert!(!load_launch_gui_with_steam(Some(&dir)));
        assert_eq!(
            load_bool_key_from_ini(&ini_path, "notify_close_to_tray"),
            Some(false)
        );
        assert_eq!(
            load_bool_key_from_ini(&ini_path, "launch_gui_with_steam"),
            Some(false)
        );

        fs::write(
            &ini_path,
            "notify_close_to_tray=1\r\nlaunch_gui_with_steam=true\r\n",
        )
        .unwrap();
        assert!(load_notify_close_to_tray_enabled(Some(&dir)));
        assert!(load_launch_gui_with_steam(Some(&dir)));

        // Invalid boolean values ignored -> returns None from helper and falls back to default
        fs::write(
            &ini_path,
            "notify_close_to_tray=maybe\r\nlaunch_gui_with_steam=invalid\r\n",
        )
        .unwrap();
        assert_eq!(
            load_bool_key_from_ini(&ini_path, "notify_close_to_tray"),
            None
        );
        assert!(load_notify_close_to_tray_enabled(Some(&dir)));
        assert!(load_launch_gui_with_steam(Some(&dir)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_save_and_load_gui_exe_path_is_idempotent_and_preserves_keys() {
        let dir = make_temp_dir("s3_gui_exe_path");
        let ini_path = dir.join("chronokeep.ini");

        fs::write(
            &ini_path,
            "# ChronoKeep Configuration\r\n\
             port=39771\r\n\
             guardian=false\r\n\
             gdrive_refresh_token=secret-token-123\r\n",
        )
        .unwrap();

        let first_path = PathBuf::from(r"C:\Tools\ChronoKeep\ChronoKeep.exe");
        // First write returns Ok(true)
        assert_eq!(save_gui_exe_path(&dir, &first_path).unwrap(), true);
        assert_eq!(load_gui_exe_path(Some(&dir)), Some(first_path.clone()));

        // Second call with identical path is a no-op -> Ok(false)
        assert_eq!(save_gui_exe_path(&dir, &first_path).unwrap(), false);

        // Relocation to a new portable path updates and returns Ok(true)
        let moved_path = PathBuf::from(r"D:\PortableApps\ChronoKeep\ChronoKeep.exe");
        assert_eq!(save_gui_exe_path(&dir, &moved_path).unwrap(), true);
        assert_eq!(load_gui_exe_path(Some(&dir)), Some(moved_path));

        // Other keys & comments must remain intact
        let content = fs::read_to_string(&ini_path).unwrap();
        assert!(content.contains("# ChronoKeep Configuration"));
        assert!(content.contains("port=39771"));
        assert!(content.contains("guardian=false"));
        assert!(content.contains("gdrive_refresh_token=secret-token-123"));
        assert_eq!(
            content
                .lines()
                .filter(|l| l.trim().to_ascii_lowercase().starts_with("gui_exe_path="))
                .count(),
            1
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn now_unix() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }
}
