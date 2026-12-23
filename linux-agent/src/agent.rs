use crate::{http, process, text, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    env,
    io::Read,
    os::unix::process::{CommandExt, ExitStatusExt},
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

pub fn environment(value: &Value) -> Result<BTreeMap<String, String>> {
    let object = value.as_object().ok_or("缺少终端环境")?;
    if object.len() > 1024 {
        return Err("终端环境过大".into());
    }
    object
        .iter()
        .map(|(key, value)| {
            let value = value.as_str().ok_or("无效终端环境")?;
            if key.is_empty()
                || key.contains(['=', '\0'])
                || value.contains('\0')
                || key.len() > 256
                || value.len() > 131072
            {
                return Err("无效终端环境".into());
            }
            Ok((key.clone(), value.to_string()))
        })
        .collect()
}

pub fn program(agent: &str) -> Result<PathBuf> {
    if !["claude", "codex", "agy"].contains(&agent) {
        return Err("不支持的 Agent".into());
    }
    let mut candidates: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|path| path.join(agent))
        .collect();
    if let Some(home) = env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/bin").join(agent));
    }
    candidates
        .into_iter()
        .find(|candidate| {
            candidate.is_file()
                && !candidate.with_extension("cmd").is_file()
                && process::executable(candidate)
                && candidate.canonicalize().ok().is_some_and(|path| {
                    !path
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .is_some_and(|extension| {
                            ["exe", "cmd", "bat"]
                                .iter()
                                .any(|blocked| extension.eq_ignore_ascii_case(blocked))
                        })
                })
        })
        .and_then(|path| std::path::absolute(path).ok())
        .ok_or_else(|| format!("当前终端中未找到 Linux 原生 {agent}"))
}

pub fn agy_title() {
    let mut bytes=Vec::new();
    if std::io::stdin().take(64*1024+1).read_to_end(&mut bytes).is_err() || bytes.len()>64*1024 { return; }
    let Ok(value)=serde_json::from_slice::<Value>(&bytes) else { return; };
    let field=|name:&str| value[name].as_str().unwrap_or_default();
    let revision = env::var_os("HOME").and_then(|home| crate::agy_transcript::revision(
        &PathBuf::from(home).join(".gemini/antigravity-cli"), field("conversation_id"), field("transcript_path")));
    let status=json!({"conversation_id":field("conversation_id"),"conversation_title":field("conversation_title"),
        "cwd":field("cwd"),"agent_state":field("agent_state"),
        "transcript_revision":revision,
        "model":{"display_name":value["model"]["display_name"].as_str(),"id":value["model"]["id"].as_str()}});
    if let (Ok(address),Ok(token),Ok(runtime))=(env::var("STERM_LINUX_BRIDGE"),env::var("STERM_AGY_TITLE_TOKEN"),env::var("STERM_AGY_RUNTIME")) {
        if runtime.len()==36 && runtime.bytes().all(|byte|byte.is_ascii_hexdigit()||byte==b'-') {
            let _=http::call_with_timeout(&address,&token,&format!("/bridge/{runtime}/agy-title"),status,Duration::from_secs(2));
        }
    }
    let title=field("conversation_title");
    println!("{}",if title.is_empty(){"Antigravity"}else{title});
}

pub fn run(agent: &str, arguments: &[String]) -> Result<i32> {
    let program = program(agent)?;
    let address = env::var("STERM_LINUX_BRIDGE").map_err(|_| "缺少 WSL 接入地址")?;
    let token = env::var("STERM_LINUX_TOKEN").map_err(|_| "缺少 WSL 接入凭据")?;
    if unsafe { libc::getpgrp() } != std::process::id() as i32
        && unsafe { libc::setpgid(0, 0) } != 0
    {
        return Err("无法建立 Agent 独立进程组".into());
    }
    let launch = http::call(
        &address,
        &token,
        "/launch",
        json!({"agent":agent,"args":arguments,"cwd":env::current_dir().map_err(|error|error.to_string())?,
        "program":program,"environment":env::vars().collect::<BTreeMap<_,_>>(),"parent":std::process::id()}),
    );
    let launch = match launch {
        Ok(value) => value,
        Err(message) => {
            eprintln!(
                "sTerm：Agent 正文接入不可用（{}），继续使用原生 CLI。",
                message.chars().take(300).collect::<String>()
            );
            return Err(Command::new(&program).args(arguments).exec().to_string());
        }
    };
    if let Some(message) = launch["message"].as_str() {
        eprintln!("sTerm：{message}");
    }
    if launch["passthrough"] == true {
        return Err(Command::new(&program).args(arguments).exec().to_string());
    }
    let runtime = text(&launch, "runtimeId")?;
    let mut command = Command::new(text(&launch, "program")?);
    command
        .args(
            launch["args"]
                .as_array()
                .ok_or("无效 Agent 参数")?
                .iter()
                .map(|value| value.as_str().ok_or_else(|| "无效 Agent 参数".to_string()))
                .collect::<Result<Vec<_>>>()?,
        )
        .current_dir(text(&launch, "cwd")?)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if let Some(values) = launch["env"].as_object() {
        for (key, value) in values {
            command.env(key, value.as_str().ok_or("无效启动环境")?);
        }
    }
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGQUIT, libc::SIG_IGN);
        command.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGQUIT, libc::SIG_DFL);
            Ok(())
        });
    }
    let result = (|| {
        let mut child = command
            .spawn()
            .map_err(|error| format!("启动 Agent 失败：{error}"))?;
        if let Err(error) = http::call(
            &address,
            &token,
            "/started",
            json!({"runtimeId":runtime,"pid":child.id(),"parent":std::process::id()}),
        ) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        let status = child.wait().map_err(|error| error.to_string())?;
        Ok(status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)))
    })();
    let _ = http::call(&address, &token, "/finish", json!({"runtimeId":runtime}));
    result
}
