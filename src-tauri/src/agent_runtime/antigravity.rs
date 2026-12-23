//! AGY 独立 TUI 后端适配。发现、认证及订阅均限定在当前已登记的进程。
use super::{antigravity_mapping::{self, Projection}, antigravity_transcript::{Transcript, Turn}, history::Source, hub::SharedHub, protocol::{Action, Capabilities, Command, Event, Item}, transport::Connection};
use axum::{extract::{ConnectInfo, Path as RoutePath, State as AxumState}, http::{HeaderMap, StatusCode}, Json, Router, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, io::Read, net::SocketAddr, path::PathBuf, sync::{Arc, Mutex, Weak}, time::{Duration, Instant}};
use tauri::{AppHandle, Manager as _};
use tokio::sync::watch;

#[path = "../../../linux-agent/src/agy_native.rs"]
mod native;

const SERVICE: &str = "/exa.language_server_pb.LanguageServerService/";
const MAX_FRAME: usize = 16 * 1024 * 1024;
const LIVE_STEPS_AHEAD: u32 = 120;
const TITLE_COMMAND: &str = "\"%STERM_AGY_EXECUTABLE%\" --sterm-agy-title";

fn data_directory() -> Result<PathBuf, String> {
    std::env::var_os("USERPROFILE").map(PathBuf::from).map(|home| home.join(".gemini/antigravity-cli"))
        .ok_or_else(|| "无法确定 Antigravity 用户目录".into())
}

fn split_arguments(args: &[String]) -> Option<(Vec<String>, Option<&str>)> {
    let mut i = 0;
    let mut native = Vec::new();
    let mut settings = None;
    while i < args.len() {
        let arg = &args[i];
        let (option, inline) = arg.split_once('=').map(|(option, value)| (option, Some(value))).unwrap_or((arg, None));
        if ["-c", "--continue", "--no-server", "--sandbox", "--dangerously-skip-permissions"].contains(&option) {
            native.push(arg.clone());
            i += 1;
        } else if ["-r", "--resume", "--conversation", "-i", "--prompt-interactive", "--model", "--effort",
            "--mode", "--agent", "--project", "--add-dir", "--settings", "--log-file"].contains(&option) {
            let (end, value) = match inline { Some(value) => (i+1, value), None => (i+2, args.get(i+1)?.as_str()) };
            if option == "--settings" { settings = Some(value); }
            else { native.extend_from_slice(&args[i..end]); }
            i = end;
        } else { return None; }
    }
    Some((native, settings))
}

/// 只接入已验证的独立交互模式；其余参数仍走原生 Shell 调用。
pub(super) fn interactive(args: &[String]) -> bool { split_arguments(args).is_some() }

/// 原设置保持原生加载，只为本次启动添加用于精确绑定的 title 回调。
pub(super) fn arguments(args: Vec<String>) -> Result<Vec<String>, String> {
    let global = native::launch_settings(&data_directory()?)?;
    arguments_with_settings(&args, &global, TITLE_COMMAND)
}

