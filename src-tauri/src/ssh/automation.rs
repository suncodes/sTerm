//! 只处理已绑定 TOTP 的一次自动选择和提交；异常后保留原有手动认证。
use super::{profiles::ProfileStore, totp::Code, Event, Options, Prompts};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MIN_VALIDITY_MS: u64 = 3_000;

#[derive(PartialEq)]
pub(super) enum AutoOtp {
    Disabled,
    Ready,
    Selected,
    Submitted,
}

impl AutoOtp {
    pub(super) fn new(enabled: bool) -> Self {
        if enabled { Self::Ready } else { Self::Disabled }
    }

    pub(super) fn stop(&mut self, prompts: &Prompts, message: &str) -> Result<(), String> {
        if *self != Self::Disabled {
            *self = Self::Disabled;
            prompts.send(Event::Notice { message: message.into() })?;
        }
        Ok(())
    }
}

pub(super) async fn saved_code(
    profile: Option<&(ProfileStore, String)>,
    options: &Options,
) -> Result<Option<Code>, String> {
    let Some((store, fingerprint)) = profile.cloned() else { return Ok(None) };
    let options = options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        match store.totp(options, fingerprint)? {
            Some(access) => access.code(),
            None => Ok(None),
        }
    })
    .await
    .map_err(|_| "无法读取已绑定的 TOTP".to_string())?
}

fn now_ms() -> Result<u64, String> {
    SystemTime::now().duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .map_err(|_| "本机系统时间无效".into())
}

fn refresh_delay(expires_at: u64, now: u64) -> Option<Duration> {
    let remaining = expires_at.saturating_sub(now);
    (remaining <= MIN_VALIDITY_MS).then(|| Duration::from_millis(remaining + 25))
}

pub(super) async fn fresh_code(
    profile: Option<&(ProfileStore, String)>,
    options: &Options,
) -> Result<Option<Code>, String> {
    // 最多等一个周期；醒来重新读配置，已清除或变更的凭证不能继续使用。
    for attempt in 0..2 {
        let Some(code) = saved_code(profile, options).await? else { return Ok(None) };
        match refresh_delay(code.expires_at, now_ms()?) {
            None => return Ok(Some(code)),
            Some(delay) if attempt == 0 => tokio::time::sleep(delay).await,
            _ => return Err("验证码有效期不足，请手动完成验证".into()),
        }
    }
    Err("无法取得有效的 TOTP 验证码".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiring_codes_wait_with_a_bound_and_valid_codes_do_not_wait() {
        assert_eq!(refresh_delay(10_000, 6_999), None);
        assert_eq!(refresh_delay(10_000, 7_000), Some(Duration::from_millis(3_025)));
        assert_eq!(refresh_delay(10_000, 10_000), Some(Duration::from_millis(25)));
        assert_eq!(refresh_delay(10_000, 11_000), Some(Duration::from_millis(25)));
    }
}
