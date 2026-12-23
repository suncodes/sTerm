use super::{codex::Client, protocol::{Batch, Command, Event}, shell, transport::Connection, State};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::PathBuf, process::Stdio, sync::{Arc, Mutex}};
use tauri::{AppHandle, Manager};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, sync::mpsc};

const MOD: &str = include_str!("../../../integrations/claude-mod/hooks/register.js");

#[derive(Default)]
pub struct LinuxState { connections: Mutex<HashMap<(u32, u32), Arc<Connection>>> }

pub(super) struct RemoteCodex {
    pub client: Arc<Client>,
    pub endpoint: String,
    pub token: String,
}

impl LinuxState {
    fn insert(&self, connection: Arc<Connection>) {
        if let Some(previous) = self.connections.lock().unwrap().insert((connection.tab, connection.generation), connection) { previous.stop(); }
    }

    pub fn retire(&self, tab: u32, generation: u32) {
        if let Some(connection) = self.connections.lock().unwrap().remove(&(tab, generation)) { connection.stop(); }
    }

    pub fn stop(&self) {
        for connection in std::mem::take(&mut *self.connections.lock().unwrap()).into_values() { connection.stop(); }
    }

    #[cfg(debug_assertions)]
    pub(super) async fn codex_client(&self, tab: u32, generation: u32) -> Result<Arc<Client>, String> {
        let connection = self.connections.lock().unwrap().get(&(tab, generation)).cloned().ok_or("WSL 会话已断开")?;
        let backend = connection.codex.lock().await;
        Ok(backend.as_ref().ok_or("Codex backend")?.client.clone())
    }

    pub async fn end(&self, app: &AppHandle, runtime: &str, generation: u32, session_id: &str, operations_epoch: u64) -> Result<(), String> {
        let state = app.state::<State>();
        let row = state.hub.snapshot(runtime, false)?;
        let connection = self.connections.lock().unwrap().get(&(row.tab_id, row.generation)).cloned().ok_or("WSL 会话已断开")?;
        let _guard = connection.launch.lock().await;
        let current = state.hub.snapshot(runtime, true)?;
        if current.generation != generation || current.session_id != session_id || !current.allow_control || !current.capabilities.end || ["exited","offline","connecting"].contains(&current.state.as_str()) { return Err("会话不可结束或已替换".into()); }
        if !live(&connection) || !connection.runtimes.lock().unwrap().iter().any(|id| id == runtime) { return Err("原终端已关闭或替换".into()); }
        state.hub.check_operations_epoch(operations_epoch)?;
        connection.call("end", json!({"runtimeId":runtime})).await?;
        state.hub.finish(runtime);
        connection.retire_runtime(runtime).await;
        Ok(())
    }
}

async fn attach(app: &AppHandle, tab: u32, generation: u32, input: mpsc::Receiver<Vec<u8>>, output: mpsc::Sender<Vec<u8>>, cwd: Option<String>) -> Result<Vec<String>, String> {
    let connection = Connection::start(app.clone(), tab, generation, "wsl".into(), input, output);
    app.state::<State>().linux.insert(connection.clone());
    let directory = if cfg!(debug_assertions) { std::env::var("STERM_DEV_LINUX_DIR").ok() } else { None };
    let result = async {
        let environment: Value = if cfg!(debug_assertions) {
            std::env::var("STERM_DEV_LINUX_ENV").ok().and_then(|value|serde_json::from_str(&value).ok()).unwrap_or(Value::Null)
        } else { Value::Null };
        connection.send(json!({"cwd":cwd,"directory":directory,"environment":environment})).await?;
        let ready = connection.wait_ready().await?;
        let shell: Vec<String> = serde_json::from_value(ready["shell"].clone()).map_err(|_| "Linux 未返回启动入口")?;
        if shell.len() != 4 || shell[0] != "bash" || shell[1] != "--rcfile" || shell[3] != "-i" { return Err("无效的 Linux 启动入口".into()); }
        Ok(shell)
    }.await;
    if result.is_err() { app.state::<State>().linux.retire(tab, generation); }
    crate::diagnostics::record(&format!("linux attach tab={tab} generation={generation} result={}", if result.is_ok() {"ready"} else {"failed"}));
    result
}

#[derive(Deserialize)]
pub(super) struct WslRequest { pub args: Vec<String>, pub cwd: String }

fn wsl_arguments(args: &[String]) -> Option<(Vec<String>, Option<String>)> {
    let mut options = Vec::new(); let mut cwd = None; let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-d" | "--distribution" | "-u" | "--user" => {
                let value = args.get(index + 1)?;
                if value.is_empty() || value.contains('\0') { return None; }
                options.extend([args[index].clone(), value.clone()]); index += 2;
            }
            "--cd" => { cwd = Some(args.get(index + 1)?.clone()); index += 2; }
            _ => return None,
        }
    }
    Some((options, cwd))
}