pub(super) fn arguments_with_settings(args: &[String], global: &Value, title_command: &str) -> Result<Vec<String>, String> {
    let (mut native, settings) = split_arguments(args).ok_or("当前 Antigravity 命令使用原生 CLI")?;
    // 设置文件可能包含认证信息，应继续交给原生 CLI 加载。
    let mut local: Value = settings.map(serde_json::from_str).transpose()
        .map_err(|_| "暂不接入使用独立设置文件的 Antigravity 会话")?.unwrap_or_else(||json!({}));
    if !local.is_object() || !global.is_object() { return Err("Antigravity 设置必须是 JSON 对象".into()); }
    let effective = |key: &str| local.get(key).unwrap_or(&global[key]);
    if effective("title")["enabled"] != false && effective("title")["command"].as_str().is_some_and(|value| !value.is_empty()) {
        return Err("当前 Antigravity 会话已配置自定义 title".into());
    }
    if effective("agentViewOnStart") == true || (!native.iter().any(|arg| arg == "--no-server")
        && effective("sharedServer").as_str().is_some_and(|value| value != "off")) {
        return Err("当前 Antigravity 会话使用 Agent View 或共享服务器".into());
    }
    if !native.iter().any(|arg| arg == "--no-server") { native.push("--no-server".into()); }
    local["title"] = json!({"type":"command","command":title_command,"enabled":true});
    native.extend(["--settings".into(), local.to_string()]);
    Ok(native)
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub(super) struct TitleStatus {
    conversation_id: String,
    conversation_title: String,
    cwd: String,
    model: Value,
    agent_state: String,
    transcript_revision: Option<String>,
}

impl TitleStatus {
    fn model(&self) -> String {
        self.model["display_name"].as_str().or(self.model["id"].as_str()).unwrap_or_default().chars().take(256).collect()
    }
    fn events(&self) -> Vec<Event> {
        let mut metadata = json!({});
        if !self.conversation_title.is_empty() { metadata["title"] = json!(self.conversation_title.chars().take(512).collect::<String>()); }
        if !self.cwd.is_empty() { metadata["cwd"] = json!(self.cwd.chars().take(8192).collect::<String>()); }
        vec![Event::Settings { model: Some(self.model()), policy: None }, Event::Metadata { value: metadata }]
    }
}

/// 由原生 title 子进程调用，使用本次启动的私有环境凭据，不初始化 Tauri 窗口。
pub(crate) fn title_callback() {
    let mut bytes = Vec::new();
    if std::io::stdin().take(64 * 1024 + 1).read_to_end(&mut bytes).is_err() || bytes.len() > 64 * 1024 { return; }
    let Ok(status) = serde_json::from_slice::<TitleStatus>(&bytes) else { return };
    if let (Ok(address), Ok(token)) = (std::env::var("STERM_AGY_TITLE_URL"), std::env::var("STERM_AGY_TITLE_TOKEN")) {
        if let Ok(url) = reqwest::Url::parse(&address) {
            if url.scheme() == "http" && url.host_str() == Some("127.0.0.1") {
                if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    runtime.block_on(async {
                        if let Ok(client) = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
                            .timeout(Duration::from_secs(2)).build() {
                            let _ = client.post(url).bearer_auth(token).json(&status).send().await;
                        }
                    });
                }
            }
        }
    }
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{}", if status.conversation_title.is_empty() { "Antigravity" } else { status.conversation_title.as_str() });
}

#[derive(Clone, Default)]
struct Binding { pid: Option<u32>, title: TitleStatus, seen_working: bool, blocked: bool }

#[derive(Clone, Default)]
pub(super) struct AgyState {
    bindings: Arc<Mutex<HashMap<String, watch::Sender<Binding>>>>,
}

impl AgyState {
    pub(super) fn track(&self, app: AppHandle, hub: SharedHub, runtime: String, connection: Option<Weak<Connection>>) {
        let (sender, receiver) = watch::channel(Binding::default());
        self.bindings.lock().unwrap().insert(runtime.clone(), sender);
        let bindings = Arc::downgrade(&self.bindings);
        tokio::spawn(async move {
            run(app, hub, &runtime, receiver, connection).await;
            if let Some(bindings) = bindings.upgrade() { bindings.lock().unwrap().remove(&runtime); }
        });
    }

    pub(super) fn started(&self, runtime: &str, pid: u32) {
        if let Some(binding) = self.bindings.lock().unwrap().get(runtime) { binding.send_modify(|state| state.pid = Some(pid)); }
    }

    pub(super) fn terminal_event(&self, runtime: &str, event: crate::agent_turn::AgentEvent) {
        use crate::agent_turn::AgentEvent;
        let blocked = match event {
            AgentEvent::Blocked => true,
            AgentEvent::Start | AgentEvent::Prompt | AgentEvent::Ready | AgentEvent::Complete | AgentEvent::Unblocked | AgentEvent::Error | AgentEvent::End => false,
            _ => return,
        };
        if let Some(binding) = self.bindings.lock().unwrap().get(runtime) {
            binding.send_if_modified(|state| {
                if state.blocked == blocked { return false; }
                state.blocked = blocked;
                true
            });
        }
    }

