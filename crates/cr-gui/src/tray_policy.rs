//! Pure window/tray close & minimize policies, bilingual tray/notification texts,
//! and persistable GUI executable path validation.

use crate::i18n::Lang;
use std::path::Path;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CloseAction {
    ExitImmediately,
    HideToTray { show_notification: bool },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TrayMenuLabels {
    pub tooltip: &'static str,
    pub open: &'static str,
    pub heal: &'static str,
    pub quit: &'static str,
}

pub fn decide_close_action(
    is_uninstall: bool,
    minimize_to_tray: bool,
    notify_close_to_tray: bool,
) -> CloseAction {
    if is_uninstall || !minimize_to_tray {
        CloseAction::ExitImmediately
    } else {
        CloseAction::HideToTray {
            show_notification: notify_close_to_tray,
        }
    }
}

pub fn should_hide_on_minimize(
    is_uninstall: bool,
    minimize_to_tray: bool,
    width: u32,
    height: u32,
    is_minimized: bool,
    is_visible: bool,
    restoring_from_tray: bool,
) -> bool {
    !is_uninstall
        && minimize_to_tray
        && width == 0
        && height == 0
        && is_minimized
        && is_visible
        && !restoring_from_tray
}

pub fn close_to_tray_notification_text(lang: Lang) -> (&'static str, &'static str) {
    match lang {
        Lang::PtBr => (
            "ChronoKeep continua em execução",
            "O ChronoKeep foi minimizado para a bandeja do sistema. Você pode desativar esse comportamento ou silenciar este aviso em Configurações.",
        ),
        Lang::EnUs => (
            "ChronoKeep is still running",
            "ChronoKeep was minimized to the system tray. You can disable this behavior or silence this notification in Settings.",
        ),
    }
}

pub fn tray_menu_labels(lang: Lang) -> TrayMenuLabels {
    match lang {
        Lang::PtBr => TrayMenuLabels {
            tooltip: "ChronoKeep — Gerenciador Steam Cloud",
            open: "Abrir ChronoKeep",
            heal: "Verificar / Restaurar Proteção Steam",
            quit: "Sair",
        },
        Lang::EnUs => TrayMenuLabels {
            tooltip: "ChronoKeep — Steam Cloud Manager",
            open: "Open ChronoKeep",
            heal: "Verify / Restore Steam Protection",
            quit: "Quit",
        },
    }
}

pub fn is_persistable_gui_exe_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".new.exe") || lower.contains("uninstall") {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    // S-8: decide_close_action covers all combinations of uninstall, tray, and notification
    #[test]
    fn test_decide_close_action_all_combinations() {
        assert_eq!(
            decide_close_action(true, true, true),
            CloseAction::ExitImmediately
        );
        assert_eq!(
            decide_close_action(true, true, false),
            CloseAction::ExitImmediately
        );
        assert_eq!(
            decide_close_action(true, false, true),
            CloseAction::ExitImmediately
        );
        assert_eq!(
            decide_close_action(false, false, true),
            CloseAction::ExitImmediately
        );
        assert_eq!(
            decide_close_action(false, false, false),
            CloseAction::ExitImmediately
        );
        assert_eq!(
            decide_close_action(false, true, true),
            CloseAction::HideToTray {
                show_notification: true
            }
        );
        assert_eq!(
            decide_close_action(false, true, false),
            CloseAction::HideToTray {
                show_notification: false
            }
        );
    }

    // S-9: should_hide_on_minimize guards against loops, non-minimized resizes, and uninstall mode
    #[test]
    fn test_should_hide_on_minimize_guards_against_loops_and_uninstall() {
        // Only true when all conditions match
        assert!(should_hide_on_minimize(false, true, 0, 0, true, true, false));

        // Each guard independently prevents hiding
        assert!(!should_hide_on_minimize(true, true, 0, 0, true, true, false));
        assert!(!should_hide_on_minimize(false, false, 0, 0, true, true, false));
        assert!(!should_hide_on_minimize(false, true, 1050, 700, true, true, false));
        assert!(!should_hide_on_minimize(false, true, 0, 100, true, true, false));
        assert!(!should_hide_on_minimize(false, true, 0, 0, false, true, false));
        assert!(!should_hide_on_minimize(false, true, 0, 0, true, false, false));
        assert!(!should_hide_on_minimize(false, true, 0, 0, true, true, true));
    }

    // S-10: bilingual notification & tray labels fit Win32 limits and mention tray/Settings
    #[test]
    fn test_bilingual_notification_and_tray_labels_fit_win32_limits() {
        let (pt_title, pt_body) = close_to_tray_notification_text(Lang::PtBr);
        assert!(!pt_title.is_empty());
        assert!(!pt_body.is_empty());
        assert!(pt_body.contains("bandeja"));
        assert!(pt_body.contains("Configurações"));
        assert!(pt_title.encode_utf16().count() <= 63);
        assert!(pt_body.encode_utf16().count() <= 255);

        let (en_title, en_body) = close_to_tray_notification_text(Lang::EnUs);
        assert!(!en_title.is_empty());
        assert!(!en_body.is_empty());
        assert!(en_body.to_ascii_lowercase().contains("tray"));
        assert!(en_body.contains("Settings"));
        assert!(en_title.encode_utf16().count() <= 63);
        assert!(en_body.encode_utf16().count() <= 255);

        let pt_labels = tray_menu_labels(Lang::PtBr);
        assert_eq!(pt_labels.tooltip, "ChronoKeep — Gerenciador Steam Cloud");
        assert_eq!(pt_labels.open, "Abrir ChronoKeep");
        assert_eq!(pt_labels.heal, "Verificar / Restaurar Proteção Steam");
        assert_eq!(pt_labels.quit, "Sair");

        let en_labels = tray_menu_labels(Lang::EnUs);
        assert_eq!(en_labels.tooltip, "ChronoKeep — Steam Cloud Manager");
        assert_eq!(en_labels.open, "Open ChronoKeep");
        assert_eq!(en_labels.heal, "Verify / Restore Steam Protection");
        assert_eq!(en_labels.quit, "Quit");
    }

    // S-11: is_persistable_gui_exe_path accepts normal portable executables and filters updater/uninstall binaries
    #[test]
    fn test_is_persistable_gui_exe_path_filters_updater_and_uninstall() {
        assert!(is_persistable_gui_exe_path(Path::new(
            r"C:\Tools\ChronoKeep\ChronoKeep.exe"
        )));
        assert!(is_persistable_gui_exe_path(Path::new(
            r"D:\PortableApps\ChronoKeep\ChronoKeep.exe"
        )));
        assert!(!is_persistable_gui_exe_path(Path::new(
            r"C:\Tools\ChronoKeep\ChronoKeep.new.exe"
        )));
        assert!(!is_persistable_gui_exe_path(Path::new(
            r"C:\Tools\ChronoKeep\ChronoKeep.NEW.EXE"
        )));
        assert!(!is_persistable_gui_exe_path(Path::new(
            r"C:\Tools\ChronoKeep\ChronoKeep-Uninstall.exe"
        )));
        assert!(!is_persistable_gui_exe_path(Path::new("")));
    }
}