pub(super) async fn wsl(app: &AppHandle, tab: u32, generation: u32, request: WslRequest) -> Result<Value, String> {
    let Some((options, cwd)) = wsl_arguments(&request.args) else { return Ok(json!({"passthrough":true})); };
    if !shell::enabled(app) { return Ok(json!({"passthrough":true})); }
    let mut architecture = tokio::process::Command::new("wsl.exe");
    architecture.args(&options).args(["--exec","uname","-m"]).current_dir(&request.cwd).creation_flags(0x0800_0000).kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(15),architecture.output()).await.map_err(|_|"读取 WSL 架构超时")?.map_err(|error|error.to_string())?;
    if !output.status.success() { return Err("无法读取 WSL 架构".into()); }
    let target = match String::from_utf8_lossy(&output.stdout).trim() { "x86_64"=>"x86_64-unknown-linux-musl", "aarch64"|"arm64"=>"aarch64-unknown-linux-musl", _=>return Err("当前 WSL 架构尚不支持 Agent 接入".into()) };
    let resource = helper(app,target)?;
    let mut convert = tokio::process::Command::new("wsl.exe");
    convert.args(&options).args(["--exec","wslpath","-a","-u"]).arg(&resource).current_dir(&request.cwd).creation_flags(0x0800_0000).kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(10),convert.output()).await.map_err(|_|"转换 WSL 辅助程序路径超时")?.map_err(|error|error.to_string())?;
    if !output.status.success() { return Err("无法定位 WSL 原生辅助程序".into()); }
    let executable = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !executable.starts_with('/') || executable.contains(['\n','\r','\0']) { return Err("无效 WSL 辅助程序路径".into()); }
    let mut command = tokio::process::Command::new("wsl.exe");
    command.args(&options).args(["--exec",&executable]);
    command.current_dir(&request.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(0x0800_0000).kill_on_drop(true);
    let mut process = command.spawn().map_err(|error| format!("无法启动 WSL 接入：{error}"))?;
    let mut reader = process.stdout.take().ok_or("WSL 输出不可用")?;
    let mut writer = process.stdin.take().ok_or("WSL 输入不可用")?;
    let (output, mut outgoing) = mpsc::channel::<Vec<u8>>(128);
    let (incoming, input) = mpsc::channel::<Vec<u8>>(128);
    tokio::spawn(async move {
        while let Some(data) = outgoing.recv().await { if writer.write_all(&data).await.is_err() { break; } }
    });
    tokio::spawn(async move {
        let mut buffer = vec![0; 32768];
        loop {
            let Ok(count) = reader.read(&mut buffer).await else { break };
            if count == 0 || incoming.send(buffer[..count].to_vec()).await.is_err() { break; }
        }
        let _ = process.wait().await;
    });
    let shell = attach(app, tab, generation, input, output, cwd).await?;
    let mut arguments = options;
    arguments.push("--exec".into()); arguments.extend(shell);
    Ok(json!({"args":arguments}))
}

