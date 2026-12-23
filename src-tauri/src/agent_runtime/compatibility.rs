use semver::Version;

pub(super) fn check(agent: &str, output: &str) -> Result<(), String> {
    let (minimum, required) = match agent {
        "claude" => ("2.1.287", "Claude Mods"),
        "codex" => ("0.145.0", "原生远程终端、后端认证及带回合身份的历史分页"),
        "agy" => ("1.6.2", "Antigravity 独立后端及原生状态流"),
        _ => return Err("不支持的 Agent".into()),
    };
    let version = output.split_whitespace()
        .find_map(|part| Version::parse(part.strip_prefix('v').unwrap_or(part)).ok())
        .ok_or_else(|| format!("无法识别 {agent} 版本：{}", output.trim().chars().take(160).collect::<String>()))?;
    if version < Version::parse(minimum).unwrap() {
        return Err(format!("Agent 接入需要 {agent} >= {minimum}（{required}），检测到 {version}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::check;

    #[test]
    fn minimum_versions_follow_required_native_features() {
        assert!(check("claude", "2.1.286 (Claude Code)").unwrap_err().contains("2.1.287"));
        assert!(check("claude", "2.1.287 (Claude Code)").is_ok());
        assert!(check("codex", "codex-cli 0.144.0").unwrap_err().contains("带回合身份的历史分页"));
        assert!(check("codex", "codex-cli 0.145.0").is_ok());
    }

    #[test]
    fn newer_versions_are_not_limited_to_tested_releases() {
        for version in ["2.1.288", "2.1.322", "2.1.339", "2.2.0", "3.0.0"] {
            assert!(check("claude", &format!("{version} (Claude Code)")).is_ok(), "{version}");
        }
        for version in ["0.146.0", "0.170.0", "0.173.0", "0.200.0", "1.0.0"] {
            assert!(check("codex", &format!("codex-cli {version}")).is_ok(), "{version}");
        }
        assert!(check("codex", "codex-cli 0.99.0").is_err());
    }

    #[test]
    fn version_prefixes_builds_and_prereleases_use_semantic_order() {
        assert!(check("codex", "codex-cli v0.145.0+vendor.1").is_ok());
        assert!(check("claude", "2.1.287-beta.1 (Claude Code)").is_err());
        assert!(check("codex", "codex-cli 0.145.0-alpha.1").is_err());
        assert!(check("codex", "codex-cli 0.146.0-alpha.1").is_ok());
    }

    #[test]
    fn missing_or_invalid_versions_explain_the_failure() {
        for output in ["", "codex-cli", "codex-cli 0.145", "codex-cli 0.145.x", "codex-cli 0.145.0invalid"] {
            assert!(check("codex", output).unwrap_err().starts_with("无法识别 codex 版本"));
        }
        assert!(check("unknown", "9.0.0").is_err());
        assert!(check("codex", &"x".repeat(4096)).unwrap_err().chars().count() < 200);
    }
}
