use super::totp::{Code, Totp};
use super::{check_window, Options};
use crate::{app_dirs, secure, storage};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::{Manager, WebviewWindow};

#[derive(Deserialize, Serialize)]
pub struct ProfileInfo {
    pub(super) id: String,
    name: String,
    options: Options,
}

#[derive(Deserialize, Serialize)]
struct Profile {
    #[serde(flatten)]
    info: ProfileInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protected_password: Option<String>,
    #[serde(default)]
    password_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protected_totp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    totp_revision: Option<uuid::Uuid>,
}

fn read(path: &Path) -> Result<Vec<Profile>, String> {
    Ok(storage::read_json(path)?.unwrap_or_default())
}

fn write(path: &Path, profiles: &[Profile]) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(profiles).map_err(|error| error.to_string())?;
    storage::write(path, &bytes, false)
}

// 备份只包含连接配置，密文只保留在主配置中。
fn backup(path: &Path, profiles: &[Profile]) -> Result<(), String> {
    if profiles.is_empty() {
        return Ok(());
    }
    let info: Vec<_> = profiles.iter().map(|profile| &profile.info).collect();
    let bytes = serde_json::to_vec_pretty(&info).map_err(|error| error.to_string())?;
    storage::write(&path.with_extension("json.bak"), &bytes, false)
}

fn public_info(profiles: Vec<Profile>) -> Vec<ProfileInfo> {
    profiles.into_iter().map(|profile| profile.info).collect()
}

pub(super) fn save(
    path: &Path,
    id: Option<String>,
    name: String,
    options: Options,
) -> Result<Vec<ProfileInfo>, String> {
    let options = options.validated()?;
    let name = name.trim().to_owned();
    if name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err("连接名称最多 80 个字符，且不可包含换行等控制字符".into());
    }
    let _lock = storage::lock(path)?;
    let mut profiles = read(path)?;
    let index = id
        .as_ref()
        .map(|id| {
            profiles
                .iter()
                .position(|profile| &profile.info.id == id)
                .ok_or("这条 SSH 连接已移除，请刷新列表")
        })
        .transpose()?;
    backup(path, &profiles)?;
    match index {
        Some(index) => {
            let profile = &mut profiles[index];
            if !profile.info.options.same_account(&options) {
                profile.protected_password = None;
                profile.password_revision = profile.password_revision.wrapping_add(1);
                profile.protected_totp = None;
                profile.totp_revision = Some(uuid::Uuid::new_v4());
            }
            profile.info.name = name;
            profile.info.options = options;
        }
        None => profiles.push(Profile {
            info: ProfileInfo {
                id: uuid::Uuid::new_v4().to_string(),
                name,
                options,
            },
            protected_password: None,
            password_revision: 0,
            protected_totp: None,
            totp_revision: None,
        }),
    }
    write(path, &profiles)?;
    Ok(public_info(profiles))
}

fn remove(path: &Path, id: &str) -> Result<Vec<ProfileInfo>, String> {
    let _lock = storage::lock(path)?;
    let mut profiles = read(path)?;
    if let Some(index) = profiles.iter().position(|profile| profile.info.id == id) {
        backup(path, &profiles)?;
        profiles.remove(index);
        write(path, &profiles)?;
    }
    Ok(public_info(profiles))
}

#[derive(Deserialize, Serialize)]
struct PasswordData {
    options: Options,
    fingerprint: String,
    password: String,
}

#[derive(Clone)]
pub(super) struct ProfileStore {
    path: PathBuf,
    id: String,
}

pub(super) struct PasswordAccess {
    store: ProfileStore,
    options: Options,
    fingerprint: String,
    previous: Option<String>,
    revision: u64,
}

#[derive(Deserialize, Serialize)]
struct TotpData {
    profile_id: String,
    options: Options,
    fingerprint: String,
    totp: Totp,
}

pub(super) struct TotpAccess {
    store: ProfileStore,
    options: Options,
    fingerprint: String,
    revision: Option<uuid::Uuid>,
    has_totp: bool,
}