fn helper(app:&AppHandle,target:&str)->Result<PathBuf,String> {
    let packaged=app.path().resource_dir().map_err(|error|error.to_string())?.join("linux-agent");
    let directory=if cfg!(debug_assertions) && !packaged.join("manifest.json").is_file() {PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/linux-agent")}else{packaged};
    let manifest:Value=serde_json::from_slice(&std::fs::read(directory.join("manifest.json")).map_err(|_|"缺少 WSL 原生辅助程序，请重新构建或安装完整版本")?).map_err(|_|"无效 WSL 辅助程序清单")?;
    let file=format!("sterm-linux-agent-{target}");
    if manifest["protocolVersion"]!=2 || manifest["artifacts"][target]["file"]!=file {return Err("WSL 辅助程序版本不匹配".into());}
    let path=directory.join(file);let bytes=std::fs::read(&path).map_err(|_|"缺少对应 WSL 架构的原生辅助程序")?;
    if manifest["artifacts"][target]["sha256"]!=format!("{:x}",Sha256::digest(&bytes)){return Err("WSL 原生辅助程序校验失败，请重新安装".into());}
    Ok(path)
}

fn live(connection: &Connection) -> bool {
    connection.app.state::<crate::AppState>().ptys.has_generation(connection.tab, connection.generation)
}

async fn launch(connection: &Arc<Connection>, body: &Value) -> Result<Value, String> {
    let _guard = connection.launch.lock().await;
    if !live(connection) { return Err("原终端已关闭或替换".into()); }
    let agent = body["agent"].as_str().ok_or("缺少 Agent")?;
    let args: Vec<String> = serde_json::from_value(body["args"].clone()).map_err(|_| "无效的 Agent 参数")?;
    if !["claude", "codex", "agy"].contains(&agent) || args.len() > 100 || args.iter().any(|arg| arg.len() > 32768 || arg.contains('\0')) { return Err("无效的 Agent 参数".into()); }
    let cwd = body["cwd"].as_str().ok_or("缺少 Linux 工作目录")?;
    let context=body["context"].as_str().ok_or("缺少 WSL 终端启动环境")?;
    let inspected = connection.call("inspect", json!({"agent":agent,"cwd":cwd,"context":context})).await?;
    let program = inspected["program"].as_str().ok_or("Linux Agent 不可用")?;
    let app = &connection.app; let state = app.state::<State>();
    let needed = app.state::<crate::remote::RemoteState>().current().is_some() || app.state::<crate::feishu::State>().streams_progress();
    if !shell::enabled(app) || !needed { return Ok(json!({"passthrough":true,"program":program})); }
    let mut options = if agent == "codex" { shell::codex_options(&args, cwd) }
        else if (agent == "claude" && shell::interactive_claude(&args)) || (agent == "agy" && super::antigravity::interactive(&args)) {
            Some(shell::Options { cwd:cwd.into(), tui:args.clone(), ..Default::default() })
        } else { None };
    let Some(ref mut options) = options else { return Ok(json!({"passthrough":true,"program":program,"message":"当前参数未接入 Linux Agent 正文模式"})); };
    let version = inspected["version"].as_str().unwrap_or_default();
    if let Err(message) = super::compatibility::check(agent, version) { return Ok(json!({"passthrough":true,"program":program,"message":message})); }
    let location = connection.call("inspect", json!({"agent":agent,"cwd":options.cwd,"baseCwd":cwd,"context":context})).await?;
    let cwd = location["cwd"].as_str().ok_or("缺少 Linux 工作目录")?;
    let ready = connection.ready.lock().unwrap().clone().ok_or("Linux 接入未就绪")?;
    let environment = if connection.environment == "wsl" { format!("wsl:{}:{}", ready["distribution"].as_str().unwrap_or_default(), ready["user"]) } else { connection.environment.clone() };
    if ["claude","codex","agy"].iter().any(|agent|state.hub.has_live_agent(connection.tab,connection.generation,agent)) { return Err("此终端已有 Agent 会话".into()); }
    if options.resume.as_ref().is_some_and(|id|state.hub.has_environment_session(agent,id,&environment)) { return Err("此会话已在同一环境的另一终端运行".into()); }
    state.hub.retire(connection.tab, connection.generation);
    let (runtime, token) = state.hub.register_remote(agent, connection.tab, connection.generation, cwd.into(), environment, false);
    connection.runtimes.lock().unwrap().push(runtime.clone());
    let result = async {
        let (arguments, env) = if agent == "claude" {
            let prepared = connection.call("claude", json!({"runtimeId":runtime,"mod":MOD})).await?;
            let mut arguments = vec!["--plugin-dir".into(), prepared["plugin"].as_str().ok_or("Claude 插件未就绪")?.into()];
            arguments.extend(args);
            (arguments, json!({"STERM_CLAUDE_REMOTE":token}))
        } else if agent == "agy" {
            let prepared=connection.call("agy_prepare",json!({"context":context})).await?;
            let title_command=prepared["titleCommand"].as_str().ok_or("Linux Antigravity 回调未就绪")?;
            let arguments=super::antigravity::arguments_with_settings(&options.tui,&prepared["settings"],title_command)?;
            state.agy.track(app.clone(),state.hub.clone(),runtime.clone(),Some(Arc::downgrade(connection)));
            (arguments,json!({"STERM_AGY_RUNTIME":runtime,"STERM_AGY_TITLE_TOKEN":token}))
        } else {
            let mut current = connection.codex.lock().await;
            if current.is_none() {
                let bearer = format!("{}{}",uuid::Uuid::new_v4().simple(),uuid::Uuid::new_v4().simple());
                let backend = connection.call("codex", json!({"program":program,"cwd":cwd,"token":bearer,"context":context,"runtimeId":runtime})).await?;
                let port = backend["port"].as_u64().and_then(|port|u16::try_from(port).ok()).ok_or("Codex 端口未就绪")?;
                let endpoint = format!("ws://127.0.0.1:{}", connection.forward_port(port, &runtime).await?);
                let client = Client::connect(&endpoint, &bearer, state.hub.clone()).await?;
                *current = Some(RemoteCodex { client, endpoint, token:bearer });
            }
            let server = current.as_ref().unwrap();
            let mut arguments = Vec::new();
            if let Some(resume) = &options.resume { arguments.extend(["resume".into(), resume.clone()]); }
            else if options.resume_picker { arguments.push("resume".into()); }
            server.client.watch_runtime(&runtime);
            let proxy = super::codex_proxy::start(&runtime, &server.endpoint, &server.token, server.client.clone(), state.hub.clone()).await?;
            let endpoint = connection.reverse(&proxy,&runtime).await?;
            arguments.extend(["--remote".into(), endpoint, "--remote-auth-token-env".into(), "STERM_CODEX_REMOTE".into(), "-C".into(), cwd.into()]);
            arguments.extend(options.tui.clone());
            (arguments, json!({"STERM_CODEX_REMOTE":token}))
        };
        if !live(connection) { return Err("原终端已关闭或替换".into()); }
        Ok(json!({"runtimeId":runtime,"program":program,"args":arguments,"env":env,"cwd":cwd}))
    }.await;
    if result.is_err() { state.hub.remove(&runtime); connection.retire_runtime(&runtime).await; }
    result
}

pub(super) async fn request(connection: &Arc<Connection>, message: &Value) -> Result<Value, String> {
    if !live(connection) { return Err("原终端已关闭或替换".into()); }
    let path = message["path"].as_str().ok_or("无效 Linux 请求")?;
    if path == "/launch" { return launch(connection, &message["body"]).await; }
    let state = connection.app.state::<State>();
    if path == "/finish" || path == "/started" {
        let _guard = connection.launch.lock().await;
        let runtime = message["body"]["runtimeId"].as_str().ok_or("缺少运行实例")?;
        if !connection.runtimes.lock().unwrap().iter().any(|owned|owned==runtime) { return Err("运行实例不属于当前终端".into()); }
        if path == "/started" {
            state.hub.set_end_capability(runtime);
            if let Some(pid)=message["body"]["pid"].as_u64().and_then(|pid|u32::try_from(pid).ok()) { state.agy.started(runtime,pid); }
        }
        else { state.hub.finish(runtime); connection.retire_runtime(runtime).await; }
        return Ok(json!({"ok":true}));
    }
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    if !(3..=4).contains(&parts.len()) || parts[0] != "bridge" { return Err("未知 Linux 接入请求".into()); }
    let runtime = parts[1];
    if !connection.runtimes.lock().unwrap().iter().any(|owned|owned==runtime)
        || !state.hub.authorize(runtime, message["token"].as_str().unwrap_or_default()) { return Err("Linux 会话凭据无效".into()); }
    if parts.len() == 4 {
        if parts[2] != "wait" { return Err("未知 Linux 接入请求".into()); }
        return Ok(state.hub.wait_interaction(runtime, parts[3]).await);
    }
    match parts[2] {
        "agy-title" => {
            let status:super::antigravity::TitleStatus=serde_json::from_value(message["body"].clone()).map_err(|_|"无效 Linux Antigravity 身份回调")?;
            state.agy.report(&state.hub,runtime,status).map_err(|_|"Linux Antigravity 会话身份已变化")?;
            Ok(json!({"ok":true}))
        }
        "identity" => Ok(json!({"sessionId":state.hub.snapshot(runtime,false)?.session_id})),
        "poll" => Ok(json!({"commands":state.hub.bridge_commands(runtime)})),
        "claim" => {
            let command: Command = serde_json::from_value(message["body"].clone()).map_err(|_| "无效 Linux 命令")?;
            state.hub.claim(runtime, &command)?;
            Ok(json!({"ok":true}))
        }
        "event" => {
            let batch: Batch = serde_json::from_value(message["body"].clone()).map_err(|_| "无效 Linux 事件")?;
            if batch.events.len() > 256 { return Err("Linux 事件批次过大".into()); }
            if state.hub.owned_in_environment(runtime,"claude",&batch.session_id) {
                state.hub.suspend(runtime)?;
                let previous = state.hub.snapshot(runtime,false)?.session_id;
                state.hub.apply(runtime,&previous,vec![Event::Error{message:"目标会话已在同一环境的另一终端运行，请在原终端选择其他会话".into()}])?;
                return Err("原生会话已由另一终端接入".into());
            }
            let events: Vec<Event> = batch.events.into_iter().map(serde_json::from_value).collect::<Result<_,_>>().map_err(|_| "无效 Linux 事件")?;
            state.hub.apply_transcript(runtime, &batch.session_id, batch.previous_session_id.as_deref(), events, None)?;
            Ok(json!({"ok":true}))
        }
        _ => Err("未知 Linux 接入请求".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_only_wraps_interactive_shells_and_preserves_literal_options() {
        let args = vec!["-d".into(), "Ubuntu 24.04".into(), "--user".into(), "developer".into(), "--cd".into(), "/work/a b".into()];
        let (options, cwd) = wsl_arguments(&args).unwrap();
        assert_eq!(options, args[..4]); assert_eq!(cwd.as_deref(), Some("/work/a b"));
        for args in [vec!["--exec".into(), "bash".into()], vec!["--list".into()], vec!["-d".into()]] { assert!(wsl_arguments(&args).is_none()); }
        assert!(wsl_arguments(&[]).is_some());
    }
}