    pub(super) fn report(&self, hub: &SharedHub, runtime: &str, status: TitleStatus) -> Result<(), StatusCode> {
        if !status.conversation_id.is_empty() && uuid::Uuid::parse_str(&status.conversation_id).is_err() { return Err(StatusCode::BAD_REQUEST); }
        if !hub.is_alive(runtime) { return Err(StatusCode::CONFLICT); }
        let bindings = self.bindings.lock().unwrap();
        let binding = bindings.get(runtime).ok_or(StatusCode::NOT_FOUND)?;
        let mut failed = false;
        binding.send_if_modified(|state| {
            if state.title == status { return false; }
            if state.title.conversation_id != status.conversation_id {
                if hub.suspend(runtime).is_err() {
                    failed = true;
                    return false;
                }
                state.seen_working = false;
                state.blocked = false;
            }
            state.seen_working |= matches!(status.agent_state.as_str(), "working" | "tool_use");
            state.title = status;
            true
        });
        if failed { Err(StatusCode::CONFLICT) } else { Ok(()) }
    }
}

#[derive(Clone)]
struct TitleBridge { hub: SharedHub, agy: AgyState }

async fn report_title(AxumState(state): AxumState<TitleBridge>, RoutePath(id): RoutePath<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(status): Json<TitleStatus>) -> Result<Json<Value>, StatusCode> {
    if !super::bridge::allowed(&state.hub, &id, &headers, peer) { return Err(StatusCode::UNAUTHORIZED); }
    state.agy.report(&state.hub, &id, status)?;
    Ok(Json(json!({"ok":true})))
}

pub(super) fn routes(hub: SharedHub, agy: AgyState) -> Router {
    Router::new().route("/bridge/{id}/agy-title", post(report_title)).with_state(TitleBridge { hub, agy })
}

#[derive(Clone)]
pub(super) struct Client { http: reqwest::Client, port: u16, token: String }

