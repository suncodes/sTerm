//! SSH 登录自动化设置；默认关闭，仅用于之后发起的连接。
use super::check_window;
use crate::{app_dirs, storage};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::{Manager, WebviewWindow};

#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub(super) auto_otp: bool,
}

pub(super) fn path(window: &WebviewWindow) -> Result<PathBuf, String> {
    check_window(window)?;
    Ok(app_dirs::directory(window.app_handle(), "config")?.join("ssh-settings.json"))
}

pub(super) fn load(path: &Path) -> Result<Settings, String> {
    Ok(storage::read_json(path)?.unwrap_or_default())
}

fn set_auto_otp(path: &Path, enabled: bool) -> Result<Settings, String> {
    let _lock = storage::lock(path)?;
    let mut settings = load(path)?;
    settings.auto_otp = enabled;
    let bytes = serde_json::to_vec_pretty(&settings).map_err(|error| error.to_string())?;
    storage::write(path, &bytes, true)?;
    Ok(settings)
}

#[tauri::command]
pub fn ssh_settings_get(window: WebviewWindow) -> Result<Settings, String> {
    load(&path(&window)?)
}

#[tauri::command]
pub fn ssh_settings_set_auto_otp(window: WebviewWindow, enabled: bool) -> Result<Settings, String> {
    set_auto_otp(&path(&window)?, enabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn automation_requires_explicit_opt_in_and_persists() {
        let dir = TempDir::new();
        let path = dir.path().join("ssh-settings.json");
        assert!(!load(&path).unwrap().auto_otp);
        assert!(!path.exists());
        storage::write(&path, b"{}", false).unwrap();
        assert!(!load(&path).unwrap().auto_otp);
        assert!(set_auto_otp(&path, true).unwrap().auto_otp);
        assert!(load(&path).unwrap().auto_otp);
        assert!(!set_auto_otp(&path, false).unwrap().auto_otp);
        assert!(!load(&path).unwrap().auto_otp);
    }

    #[test]
    fn invalid_settings_are_preserved_instead_of_enabling_automation() {
        let dir = TempDir::new();
        let path = dir.path().join("ssh-settings.json");
        let invalid = br#"{"autoOtp":"true"}"#;
        storage::write(&path, invalid, false).unwrap();
        assert!(load(&path).is_err());
        assert!(set_auto_otp(&path, true).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), invalid);
    }
}
