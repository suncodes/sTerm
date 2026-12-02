use data_encoding::BASE32_NOPAD;
use ring::hmac;
use serde::{Deserialize, Serialize};
use std::{
    num::NonZeroU32,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize, Serialize)]
enum Algorithm {
    Sha1,
    Sha256,
    Sha512,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Totp {
    key: Vec<u8>,
    algorithm: Algorithm,
    digits: u32,
    period: NonZeroU32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Code {
    pub(super) value: String,
    pub(super) expires_at: u64,
}

impl Totp {
    pub(super) fn parse(input: &str) -> Result<Self, String> {
        let input = input.trim();
        if input.len() > 4096 {
            return Err("TOTP 导入内容过长".into());
        }
        let mut secret = input.to_owned();
        let mut algorithm = None;
        let mut digits = None;
        let mut period = None;
        if input.contains("://") {
            let uri = url::Url::parse(input).map_err(|_| "无效的 TOTP 配置链接")?;
            if uri.scheme() != "otpauth" || uri.host_str() != Some("totp") {
                return Err("请选择绑定认证器时的 TOTP 二维码或配置链接".into());
            }
            let mut parameters = std::collections::BTreeMap::new();
            for (key, value) in uri.query_pairs() {
                if matches!(key.as_ref(), "secret" | "algorithm" | "digits" | "period")
                    && parameters
                        .insert(key.into_owned(), value.into_owned())
                        .is_some()
                {
                    return Err("TOTP 配置链接含重复参数".into());
                }
            }
            secret = parameters.remove("secret").ok_or("TOTP 配置链接缺少种子")?;
            algorithm = parameters.remove("algorithm");
            digits = parameters.remove("digits");
            period = parameters.remove("period");
        }
        let algorithm = match algorithm
            .as_deref()
            .unwrap_or("SHA1")
            .to_ascii_uppercase()
            .as_str()
        {
            "SHA1" => Algorithm::Sha1,
            "SHA256" => Algorithm::Sha256,
            "SHA512" => Algorithm::Sha512,
            _ => return Err("TOTP 配置使用了不支持的算法".into()),
        };
        let digits = digits
            .as_deref()
            .unwrap_or("6")
            .parse::<u32>()
            .ok()
            .filter(|digits| (6..=8).contains(digits))
            .ok_or("TOTP 验证码位数须为 6 至 8 位")?;
        let period = period
            .as_deref()
            .unwrap_or("30")
            .parse()
            .map_err(|_| "TOTP 有效期须为正整数秒")?;
        let encoded: String = secret
            .chars()
            .filter(|ch| !ch.is_ascii_whitespace() && *ch != '-')
            .collect();
        let key = BASE32_NOPAD
            .decode(
                encoded
                    .trim_end_matches('=')
                    .to_ascii_uppercase()
                    .as_bytes(),
            )
            .ok()
            .filter(|key| !key.is_empty())
            .ok_or("请输入有效的 Base32 TOTP 种子")?;
        Ok(Self {
            key,
            algorithm,
            digits,
            period,
        })
    }

    pub(super) fn now(&self) -> Result<Code, String> {
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "本机系统时间无效")?;
        self.at(elapsed.as_secs())
    }

    pub(super) fn at(&self, seconds: u64) -> Result<Code, String> {
        if !(6..=8).contains(&self.digits) || self.key.is_empty() {
            return Err("已保存的 TOTP 配置无效，请重新导入".into());
        }
        let period = u64::from(self.period.get());
        let counter = seconds / period;
        let algorithm = match self.algorithm {
            Algorithm::Sha1 => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
            Algorithm::Sha256 => hmac::HMAC_SHA256,
            Algorithm::Sha512 => hmac::HMAC_SHA512,
        };
        let key = hmac::Key::new(algorithm, &self.key);
        let tag = hmac::sign(&key, &counter.to_be_bytes());
        let bytes = tag.as_ref();
        let offset = usize::from(bytes[bytes.len() - 1] & 0x0f);
        let number =
            u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) & 0x7fff_ffff;
        let digits = self.digits as usize;
        let value = number % 10u32.pow(self.digits);
        Ok(Code {
            value: format!("{value:0digits$}"),
            expires_at: (counter + 1) * period * 1000,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_rfc_6238_vectors() {
        for (algorithm, key, first, next) in [
            (
                "SHA1",
                b"12345678901234567890".as_slice(),
                "94287082",
                "07081804",
            ),
            (
                "SHA256",
                b"12345678901234567890123456789012".as_slice(),
                "46119246",
                "68084774",
            ),
            (
                "SHA512",
                b"1234567890123456789012345678901234567890123456789012345678901234".as_slice(),
                "90693936",
                "25091201",
            ),
        ] {
            let seed = BASE32_NOPAD.encode(key);
            let totp = Totp::parse(&format!(
                "otpauth://totp/fixture?secret={seed}&digits=8&algorithm={algorithm}"
            ))
            .unwrap();
            assert_eq!(totp.at(59).unwrap().value, first);
            assert_eq!(totp.at(59).unwrap().expires_at, 60_000);
            assert_eq!(totp.at(1_111_111_109).unwrap().value, next);
        }
    }

    #[test]
    fn accepts_grouped_seed_and_checks_uri_parameters() {
        let totp = Totp::parse("gezd gnbv-gy3t qojq gezd gnbv gy3t qojq").unwrap();
        assert_eq!(totp.at(59).unwrap().value, "287082");
        let totp = Totp::parse("otpauth://totp/test?secret=GEZDGNBVGY3TQOJQ&period=60").unwrap();
        assert_eq!(totp.at(61).unwrap().expires_at, 120_000);
        assert!(Totp::parse("otpauth://hotp/test?secret=GEZDGNBVGY3TQOJQ").is_err());
        assert!(Totp::parse("otpauth://totp/test?secret=GEZDGNBVGY3TQOJQ&period=0").is_err());
        assert!(
            Totp::parse("otpauth://totp/test?secret=GEZDGNBVGY3TQOJQ&digits=6&digits=8").is_err()
        );
    }
}