impl Client {
    async fn discover(pid: u32, runtime: &str, connection: Option<&Weak<Connection>>) -> Result<Self, String> {
        let (discovery, port) = if let Some(connection) = connection {
            let connection = connection.upgrade().ok_or("WSL 会话已断开")?;
            let value = connection.call("agy_backend", json!({"runtimeId":runtime,"pid":pid})).await?;
            let discovery = native::Discovery::parse(&value, pid).ok_or("无法确认 Linux Antigravity 后端身份")?;
            super::compatibility::check("agy", &discovery.version)?;
            let port = connection.forward_port(discovery.http_port, runtime).await?;
            (discovery, port)
        } else {
            let discovery = native::discover(&data_directory()?, pid)?;
            super::compatibility::check("agy", &discovery.version)?;
            let port = discovery.http_port;
            (discovery, port)
        };
        let http = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3)).build().map_err(|_| "无法创建 Antigravity 本地客户端")?;
        Ok(Self { http, port, token: discovery.token })
    }

    fn request(&self, method: &str) -> reqwest::RequestBuilder {
        self.http.post(format!("http://127.0.0.1:{}{SERVICE}{method}", self.port))
            .header("x-codeium-csrf-token", &self.token).header("x-antigravity-csrf-token", &self.token)
            .header("connect-protocol-version", "1")
    }

    async fn call(&self, method: &str, body: Value) -> Result<Value, String> {
        let mut response = self.request(method).json(&body).timeout(Duration::from_secs(8)).send().await
            .map_err(|_| format!("Antigravity {method} 请求失败，请核对原生会话"))?;
        if !response.status().is_success() { return Err(format!("Antigravity {method} 未确认操作（HTTP {}）", response.status().as_u16())); }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "Antigravity 响应读取失败")? {
            if bytes.len().saturating_add(chunk.len()) > MAX_FRAME { return Err("Antigravity 响应超过大小限制".into()); }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| "无法解析 Antigravity 本地响应".into())
    }

    async fn metadata(&self, conversation: &str) -> Result<Value, String> {
        let meta = self.call("GetConversationMetadata", json!({"conversationId":conversation})).await?;
        if meta["metadata"]["rootConversationId"] != conversation || !meta["trajectoryId"].is_string() {
            return Err("无法核对 Antigravity 主会话身份".into());
        }
        Ok(meta)
    }

    async fn stream(&self, conversation: &str, start: u32, end: u32) -> Result<Stream, String> {
        let subscriber = uuid::Uuid::new_v4().to_string();
        let payload = serde_json::to_vec(&json!({"conversationId":conversation,"subscriberId":subscriber,
            "trajectoryVerbosity":"CLIENT_TRAJECTORY_VERBOSITY_PROD_UI",
            "initialStepsPageBounds":{"startIndex":start,"endIndexExclusive":end}})).map_err(|_| "无法准备 Antigravity 订阅")?;
        let mut frame = vec![0]; frame.extend_from_slice(&(payload.len() as u32).to_be_bytes()); frame.extend(payload);
        let response = tokio::time::timeout(Duration::from_secs(8), self.request("StreamAgentStateUpdates")
            .header("content-type", "application/connect+json").body(frame).send()).await
            .map_err(|_| "Antigravity 订阅超时")?.map_err(|_| "Antigravity 订阅失败")?;
        if !response.status().is_success() || !response.headers().get("content-type").and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("application/connect+json")) { return Err("Antigravity 不支持当前状态流".into()); }
        Ok(Stream { response, buffered: Vec::new(), subscriber })
    }

    pub(super) async fn history_page(&self, conversation: &str, before: Option<&str>, cursor: Option<&str>, limit: usize) -> Result<(Vec<Item>, Option<String>), String> {
        let meta = self.metadata(conversation).await?;
        let trajectory = meta["trajectoryId"].as_str().ok_or("缺少轨迹身份")?;
        let total = meta["numSteps"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32;
        let position = |id: &str| -> Option<u32> { id.strip_prefix(trajectory)?.strip_prefix(':')?.split(':').next()?.parse().ok() };
        let end = if let Some(cursor) = cursor { position(cursor).ok_or("Antigravity 历史游标已变化")? }
            else if let Some(before) = before { position(before).ok_or("Antigravity 轨迹已变化")? }
            else { total };
        let end = end.min(total);
        if end == 0 { return Ok((Vec::new(), None)); }
        let start = end.saturating_sub(limit as u32);
        let mut stream = self.stream(conversation, start, end).await?;
        let first = tokio::time::timeout(Duration::from_secs(8), stream.next()).await.map_err(|_| "Antigravity 历史读取超时")??;
        let update = &first["update"];
        if update["conversationId"] != conversation || update["trajectoryId"] != trajectory { return Err("Antigravity 历史会话已变化".into()); }
        let patch = &update["mainTrajectoryUpdate"]["stepsUpdate"];
        let indices = patch["indices"].as_array().ok_or("Antigravity 未返回历史位置")?;
        let steps = patch["steps"].as_array().ok_or("Antigravity 未返回历史正文")?;
        if indices.len() != steps.len() { return Err("Antigravity 历史响应不完整".into()); }
        let mut items = Vec::new();
        for (index, step) in indices.iter().zip(steps) {
            let index = index.as_u64().and_then(|value|u32::try_from(value).ok()).ok_or("无效的历史位置")?;
            if (start..end).contains(&index) { items.extend(antigravity_mapping::items(trajectory, index, step)); }
        }
        Ok((items, (start > 0).then(||format!("{trajectory}:{start}"))))
    }
}

struct Stream { response: reqwest::Response, buffered: Vec<u8>, subscriber: String }

impl Stream {
    async fn next(&mut self) -> Result<Value, String> {
        loop {
            if self.buffered.len() >= 5 {
                let flags = self.buffered[0];
                let length = u32::from_be_bytes(self.buffered[1..5].try_into().unwrap()) as usize;
                if length > MAX_FRAME || flags != 0 && flags != 2 { return Err("Antigravity 状态帧不受支持".into()); }
                if self.buffered.len() >= length + 5 {
                    if flags == 2 { return Err("Antigravity 状态流已结束".into()); }
                    let value = serde_json::from_slice(&self.buffered[5..length+5]).map_err(|_| "Antigravity 状态帧无法解析")?;
                    self.buffered.drain(..length+5);
                    return Ok(value);
                }
            }
            let chunk = self.response.chunk().await.map_err(|_| "Antigravity 状态流已断开")?.ok_or("Antigravity 状态流已结束")?;
            if self.buffered.len().saturating_add(chunk.len()) > MAX_FRAME + 5 { return Err("Antigravity 状态帧超过大小限制".into()); }
            self.buffered.extend_from_slice(&chunk);
        }
    }
}

