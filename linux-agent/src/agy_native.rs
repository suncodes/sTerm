//! Windows 与 Linux 共用的 Antigravity 独立后端文件格式。
use serde_json::{json, Value};
use std::{fs, io::Read, path::Path};

pub(crate) fn launch_settings(directory: &Path) -> Result<Value, String> {
    let file = match fs::File::open(directory.join("settings.json")) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(_) => return Err("Antigravity 设置无法读取".into()),
    };
    let mut raw = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut raw).map_err(|_| "Antigravity 设置无法读取")?;
    if raw.len() > 1024 * 1024 { return Err("Antigravity 设置过大".into()); }
    let value: Value = serde_json::from_slice(&raw).map_err(|_| "Antigravity 设置无法解析")?;
    if !value.is_object() { return Err("Antigravity 设置必须是 JSON 对象".into()); }
    // 只返回启动兼容判断所需的配置，模型凭据及自定义命令留在原生环境。
    let mut settings = json!({});
    if let Some(title) = value.get("title") {
        settings["title"] = json!({"enabled":title["enabled"].as_bool().unwrap_or(true),
            "command":if title["command"].as_str().is_some_and(|command| !command.is_empty()) { "configured" } else { "" }});
    }
    if let Some(mode) = value["sharedServer"].as_str() {
        settings["sharedServer"] = json!(if mode == "off" { "off" } else { "configured" });
    }
    if value["agentViewOnStart"] == true { settings["agentViewOnStart"] = json!(true); }
    Ok(settings)
}

pub(crate) struct Discovery {
    pub(crate) http_port: u16,
    pub(crate) version: String,
    pub(crate) token: String,
}

impl Discovery {
    pub(crate) fn parse(value: &Value, pid: u32) -> Option<Self> {
        if value["pid"].as_u64() != Some(u64::from(pid)) || value["httpsPort"].as_u64() != Some(0) { return None; }
        let http_port = u16::try_from(value["httpPort"].as_u64()?).ok()?;
        let version = value["lsVersion"].as_str()?;
        let token = value["csrfToken"].as_str()?;
        if http_port == 0 || version.is_empty() || version.len() > 128 || token.is_empty() || token.len() > 256
            || token.chars().any(char::is_control) { return None; }
        Some(Self { http_port, version: version.into(), token: token.into() })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn value(&self, pid: u32) -> Value {
        json!({"pid":pid,"httpPort":self.http_port,"httpsPort":0,"lsVersion":self.version,"csrfToken":self.token})
    }
}

pub(crate) fn discover(directory: &Path, pid: u32) -> Result<Discovery, String> {
    let entries = fs::read_dir(directory.join("daemon")).map_err(|_| "Antigravity 本地后端尚未创建发现文件")?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("cli_") || !name.ends_with(".json") { continue; }
        let Ok(file) = fs::File::open(entry.path()) else { continue; };
        let Ok(value) = serde_json::from_reader::<_, Value>(file.take(16 * 1024)) else { continue; };
        let Some(discovery) = Discovery::parse(&value, pid) else { continue; };
        if name == format!("cli_{}.json", discovery.http_port) { return Ok(discovery); }
    }
    Err("未发现当前 Antigravity 进程的独立后端".into())
}