fn matching_profile(profiles: Vec<Profile>, id: &str, options: &Options) -> Option<Profile> {
    profiles
        .into_iter()
        .find(|profile| profile.info.id == id && profile.info.options.same_account(options))
}

fn decode_credential<T: serde::de::DeserializeOwned>(encoded: &str) -> Option<T> {
    let encrypted = STANDARD.decode(encoded).ok()?;
    let bytes = secure::protect(&encrypted, true).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn encode_credential<T: Serialize>(value: &T) -> Result<String, String> {
    let bytes = serde_json::to_vec(value).map_err(|_| "无法编码 SSH 凭证")?;
    Ok(STANDARD.encode(secure::protect(&bytes, false)?))
}

impl ProfileStore {
    pub(super) fn new(path: PathBuf, id: String) -> Self {
        Self { path, id }
    }

    pub(super) fn for_window(window: &WebviewWindow, id: String) -> Result<Self, String> {
        Ok(Self::new(path(window)?, id))
    }

    pub(super) fn password(
        self,
        mut options: Options,
        fingerprint: String,
    ) -> Result<Option<PasswordAccess>, String> {
        let Some(profile) = matching_profile(read(&self.path)?, &self.id, &options) else {
            return Ok(None);
        };
        let revision = profile.password_revision;
        options.identity_file = None;
        Ok(Some(PasswordAccess {
            store: self,
            options,
            fingerprint,
            previous: profile.protected_password,
            revision,
        }))
    }

    pub(super) fn totp(
        self,
        mut options: Options,
        fingerprint: String,
    ) -> Result<Option<TotpAccess>, String> {
        let Some(profile) = matching_profile(read(&self.path)?, &self.id, &options) else {
            return Ok(None);
        };
        options.identity_file = None;
        Ok(Some(TotpAccess {
            store: self,
            options,
            fingerprint,
            revision: profile.totp_revision,
            has_totp: profile.protected_totp.is_some(),
        }))
    }

    pub(super) fn forget_password(&self) -> Result<bool, String> {
        let _lock = storage::lock(&self.path)?;
        let mut profiles = read(&self.path)?;
        let Some(profile) = profiles
            .iter_mut()
            .find(|profile| profile.info.id == self.id)
        else {
            return Ok(false);
        };
        let removed = profile.protected_password.take().is_some();
        profile.password_revision = profile.password_revision.wrapping_add(1);
        write(&self.path, &profiles)?;
        Ok(removed)
    }

    fn forget_totp(&self) -> Result<bool, String> {
        let _lock = storage::lock(&self.path)?;
        let mut profiles = read(&self.path)?;
        let Some(profile) = profiles
            .iter_mut()
            .find(|profile| profile.info.id == self.id)
        else {
            return Ok(false);
        };
        let removed = profile.protected_totp.take().is_some();
        profile.totp_revision = Some(uuid::Uuid::new_v4());
        write(&self.path, &profiles)?;
        Ok(removed)
    }
}

impl PasswordAccess {
    pub(super) fn load(&self) -> Option<String> {
        let data: PasswordData = decode_credential(self.previous.as_deref()?)?;
        if data.fingerprint != self.fingerprint || !data.options.same_account(&self.options) {
            return None;
        }
        Some(data.password)
    }

    pub(super) fn remember(self, password: String) -> Result<(), String> {
        let _lock = storage::lock(&self.store.path)?;
        let mut profiles = read(&self.store.path)?;
        let profile = profiles
            .iter_mut()
            .find(|profile| {
                profile.info.id == self.store.id
                    && profile.info.options.same_account(&self.options)
                    && profile.password_revision == self.revision
            })
            .ok_or("SSH 连接配置或密码已更新，请重新连接后再保存")?;
        let data = PasswordData {
            options: self.options,
            fingerprint: self.fingerprint,
            password,
        };
        profile.protected_password = Some(encode_credential(&data)?);
        profile.password_revision = profile.password_revision.wrapping_add(1);
        write(&self.store.path, &profiles)
    }
}

impl TotpAccess {
    pub(super) fn has_totp(&self) -> bool {
        self.has_totp
    }

    pub(super) fn code(&self) -> Result<Option<Code>, String> {
        let profile = matching_profile(read(&self.store.path)?, &self.store.id, &self.options)
            .ok_or("SSH 连接配置已变更，请重新连接")?;
        let Some(saved) = profile.protected_totp else {
            return Ok(None);
        };
        let data: TotpData =
            decode_credential(&saved).ok_or("无法读取已绑定的 TOTP，请重新导入")?;
        if data.profile_id != self.store.id
            || data.fingerprint != self.fingerprint
            || !data.options.same_account(&self.options)
        {
            return Ok(None);
        }
        data.totp.now().map(Some)
    }

    pub(super) fn remember(&mut self, source: &str) -> Result<Code, String> {
        let totp = Totp::parse(source)?;
        let code = totp.now()?;
        let data = TotpData {
            profile_id: self.store.id.clone(),
            options: self.options.clone(),
            fingerprint: self.fingerprint.clone(),
            totp,
        };
        let encrypted = encode_credential(&data)?;
        let _lock = storage::lock(&self.store.path)?;
        let mut profiles = read(&self.store.path)?;
        let profile = profiles
            .iter_mut()
            .find(|profile| {
                profile.info.id == self.store.id
                    && profile.info.options.same_account(&self.options)
                    && profile.totp_revision == self.revision
            })
            .ok_or("SSH 连接配置或 TOTP 已更新，请重新连接后再导入")?;
        let revision = Some(uuid::Uuid::new_v4());
        profile.protected_totp = Some(encrypted);
        profile.totp_revision = revision;
        write(&self.store.path, &profiles)?;
        self.revision = revision;
        Ok(code)
    }
}

fn path(window: &WebviewWindow) -> Result<PathBuf, String> {
    check_window(window)?;
    Ok(app_dirs::directory(window.app_handle(), "config")?.join("ssh-connections.json"))
}

#[tauri::command]
pub async fn ssh_profile_list(window: WebviewWindow) -> Result<Vec<ProfileInfo>, String> {
    let path = path(&window)?;
    tauri::async_runtime::spawn_blocking(move || read(&path).map(public_info))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn ssh_profile_save(
    window: WebviewWindow,
    id: Option<String>,
    name: String,
    options: Options,
) -> Result<Vec<ProfileInfo>, String> {
    let path = path(&window)?;
    tauri::async_runtime::spawn_blocking(move || save(&path, id, name, options))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn ssh_profile_remove(
    window: WebviewWindow,
    id: String,
) -> Result<Vec<ProfileInfo>, String> {
    let path = path(&window)?;
    tauri::async_runtime::spawn_blocking(move || remove(&path, &id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn ssh_profile_forget_password(
    window: WebviewWindow,
    id: String,
) -> Result<bool, String> {
    let store = ProfileStore::for_window(&window, id)?;
    tauri::async_runtime::spawn_blocking(move || store.forget_password())
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn ssh_profile_forget_totp(window: WebviewWindow, id: String) -> Result<bool, String> {
    let store = ProfileStore::for_window(&window, id)?;
    tauri::async_runtime::spawn_blocking(move || store.forget_totp())
        .await
        .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    fn options(username: &str) -> Options {
        Options {
            host: " Example.test ".into(),
            port: 2222,
            username: username.into(),
            identity_file: None,
        }
    }

    #[test]
    fn profiles_survive_reload_edit_and_removal_independently() {
        let dir = TempDir::new();
        let path = dir.path().join("ssh-connections.json");
        assert!(read(&path).unwrap().is_empty());
        let first = save(&path, None, "开发机".into(), options("dev")).unwrap();
        let id = first[0].id.clone();
        let all = save(&path, None, "".into(), options("ops")).unwrap();
        assert_ne!(all[1].id, id);
        assert_eq!(all[0].options.host, "example.test");

        let edited = save(
            &path,
            Some(id.clone()),
            " 日常开发 ".into(),
            options("new-dev"),
        )
        .unwrap();
        assert_eq!(edited[0].name, "日常开发");
        assert_eq!(edited[0].id, id);
        assert_eq!(edited[0].options.username, "new-dev");
        let remaining = remove(&path, &id).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(read(&path).unwrap()[0].info.options.username, "ops");
        assert!(save(&path, Some(id.clone()), "旧连接".into(), options("dev")).is_err());
        assert_eq!(remove(&path, &id).unwrap().len(), 1);
    }

    #[test]
    fn saved_password_is_account_and_host_bound_and_never_exported() {
        let dir = TempDir::new();
        let path = dir.path().join("ssh-connections.json");
        let saved = save(&path, None, "开发机".into(), options("dev")).unwrap();
        let id = saved[0].id.clone();
        let open = |fingerprint: &str| {
            ProfileStore::new(path.clone(), id.clone())
                .password(options("dev").validated().unwrap(), fingerprint.into())
                .unwrap()
                .unwrap()
        };
        let password = " 本地验证密码 ";
        open("SHA256:first").remember(password.into()).unwrap();
        assert_eq!(open("SHA256:first").load().as_deref(), Some(password));
        assert!(open("SHA256:changed").load().is_none());
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("protected_password"));
        assert!(!raw.contains(password));
        assert!(ProfileStore::new(path.clone(), id.clone())
            .password(options("ops").validated().unwrap(), "SHA256:first".into())
            .unwrap()
            .is_none());

        let edited = save(&path, Some(id.clone()), "日常开发".into(), options("dev")).unwrap();
        assert!(!serde_json::to_string(&edited)
            .unwrap()
            .contains("protected_password"));
        assert!(!std::fs::read_to_string(path.with_extension("json.bak"))
            .unwrap()
            .contains("protected_password"));
        assert_eq!(open("SHA256:first").load().as_deref(), Some(password));
        let pending = open("SHA256:first");
        assert!(ProfileStore::new(path.clone(), id.clone())
            .forget_password()
            .unwrap());
        assert!(pending.remember("stale password".into()).is_err());
        assert!(open("SHA256:first").load().is_none());
        let access = open("SHA256:first");
        access.remember(password.into()).unwrap();
        save(
            &path,
            Some(id.clone()),
            "日常开发".into(),
            options("new-dev"),
        )
        .unwrap();
        assert!(!std::fs::read_to_string(&path)
            .unwrap()
            .contains("protected_password"));
    }

    #[test]
    fn totp_is_encrypted_scoped_and_revocable() {
        let dir = TempDir::new();
        let path = dir.path().join("ssh-connections.json");
        let options = options("dev").validated().unwrap();
        let profiles = save(&path, None, "TOTP fixture".into(), options.clone()).unwrap();
        let id = profiles[0].id.clone();
        let store = ProfileStore::new(path.clone(), id.clone());
        let open = |fingerprint: &str| {
            store
                .clone()
                .totp(options.clone(), fingerprint.into())
                .unwrap()
                .unwrap()
        };
        let seed = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        let mut active = open("SHA256:trusted");
        assert!(active.code().unwrap().is_none());
        assert_eq!(active.remember(seed).unwrap().value.len(), 6);
        assert!(active.code().unwrap().is_some());
        assert!(open("SHA256:changed").code().unwrap().is_none());
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("protected_totp") && !raw.contains(seed));
        let rows = save(&path, Some(id), "renamed".into(), options.clone()).unwrap();
        assert!(!serde_json::to_string(&rows)
            .unwrap()
            .contains("protected_totp"));
        assert!(!std::fs::read_to_string(path.with_extension("json.bak"))
            .unwrap()
            .contains("protected_totp"));
        assert!(store.forget_totp().unwrap());
        assert!(active.code().unwrap().is_none());
        assert!(active.remember(seed).is_err());
    }
}