async fn run(app: AppHandle, hub: SharedHub, runtime: &str, mut binding: watch::Receiver<Binding>, connection: Option<Weak<Connection>>) {
    let mut client: Option<Arc<Client>> = None;
    let mut identity = String::new();
    let mut failures = 0u32;
    while hub.is_alive(runtime) {
        let changed = hub.changed.notified();
        tokio::pin!(changed); changed.as_mut().enable();
        let current = binding.borrow_and_update().clone();
        let conversation = current.title.conversation_id.clone();
        if identity != conversation { identity = conversation.clone(); failures = 0; }
        if let Some(pid) = current.pid {
            if !conversation.is_empty() && failures < 3 {
                if client.is_none() {
                    match Client::discover(pid, runtime, connection.as_ref()).await {
                        Ok(found) => client = Some(Arc::new(found)),
                        Err(error) => {
                            if let Some(connection) = &connection {
                                let transcript = Arc::new(Transcript::new(connection.clone(), runtime, pid));
                                match connected_transcript(&app, &hub, runtime, &transcript, &mut binding, &conversation).await {
                                    Ok(()) => continue,
                                    Err(error) => {
                                        if binding.borrow().title.conversation_id != conversation { continue; }
                                        hub.disconnect(runtime);
                                        if let Ok(session) = hub.snapshot(runtime, false) { let _ = hub.apply(runtime, &session.session_id, vec![Event::Error { message:error }]); }
                                    }
                                }
                            } else if let Ok(session) = hub.snapshot(runtime, false) { let _ = hub.apply(runtime, &session.session_id, vec![Event::Error { message:error }]); }
                        }
                    }
                }
                if let Some(client) = &client {
                    let connected_at = Instant::now();
                    match connected(&app, &hub, runtime, client, &mut binding, current.title, current.seen_working).await {
                        Ok(()) => { continue; }
                        Err(error) => {
                            if binding.borrow().title.conversation_id != conversation { continue; }
                            if connected_at.elapsed() > Duration::from_secs(10) { failures = 0; }
                            hub.disconnect(runtime);
                            if let Ok(session) = hub.snapshot(runtime, false) { let _ = hub.apply(runtime, &session.session_id, vec![Event::Error { message: error }]); }
                        }
                    }
                }
                failures += 1;
                if failures < 3 && hub.is_alive(runtime) {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(250 * u64::from(failures))) => {},
                        result = binding.changed() => { if result.is_err() { break; } },
                    }
                    continue;
                }
            } else if conversation.is_empty() && hub.snapshot(runtime, false).is_ok_and(|session| !session.session_id.is_empty()) {
                let _ = hub.apply(runtime, "", vec![Event::Ready { session_id:String::new(), model:String::new(), models:Vec::new(), capabilities:Capabilities::default() }]);
                let _ = hub.suspend(runtime);
            }
        }
        if !hub.is_alive(runtime) { break; }
        tokio::select! { _ = changed => {}, result = binding.changed() => { if result.is_err() { break; } } }
    }
    hub.set_agy_history(runtime, None);
}

