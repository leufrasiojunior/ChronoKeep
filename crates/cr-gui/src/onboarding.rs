//! First-run onboarding persistence (`gui_prefs.ini`) and startup tray/minimized state.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

static STARTED_MINIMIZED: AtomicBool = AtomicBool::new(false);
static WINDOW_REVEALED: AtomicBool = AtomicBool::new(true);

pub fn set_started_minimized(minimized: bool) {
    STARTED_MINIMIZED.store(minimized, Ordering::SeqCst);
    WINDOW_REVEALED.store(!minimized, Ordering::SeqCst);
}

pub fn is_started_minimized() -> bool {
    STARTED_MINIMIZED.load(Ordering::SeqCst)
}

pub fn mark_window_revealed() {
    WINDOW_REVEALED.store(true, Ordering::SeqCst);
}

pub fn is_window_revealed() -> bool {
    WINDOW_REVEALED.load(Ordering::SeqCst)
}

pub fn load_onboarding_completed_from(prefs_path: &Path) -> bool {
    let Ok(content) = fs::read_to_string(prefs_path) else {
        return false;
    };

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim().eq_ignore_ascii_case("onboarding_completed") {
                let val = v.trim();
                return val.eq_ignore_ascii_case("true") || val == "1";
            }
        }
    }

    false
}

pub fn save_onboarding_completed_to(prefs_path: &Path, completed: bool) -> std::io::Result<()> {
    if let Some(parent) = prefs_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let val_str = if completed { "true" } else { "false" };
    let mut lines = Vec::new();
    let mut updated = false;

    if let Ok(content) = fs::read_to_string(prefs_path) {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !trimmed.starts_with('#') && !trimmed.starts_with(';') {
                if let Some((k, _)) = trimmed.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("onboarding_completed") {
                        if !updated {
                            lines.push(format!("onboarding_completed={}", val_str));
                            updated = true;
                        }
                        continue;
                    }
                }
            }
            lines.push(trimmed.to_string());
        }
    }

    if !updated {
        lines.push(format!("onboarding_completed={}", val_str));
    }

    let content = lines.join("\r\n") + "\r\n";
    fs::write(prefs_path, content)
}

pub fn load_onboarding_completed() -> bool {
    let prefs_file = crate::commands::get_gui_prefs_path();
    load_onboarding_completed_from(&prefs_file)
}

pub fn save_onboarding_completed(completed: bool) -> std::io::Result<()> {
    let prefs_file = crate::commands::get_gui_prefs_path();
    save_onboarding_completed_to(&prefs_file, completed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_prefs_path(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "chronokeep_onboarding_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        dir.join("gui_prefs.ini")
    }

    #[test]
    fn test_onboarding_defaults_false_when_file_missing() {
        let prefs_path = unique_temp_prefs_path("missing");
        assert!(!prefs_path.exists());
        assert!(!load_onboarding_completed_from(&prefs_path));
    }

    #[test]
    fn test_save_and_load_onboarding_completed_preserves_other_keys() {
        let prefs_path = unique_temp_prefs_path("preserve");
        let parent = prefs_path.parent().unwrap();
        fs::create_dir_all(parent).unwrap();

        let initial = "last_steam_dir=C:\\Program Files (x86)\\Steam\r\nlanguage=pt-BR\r\n";
        fs::write(&prefs_path, initial).unwrap();

        save_onboarding_completed_to(&prefs_path, true).unwrap();
        assert!(load_onboarding_completed_from(&prefs_path));

        let saved_true = fs::read_to_string(&prefs_path).unwrap();
        assert!(saved_true.contains("last_steam_dir=C:\\Program Files (x86)\\Steam"));
        assert!(saved_true.contains("language=pt-BR"));
        assert!(saved_true.contains("onboarding_completed=true"));

        save_onboarding_completed_to(&prefs_path, false).unwrap();
        assert!(!load_onboarding_completed_from(&prefs_path));

        let saved_false = fs::read_to_string(&prefs_path).unwrap();
        assert!(saved_false.contains("last_steam_dir=C:\\Program Files (x86)\\Steam"));
        assert!(saved_false.contains("language=pt-BR"));
        assert!(saved_false.contains("onboarding_completed=false"));
        let occurrences = saved_false
            .lines()
            .filter(|l| {
                l.split_once('=')
                    .map(|(k, _)| k.trim().eq_ignore_ascii_case("onboarding_completed"))
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(occurrences, 1);

        let _ = fs::remove_dir_all(parent);
    }

    #[test]
    fn test_startup_minimized_and_revealed_flags() {
        set_started_minimized(true);
        assert!(is_started_minimized());
        assert!(!is_window_revealed());

        mark_window_revealed();
        assert!(is_started_minimized());
        assert!(is_window_revealed());

        set_started_minimized(false);
        assert!(!is_started_minimized());
        assert!(is_window_revealed());
    }
}