/// Linux 独立模式可能没有可认证的 RPC 入口。利用原生 title 的身份和存档变动通知，
/// 继续复用相同的会话、输入、历史与飞书进展，能力以实际存档能确认的范围为限。
async fn connected_transcript(app: &AppHandle, hub: &SharedHub, runtime: &str, transcript: &Arc<Transcript>, binding: &mut watch::Receiver<Binding>, conversation: &str) -> Result<(), String> {
    let mut previous: Option<TitleStatus> = None;
    let mut turn = Turn::default();
    let mut state = String::new();
    let mut awaiting_turn = false;
    let mut stopped = String::new();
    let mut blocked = false;
    let mut completed_at = None;
    loop {
        let changed = hub.changed.notified();
        tokio::pin!(changed); changed.as_mut().enable();
        if !hub.is_alive(runtime) { return Ok(()); }
        let current = binding.borrow_and_update().clone();
        let title = current.title;
        if title.conversation_id != conversation { return Ok(()); }
        if previous.as_ref() != Some(&title) || blocked != current.blocked {
            let initial = previous.is_none();
            let mut events = Vec::new();
            if initial {
                events.push(Event::Ready { session_id:conversation.into(), model:title.model(), models:Vec::new(),
                    capabilities:Capabilities { send:true, stop:true, ..Default::default() } });
            }
            events.extend(title.events());
            let mut updated_turn = turn.clone();
            if initial || previous.as_ref().is_some_and(|old|old.transcript_revision != title.transcript_revision || old.agent_state != title.agent_state) {
                let page = transcript.page(conversation,None,60).await?;
                // 回调在读取期间可能切换会话、状态或存档，使用最新一轮身份重新读取。
                if binding.borrow().title != title { continue; }
                let (items, latest) = page.project(conversation);
                updated_turn = latest;
                events.push(Event::Items { items });
                events.push(Event::Metadata { value:json!({"history":{"hasMore":page.has_more}}) });
            }
            let next = match title.agent_state.as_str() {
                "idle" if !updated_turn.id.is_empty() && stopped == updated_turn.id => "interrupted",
                "idle" => "idle",
                "error" => "failed",
                "blocked" | "waiting" | "waiting_for_user" | "waiting_for_permission" => "waiting",
                _ if current.blocked => "waiting",
                _ => "running",
            };
            let active = matches!(next,"running" | "waiting");
            let was_active = matches!(state.as_str(),"running" | "waiting");
            let new_turn = updated_turn.id != turn.id;
            let awaiting = if new_turn || !active { false } else { awaiting_turn || !was_active && !initial };
            let current_turn = if awaiting { String::new() } else { updated_turn.id.clone() };
            let completed = if active { None } else if was_active { Some(super::presentation::now_ms()) }
                else if new_turn { updated_turn.last_at } else { completed_at.or(updated_turn.last_at) };
            if !current_turn.is_empty() {
                let status = if next == "idle" { "completed" } else { next };
                events.push(Event::Turn { value:json!({"id":current_turn,"agentId":"","state":status,
                    "startedAtMs":updated_turn.started_at,"completedAtMs":completed}) });
                if new_turn && !active && (was_active || initial && current.seen_working
                    && hub.snapshot(runtime,false).is_ok_and(|session|session.session_id!=conversation)) {
                    events.push(Event::State { state:"running".into(), turn_id:current_turn.clone() });
                }
            }
            events.push(Event::State { state:next.into(), turn_id:current_turn });
            {
                let latest = binding.borrow();
                if latest.title != title || latest.blocked != current.blocked || !hub.is_alive(runtime) { continue; }
                hub.apply(runtime,conversation,events)?;
            }
            if initial { hub.set_history(runtime,Some(Source::AgyTranscript(transcript.clone()))); }
            turn = updated_turn;
            awaiting_turn = awaiting;
            blocked = current.blocked;
            completed_at = completed;
            state = next.into();
            previous = Some(title.clone());
        }
        for command in hub.commands(runtime) {
            let latest = binding.borrow();
            if hub.claim(runtime,&command).is_err() { continue; }
            let result = if latest.title.conversation_id != conversation || !hub.is_alive(runtime) {
                Err("原生会话状态已变化，请重试".into())
            } else { match &command.action {
                Action::SendText { text } if latest.title.agent_state == "idle" && !latest.blocked => send_text(app,hub,&command,text),
                Action::StopTurn { turn_id } if latest.title.transcript_revision == title.transcript_revision && latest.title.agent_state != "idle"
                    && turn_id == &turn.id && matches!(state.as_str(),"running" | "waiting") && stopped != *turn_id => {
                    let result = hub.snapshot(runtime,false).and_then(|session|
                        app.state::<crate::AppState>().ptys.interrupt_agy(session.tab_id,session.generation));
                    if result.is_ok() { stopped = turn_id.clone(); }
                    result
                }
                _ => Err("当前 Antigravity 会话不支持此操作".into()),
            }};
            let _ = hub.apply(runtime,conversation,vec![Event::Result { id:command.id, ok:result.is_ok(), message:result.err() }]);
        }
        tokio::select! { _ = changed => {}, result = binding.changed() => { if result.is_err() { return Ok(()); } } }
    }
}

async fn connected(app: &AppHandle, hub: &SharedHub, runtime: &str, client: &Arc<Client>, binding: &mut watch::Receiver<Binding>, mut title: TitleStatus, seen_working: bool) -> Result<(), String> {
    let conversation = title.conversation_id.clone();
    let meta = client.metadata(&conversation).await?;
    let total = meta["numSteps"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32;
    let start = total.saturating_sub(60);
    // 指定原生分页上界后，只会推送范围内的轨迹增量。预留有限的后续步骤，并在收到新增事件时移动范围。
    let mut end = total.saturating_add(LIVE_STEPS_AHEAD).min(i32::MAX as u32);
    let mut stream = client.stream(&conversation, start, end).await?;
    let first = tokio::time::timeout(Duration::from_secs(8), stream.next()).await.map_err(|_| "Antigravity 初始状态超时")??;
    let mut projection = Projection::default();
    let mut initial = vec![Event::Ready { session_id:conversation.clone(), model:title.model(), models:Vec::new(),
        capabilities:Capabilities { send:true, stop:true, approvals:true, ..Default::default() } }];
    initial.extend(title.events());
    initial.push(Event::Metadata { value:json!({"history":{"hasMore":start > 0}}) });
    let events = projection.apply(&conversation, &first["update"])?;
    if seen_working && ["idle","failed","interrupted"].contains(&projection.state()) && !projection.turn().is_empty()
        && hub.snapshot(runtime,false).is_ok_and(|session|session.session_id!=conversation) {
        initial.push(Event::State { state:"running".into(), turn_id:projection.turn().into() });
    }
    initial.extend(events);
    {
        let current = binding.borrow();
        if current.title.conversation_id != conversation || !hub.is_alive(runtime) { return Ok(()); }
        hub.apply(runtime, &conversation, initial)?;
    }
    hub.set_agy_history(runtime, Some(client.clone()));
    loop {
        let changed = hub.changed.notified();
        tokio::pin!(changed); changed.as_mut().enable();
        if !hub.is_alive(runtime) { return Ok(()); }
        let updated = binding.borrow_and_update().title.clone();
        if updated.conversation_id != conversation { return Ok(()); }
        if updated != title { title = updated; hub.apply(runtime, &conversation, title.events())?; }
        for command in hub.commands(runtime) {
            if binding.borrow().title.conversation_id != conversation { return Ok(()); }
            if hub.claim(runtime, &command).is_err() { continue; }
            let result = execute(app, hub, client, &projection, &command).await;
            let _ = hub.apply(runtime, &conversation, vec![Event::Result { id:command.id, ok:result.is_ok(), message:result.err() }]);
        }
        tokio::select! {
            _ = changed => {},
            result = binding.changed() => { if result.is_err() { return Ok(()); } },
            value = stream.next() => {
                let value = value?;
                let update = &value["update"];
                {
                    let current = binding.borrow();
                    if current.title.conversation_id != conversation { return Ok(()); }
                    let events = projection.apply(&conversation, update)?;
                    if !events.is_empty() { hub.apply(runtime, &conversation, events)?; }
                }
                if let Some(total) = update.pointer("/mainTrajectoryUpdate/stepsUpdate/totalLength").and_then(Value::as_u64)
                    .and_then(|length|u32::try_from(length).ok()).filter(|length|*length >= end && end < i32::MAX as u32) {
                    end = total.saturating_add(LIVE_STEPS_AHEAD).min(i32::MAX as u32);
                    client.call("RequestAgentStatePageUpdate", json!({"conversationId":conversation,"subscriberId":stream.subscriber,
                        "stepPageBounds":{"startIndex":total.saturating_sub(60),"endIndexExclusive":end}})).await?;
                }
            }
        }
    }
}

async fn execute(app: &AppHandle, hub: &SharedHub, client: &Client, projection: &Projection, command: &Command) -> Result<(), String> {
    let session = hub.snapshot(&command.runtime_id, false)?;
    match &command.action {
        Action::SendText { text } => {
            if !["idle", "failed", "interrupted"].contains(&projection.state()) { return Err("Antigravity 正在处理当前回合".into()); }
            // 通过原生输入流程采用最新模型、权限和用户自定义设置。
            send_text(app,hub,command,text)
        }
        Action::StopTurn { turn_id } if turn_id == &session.turn_id && ["running", "waiting"].contains(&projection.state()) => {
            client.call("CancelCascadeInvocation", json!({"cascadeId":command.session_id})).await.map(|_| ())
        }
        Action::RespondInteraction { request_id, response } => {
            let request = session.interactions.iter().find(|request| request.id == *request_id && ["approval","question"].contains(&request.kind.as_str()))
                .ok_or("Antigravity 交互请求已失效")?;
            let trajectory = request.data["trajectoryId"].as_str().ok_or("缺少轨迹身份")?;
            let index = request.data["stepIndex"].as_u64().and_then(|value|u32::try_from(value).ok()).ok_or("缺少轨迹位置")?;
            let fresh = client.call("GetCascadeTrajectorySteps", json!({"cascadeId":command.session_id,"stepOffset":index,
                "trajectoryVerbosity":"CLIENT_TRAJECTORY_VERBOSITY_PROD_UI"})).await?;
            let step = fresh["steps"].as_array().and_then(|steps|steps.first()).ok_or("权限请求已失效")?;
            if step["metadata"]["sourceTrajectoryStepInfo"]["trajectoryId"] != trajectory
                || antigravity_mapping::interaction(trajectory,index,step).is_none_or(|fresh|fresh.id != *request_id) {
                return Err("交互请求已处理或替换".into());
            }
            let native = antigravity_mapping::interaction_response(step, request, response)?;
            client.call("HandleCascadeUserInteraction", json!({"cascadeId":command.session_id,"interaction":native})).await.map(|_| ())
        }
        _ => Err("当前 Antigravity 会话不支持此操作".into()),
    }
}

fn send_text(app: &AppHandle, hub: &SharedHub, command: &Command, text: &str) -> Result<(), String> {
    let session = hub.snapshot(&command.runtime_id, false)?;
    let text = crate::agent_turn::plain_agent_text(text).ok_or("请输入不超过 8000 字节的纯文本")?;
    app.state::<crate::AppState>().ptys.submit_named_agent_text(session.tab_id, session.generation, "agy", &text, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> { values.iter().map(|value|(*value).into()).collect() }

    #[test]
    fn native_settings_and_prompt_arguments_are_preserved() {
        let original = args(&["-i", "--settings", "--model", "server", "--settings={\"modelProvider\":\"gemini\"}"]);
        let prepared = arguments_with_settings(&original, &json!({}), TITLE_COMMAND).unwrap();
        assert_eq!(&prepared[..4], &["-i", "--settings", "--model", "server"]);
        assert_eq!(prepared[4], "--no-server");
        let settings:Value=serde_json::from_str(prepared.last().unwrap()).unwrap();
        assert_eq!(settings["modelProvider"],"gemini");
        assert_eq!(settings["title"]["command"],TITLE_COMMAND);
        let resume = arguments_with_settings(&args(&["--no-server", "-r", "native"]), &json!({"sharedServer":"auto-start"}), TITLE_COMMAND).unwrap();
        assert_eq!(resume.iter().filter(|arg|*arg=="--no-server").count(), 1);
    }

    #[test]
    fn unverified_modes_continue_through_native_cli() {
        for command in [&["acp"][..], &["--server"], &["--remote-agent"], &["-p","text"], &["--model","m","server","start"], &["--settings"]] {
            assert!(!interactive(&args(command)));
        }
        for global in [json!({"agentViewOnStart":true}),json!({"sharedServer":"attach"}),json!({"title":{"command":"echo custom"}})] {
            assert!(arguments_with_settings(&[], &global, TITLE_COMMAND).is_err());
        }
        assert!(arguments_with_settings(&args(&["--settings","settings.json"]), &json!({}), TITLE_COMMAND).is_err());
    }
}
