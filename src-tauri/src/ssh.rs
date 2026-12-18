use base64::Engine;
use russh::{
    client::{self, AuthResult, KeyboardInteractiveAuthResponse, Prompt as KeyboardPrompt},
    keys::{self, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate},
    ChannelMsg, MethodKind,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    net::{Ipv6Addr, Shutdown},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tauri::{ipc::Channel, Manager, WebviewWindow};
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::timeout,
};

const NETWORK_TIMEOUT: Duration = Duration::from_secs(20);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(180);

mod automation;
mod mfa;
pub(crate) mod profiles;
pub(crate) mod settings;
#[cfg(test)]
mod tests;
mod totp;

#[cfg(debug_assertions)]
pub(crate) async fn debug_connect(app: &tauri::AppHandle, tab: u32, port: u16, fingerprint: &str) -> Result<(), String> {
    use tauri::Emitter;
    let hosts = crate::app_dirs::directory(app,"data")?.join("ssh-fixture-hosts.json");
    let values = BTreeMap::from([(format!("[127.0.0.1]:{port}"), fingerprint.to_string())]);
    crate::storage::write(&hosts,&serde_json::to_vec(&values).map_err(|error|error.to_string())?,false)?;
    let callback_app = app.clone();
    let on_event = Channel::new(move |body| {
        let value: serde_json::Value = body.deserialize()?;
        match value["type"].as_str() {
            Some("prompt") => {
                let answers = if value["prompt"]["type"] == "password" { vec!["sterm-fixture".into()] } else { vec![] };
                let _ = callback_app.state::<State>().respond(tab,2,value["request"].as_str().unwrap_or_default(),answers,false);
            }
            Some("output") => {
                let _ = callback_app.emit("pty-output",serde_json::json!({"id":tab,"generation":2,"data":value["data"]}));
                if let Some(encoded) = value["data"].as_str() {
                    if let Ok(data) = base64::engine::general_purpose::STANDARD.decode(encoded) {
                        let text = String::from_utf8_lossy(&data);
                        if text.contains("\x1b]7501;?") { let _ = callback_app.state::<State>().write(tab,2,"\x1b]7501;?\x1b\\"); }
                        if text.contains("\x1b[6n") { let _ = callback_app.state::<State>().write(tab,2,"\x1b[1;1R"); }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    });
    app.state::<State>().connect_managed(tab,2,Options{host:"127.0.0.1".into(),port,username:"probe".into(),identity_file:None},
        Size{cols:130,rows:38},SessionFiles{hosts,profile:None,auto_otp:false},on_event,Some(app.clone()))?;
    for _ in 0..300 {
        if app.state::<State>().0.lock().unwrap().get(&tab).is_some_and(|entry|entry.ready.load(Ordering::Relaxed)) { return Ok(()); }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("SSH 隔离连接超时".into())
}

#[cfg(debug_assertions)]
pub(crate) fn debug_close(app: &tauri::AppHandle, tab: u32) { app.state::<State>().close(tab,2); }

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    host: String,
    port: u16,
    username: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity_file: Option<PathBuf>,
}

impl Options {
    fn same_account(&self, other: &Self) -> bool {
        self.host == other.host && self.port == other.port && self.username == other.username
    }

    fn validated(mut self) -> Result<Self, String> {
        let host = self.host.trim();
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        if host.is_empty()
            || host.len() > 253
            || host
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace() || "/\\@[]?#".contains(ch))
            || (host.contains(':') && host.parse::<Ipv6Addr>().is_err())
            || self.port == 0
        {
            return Err("请输入有效的主机地址和端口".into());
        }
        self.host = host.to_ascii_lowercase();
        self.username = self.username.trim().to_owned();
        if self.username.is_empty() || self.username.chars().any(char::is_control) {
            return Err("请输入有效的 SSH 用户名".into());
        }
        if self
            .identity_file
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err("私钥路径必须是本机的绝对路径".into());
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Deserialize)]
pub struct Size {
    cols: u16,
    rows: u16,
}

impl Size {
    fn validate(self) -> Result<Self, String> {
        if !(1..=32767).contains(&self.cols) || !(1..=32767).contains(&self.rows) {
            return Err("无效的 SSH 终端尺寸".into());
        }
        Ok(self)
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    Prompt { request: String, prompt: Prompt },
    Connected,
    Output { data: String },
    Closed { error: Option<String> },
    Notice { message: String },
    Progress { message: String },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Prompt {
    HostKey {
        algorithm: String,
        fingerprint: String,
        #[serde(
            rename = "previousFingerprint",
            skip_serializing_if = "Option::is_none"
        )]
        previous_fingerprint: Option<String>,
    },
    Credentials {
        title: String,
        instructions: String,
        fields: Vec<Field>,
    },
    Password {
        #[serde(rename = "canRemember")]
        can_remember: bool,
        instructions: String,
    },
    Choice {
        instructions: String,
        choices: Vec<mfa::Choice>,
    },
    Otp {
        instructions: String,
        #[serde(rename = "canImport")]
        can_import: bool,
        #[serde(rename = "hasTotp")]
        has_totp: bool,
    },
}

#[derive(Serialize)]
pub struct Field {
    label: String,
    echo: bool,
}

struct PendingPrompt {
    request: String,
    count: usize,
    can_remember: bool,
    choices: Vec<String>,
    totp: Option<Arc<Mutex<profiles::TotpAccess>>>,
    reply: oneshot::Sender<PromptReply>,
}

struct PromptReply {
    answers: Vec<String>,
    remember: bool,
}

struct Prompts {
    events: Channel<Event>,
    pending: Mutex<Option<PendingPrompt>>,
    cancelled: AtomicBool,
    host_prompted: tokio::sync::Notify,
}

impl Prompts {
    fn new(events: Channel<Event>) -> Self {
        Self {
            events,
            pending: Mutex::new(None),
            cancelled: AtomicBool::new(false),
            host_prompted: tokio::sync::Notify::new(),
        }
    }

    async fn ask(&self, prompt: Prompt) -> Result<PromptReply, String> {
        self.ask_with_totp(prompt, None).await
    }

    async fn ask_with_totp(
        &self,
        prompt: Prompt,
        totp: Option<Arc<Mutex<profiles::TotpAccess>>>,
    ) -> Result<PromptReply, String> {
        let request = uuid::Uuid::new_v4().to_string();
        let (count, can_remember) = match &prompt {
            Prompt::HostKey { .. } => (0, false),
            Prompt::Credentials { fields, .. } => (fields.len(), false),
            Prompt::Password { can_remember, .. } => (1, *can_remember),
            Prompt::Choice { .. } | Prompt::Otp { .. } => (1, false),
        };
        let (reply, response) = oneshot::channel();
        let choices = match &prompt {
            Prompt::Choice { choices, .. } => {
                choices.iter().map(|choice| choice.value.clone()).collect()
            }
            _ => Vec::new(),
        };
        {
            let mut pending = self.pending.lock().unwrap();
            if self.cancelled.load(Ordering::Relaxed) {
                return Err("SSH 登录已取消".into());
            }
            *pending = Some(PendingPrompt {
                request: request.clone(),
                count,
                can_remember,
                choices,
                totp,
                reply,
            });
        }
        self.send(Event::Prompt { request, prompt })?;
        timeout(LOGIN_TIMEOUT, response)
            .await
            .map_err(|_| "SSH 登录等待超时")?
            .map_err(|_| "SSH 登录已取消".into())
    }

    fn respond(&self, request: &str, answers: Vec<String>, remember: bool) -> Result<(), String> {
        let mut pending = self.pending.lock().unwrap();
        let prompt = pending
            .as_ref()
            .filter(|prompt| prompt.request == request)
            .ok_or("SSH 登录提示已失效")?;
        if prompt.count != answers.len() {
            return Err("SSH 登录应答数量与提示不符".into());
        }
        if !prompt.choices.is_empty() && !prompt.choices.contains(&answers[0]) {
            return Err("请选择服务器提供的认证方式".into());
        }
        if remember && !prompt.can_remember {
            return Err("这次 SSH 认证不支持记住密码".into());
        }
        pending
            .take()
            .unwrap()
            .reply
            .send(PromptReply { answers, remember })
            .map_err(|_| "SSH 登录提示已失效".into())
    }

    fn cancel(&self) {
        let mut pending = self.pending.lock().unwrap();
        self.cancelled.store(true, Ordering::Relaxed);
        pending.take();
    }

    fn totp_access(&self, request: &str) -> Result<Arc<Mutex<profiles::TotpAccess>>, String> {
        self.pending
            .lock()
            .unwrap()
            .as_ref()
            .filter(|prompt| prompt.request == request)
            .and_then(|prompt| prompt.totp.clone())
            .ok_or_else(|| "当前 SSH 登录步骤不支持 TOTP，或提示已失效".into())
    }

    fn totp_code(&self, request: &str, source: Option<&str>) -> Result<Option<totp::Code>, String> {
        let access = self.totp_access(request)?;
        let mut access = access.lock().unwrap();
        self.totp_access(request)?;
        match source {
            Some(source) => access.remember(source).map(Some),
            None => access.code(),
        }
    }

    fn send(&self, event: Event) -> Result<(), String> {
        self.events.send(event).map_err(|_| "SSH 标签已关闭".into())
    }

    async fn secret(&self, title: &str, label: &str) -> Result<String, String> {
        let mut reply = self
            .ask(Prompt::Credentials {
                title: title.into(),
                instructions: String::new(),
                fields: vec![Field {
                    label: label.into(),
                    echo: false,
                }],
            })
            .await?;
        Ok(reply.answers.remove(0))
    }
}

enum TerminalAction {
    Input(String),
    Resize(Size),
}

struct Connection {
    generation: u32,
    prompts: Arc<Prompts>,
    ready: Arc<AtomicBool>,
    actions: mpsc::Sender<TerminalAction>,
    stop: oneshot::Sender<()>,
    agent: Mutex<crate::agent_turn::AgentTurn>,
}

impl Connection {
    fn cancel(self) {
        let _ = self.stop.send(());
        self.prompts.cancel();
    }
}

#[derive(Default)]
pub struct State(Arc<Mutex<HashMap<u32, Connection>>>);

impl State {
    pub fn has_generation(&self, id: u32, generation: u32) -> bool {
        self.0.lock().unwrap().get(&id).is_some_and(|entry| entry.generation == generation)
    }

    pub fn write(&self, id: u32, generation: u32, data: &str) -> Result<(), String> {
        self.send(id, generation, TerminalAction::Input(data.into()))
    }

    pub fn report_agent_event(&self, id: u32, generation: u32, agent: &str, event: crate::agent_turn::AgentEvent) -> bool {
        self.0.lock().unwrap().get(&id).filter(|entry|entry.generation == generation)
            .is_some_and(|entry|entry.agent.lock().unwrap().report(agent, event))
    }

    #[cfg(test)]
    fn connect(
        &self, id: u32, generation: u32, options: Options, size: Size,
        files: SessionFiles, on_event: Channel<Event>,
    ) -> Result<(), String> {
        self.connect_managed(id, generation, options, size, files, on_event, None)
    }

    fn connect_managed(
        &self,
        id: u32,
        generation: u32,
        options: Options,
        size: Size,
        files: SessionFiles,
        on_event: Channel<Event>,
        app: Option<tauri::AppHandle>,
    ) -> Result<(), String> {
        let options = options.validated()?;
        let size = size.validate()?;
        let prompts = Arc::new(Prompts::new(on_event));
        let ready = Arc::new(AtomicBool::new(false));
        let (actions, input) = mpsc::channel(128);
        let (stop, cancelled) = oneshot::channel();
        {
            let mut connections = self.0.lock().unwrap();
            if connections.contains_key(&id) {
                return Err("此标签已在连接 SSH".into());
            }
            connections.insert(
                id,
                Connection {
                    generation,
                    prompts: prompts.clone(),
                    ready: ready.clone(),
                    actions,
                    stop,
                    agent: Default::default(),
                },
            );
        }

        let connections = self.0.clone();
        if let Some(app) = &app {
            app.state::<crate::feishu::State>().replaced(id, generation);
            app.state::<crate::feishu::State>().opened(id, generation);
        }
        tauri::async_runtime::spawn(async move {
            let error = tokio::select! {
                biased;
                _ = cancelled => None,
                result = run_session(options, size, files, prompts.clone(), &ready, input) => result.err(),
            };
            {
                let mut connections = connections.lock().unwrap();
                if connections
                    .get(&id)
                    .is_some_and(|entry| entry.generation == generation)
                {
                    connections.remove(&id);
                }
            }
            prompts.cancel();
            if let Some(app) = &app {
                if let Some(hub) = app.state::<crate::remote::RemoteState>().current() { hub.unshare(id, generation); }
                app.state::<crate::feishu::State>().closed(id, generation);
                app.state::<crate::agent_runtime::State>().retire(id, generation);
            }
            let _ = prompts.send(Event::Closed { error });
        });
        Ok(())
    }

    fn prompts(&self, id: u32, generation: u32) -> Result<Arc<Prompts>, String> {
        self.0
            .lock()
            .unwrap()
            .get(&id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| entry.prompts.clone())
            .ok_or_else(|| "SSH 登录提示已失效".into())
    }

    fn respond(
        &self,
        id: u32,
        generation: u32,
        request: &str,
        answers: Vec<String>,
        remember: bool,
    ) -> Result<(), String> {
        self.prompts(id, generation)?
            .respond(request, answers, remember)
    }

    fn close(&self, id: u32, generation: u32) {
        let connection = {
            let mut connections = self.0.lock().unwrap();
            if connections
                .get(&id)
                .is_some_and(|entry| entry.generation == generation)
            {
                connections.remove(&id)
            } else {
                None
            }
        };
        if let Some(connection) = connection {
            connection.cancel();
        }
    }

    pub fn close_all(&self) {
        let connections = std::mem::take(&mut *self.0.lock().unwrap());
        for connection in connections.into_values() {
            connection.cancel();
        }
    }

    fn send(&self, id: u32, generation: u32, action: TerminalAction) -> Result<(), String> {
        let actions = self
            .0
            .lock()
            .unwrap()
            .get(&id)
            .filter(|entry| entry.generation == generation && entry.ready.load(Ordering::Relaxed))
            .ok_or("SSH 终端尚未连接或已断开")?
            .actions
            .clone();
        actions.try_send(action).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => "SSH 终端输入队列已满".into(),
            mpsc::error::TrySendError::Closed(_) => "SSH 终端已断开".into(),
        })
    }
}

fn check_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("请在 sTerm 主窗口使用 SSH".into())
    }
}

#[tauri::command]
pub fn ssh_validate_options(window: WebviewWindow, options: Options) -> Result<Options, String> {
    check_window(&window)?;
    options.validated()
}

#[tauri::command]
pub fn ssh_connect(
    window: WebviewWindow,
    state: tauri::State<'_, State>,
    id: u32,
    generation: u32,
    options: Options,
    profile_id: Option<String>,
    size: Size,
    on_event: Channel<Event>,
) -> Result<(), String> {
    check_window(&window)?;
    let hosts = crate::app_dirs::directory(window.app_handle(), "data")?.join("ssh-host-keys.json");
    let profile = profile_id
        .map(|id| profiles::ProfileStore::for_window(&window, id))
        .transpose()?;
    let auto_otp = match settings::load(&settings::path(&window)?) {
        Ok(settings) => settings.auto_otp,
        Err(_) => {
            on_event.send(Event::Notice {
                message: "无法读取 SSH 自动化设置，本次连接使用手动 OTP 验证。".into(),
            }).map_err(|_| "SSH 标签已关闭")?;
            false
        }
    };
    state.connect_managed(
        id,
        generation,
        options,
        size,
        SessionFiles { hosts, profile, auto_otp },
        on_event,
        Some(window.app_handle().clone()),
    )
}

#[tauri::command]
pub fn ssh_respond(
    window: WebviewWindow,
    state: tauri::State<'_, State>,
    id: u32,
    generation: u32,
    request: String,
    answers: Vec<String>,
    remember: Option<bool>,
) -> Result<(), String> {
    check_window(&window)?;
    state.respond(id, generation, &request, answers, remember.unwrap_or(false))
}

#[tauri::command]
pub async fn ssh_totp_code(
    window: WebviewWindow,
    state: tauri::State<'_, State>,
    id: u32,
    generation: u32,
    request: String,
    source: Option<String>,
) -> Result<Option<totp::Code>, String> {
    check_window(&window)?;
    let prompts = state.prompts(id, generation)?;
    tauri::async_runtime::spawn_blocking(move || prompts.totp_code(&request, source.as_deref()))
        .await
        .map_err(|_| "无法处理 TOTP 请求")?
}

#[tauri::command]
pub fn ssh_write(
    window: WebviewWindow,
    state: tauri::State<'_, State>,
    id: u32,
    generation: u32,
    data: String,
    protocol_reply: Option<bool>,
) -> Result<(), String> {
    check_window(&window)?;
    if protocol_reply != Some(true) {
        if let Some(hub) = window.state::<crate::remote::RemoteState>().current() {
            return hub.with_unclaimed_input(id, generation, || state.write(id, generation, &data));
        }
    }
    state.write(id, generation, &data)
}

#[tauri::command]
pub fn ssh_resize(
    window: WebviewWindow,
    state: tauri::State<'_, State>,
    id: u32,
    generation: u32,
    size: Size,
) -> Result<(), String> {
    check_window(&window)?;
    state.send(id, generation, TerminalAction::Resize(size.validate()?))
}

#[tauri::command]
pub fn ssh_close(
    window: WebviewWindow,
    state: tauri::State<'_, State>,
    id: u32,
    generation: u32,
) -> Result<(), String> {
    check_window(&window)?;
    state.close(id, generation);
    Ok(())
}

type HostKeys = BTreeMap<String, String>;

struct SessionFiles {
    hosts: PathBuf,
    profile: Option<profiles::ProfileStore>,
    auto_otp: bool,
}

struct HostVerifier {
    host: String,
    hosts: PathBuf,
    prompts: Arc<Prompts>,
    verified_fingerprint: Arc<Mutex<Option<String>>>,
}

impl HostVerifier {
    async fn verify(&self, algorithm: String, fingerprint: &str) -> Result<(), String> {
        let hosts: HostKeys = crate::storage::read_json(&self.hosts)?.unwrap_or_default();
        let previous_fingerprint = hosts.get(&self.host).cloned();
        if previous_fingerprint.as_deref() == Some(fingerprint) {
            return Ok(());
        }
        self.prompts.host_prompted.notify_one();
        self.prompts
            .ask(Prompt::HostKey {
                algorithm,
                fingerprint: fingerprint.to_owned(),
                previous_fingerprint: previous_fingerprint.clone(),
            })
            .await?;

        // 确认期间其他连接也可能更新指纹。持锁核对用户当时看到的记录。
        let _lock = crate::storage::lock(&self.hosts)?;
        let mut hosts: HostKeys = crate::storage::read_json(&self.hosts)?.unwrap_or_default();
        let current = hosts.get(&self.host);
        if current.map(String::as_str) == Some(fingerprint) {
            return Ok(());
        }
        if current != previous_fingerprint.as_ref() {
            return Err("SSH 主机指纹记录已被其他连接更新，请重新连接并核对".into());
        }
        hosts.insert(self.host.clone(), fingerprint.to_owned());
        let bytes = serde_json::to_vec_pretty(&hosts).map_err(|err| err.to_string())?;
        crate::storage::write(&self.hosts, &bytes, false)
    }
}

#[derive(Debug)]
struct SessionError(String);

impl From<russh::Error> for SessionError {
    fn from(error: russh::Error) -> Self {
        Self(error.to_string())
    }
}

impl client::Handler for HostVerifier {
    type Error = SessionError;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, SessionError> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_key else {
            return Err(SessionError("验证版只接受服务器主机公钥".into()));
        };
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        self.verify(key.algorithm().to_string(), &fingerprint)
            .await
            .map_err(SessionError)?;
        *self.verified_fingerprint.lock().unwrap() = Some(fingerprint);
        Ok(true)
    }
}

async fn network<T, E: std::fmt::Display>(
    stage: &str,
    request: impl Future<Output = Result<T, E>>,
) -> Result<T, String> {
    timeout(NETWORK_TIMEOUT, request)
        .await
        .map_err(|_| format!("{stage}超时"))?
        .map_err(|error| format!("{stage}失败：{error}"))
}

async fn load_key(path: &Path, prompts: &Prompts) -> Result<PrivateKey, String> {
    let path_to_read = path.to_owned();
    let result =
        tauri::async_runtime::spawn_blocking(move || keys::load_secret_key(path_to_read, None))
            .await
            .map_err(|error| error.to_string())?;
    if !matches!(result, Err(keys::Error::KeyIsEncrypted)) {
        return result.map_err(|error| format!("读取 SSH 私钥失败：{error}"));
    }

    let passphrase = prompts.secret("SSH 私钥已加密", "私钥口令").await?;
    let path = path.to_owned();
    tauri::async_runtime::spawn_blocking(move || keys::load_secret_key(path, Some(&passphrase)))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("解锁 SSH 私钥失败：{error}"))
}

async fn keyboard_interactive(
    client: &mut client::Handle<HostVerifier>,
    options: &Options,
    prompts: &Prompts,
    profile: Option<&(profiles::ProfileStore, String)>,
    auto_otp: &mut automation::AutoOtp,
) -> Result<AuthResult, String> {
    let mut reply = network(
        "SSH 交互认证",
        client.authenticate_keyboard_interactive_start(&options.username, None),
    )
    .await?;
    let mut otp_selected = false;
    loop {
        match reply {
            KeyboardInteractiveAuthResponse::Success => return Ok(AuthResult::Success),
            KeyboardInteractiveAuthResponse::Failure {
                remaining_methods,
                partial_success,
            } => {
                if !partial_success && matches!(auto_otp, automation::AutoOtp::Selected | automation::AutoOtp::Submitted) {
                    auto_otp.stop(prompts, "OTP 自动验证未通过，已停止自动化；请手动完成验证。")?;
                    if remaining_methods.contains(&MethodKind::KeyboardInteractive) {
                        // 服务端允许再试时只重开一次手动认证，不重发自动验证码。
                        otp_selected = false;
                        reply = network(
                            "SSH 交互认证",
                            client.authenticate_keyboard_interactive_start(&options.username, None),
                        ).await?;
                        continue;
                    }
                }
                return Ok(AuthResult::Failure {
                    remaining_methods,
                    partial_success,
                });
            }
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts: fields,
            } => {
                let answers = if fields.is_empty() && name.is_empty() && instructions.is_empty() {
                    Vec::new()
                } else {
                    interactive_answers(
                        prompts,
                        options,
                        profile,
                        &mut otp_selected,
                        auto_otp,
                        name,
                        instructions,
                        fields,
                    )
                    .await?
                };
                if prompts.cancelled.load(Ordering::Relaxed) {
                    return Err("SSH 登录已取消".into());
                }
                reply = network(
                    "SSH 交互认证",
                    client.authenticate_keyboard_interactive_respond(answers),
                )
                .await?;
            }
        }
    }
}

async fn interactive_answers(
    prompts: &Prompts,
    options: &Options,
    profile: Option<&(profiles::ProfileStore, String)>,
    otp_selected: &mut bool,
    auto_otp: &mut automation::AutoOtp,
    title: String,
    instructions: String,
    fields: Vec<KeyboardPrompt>,
) -> Result<Vec<String>, String> {
    use automation::AutoOtp;
    if *auto_otp == AutoOtp::Submitted {
        auto_otp.stop(prompts, "服务器再次请求验证，已停止 OTP 自动化；请手动处理。")?;
    }
    let previous_otp = std::mem::take(otp_selected);
    if let [field] = fields.as_slice() {
        if let Some(choices) = mfa::choices(&title, &instructions, &field.prompt) {
            // 保留服务器给出的提交值，并仅为本轮选中的 OTP 启用 TOTP。
            let otp = {
                let mut matches = choices.iter().filter(|choice| choice.label.eq_ignore_ascii_case("OTP"));
                let first = matches.next();
                first.filter(|_| matches.next().is_none()).map(|choice| choice.value.clone())
            };
            if *auto_otp == AutoOtp::Ready {
                if let Some(value) = &otp {
                    if matches!(automation::saved_code(profile, options).await, Ok(Some(_))) {
                        prompts.send(Event::Progress { message: "已选择 OTP，正在自动验证…".into() })?;
                        *auto_otp = AutoOtp::Selected;
                        *otp_selected = true;
                        return Ok(vec![value.clone()]);
                    }
                    auto_otp.stop(prompts, "当前连接没有可用的已绑定 TOTP，请手动选择验证方式。")?;
                } else {
                    auto_otp.stop(prompts, "无法确定唯一的 OTP 选项，请手动选择验证方式。")?;
                }
            } else if *auto_otp == AutoOtp::Selected {
                auto_otp.stop(prompts, "服务器再次要求选择验证方式，已停止 OTP 自动化；请手动处理。")?;
            }
            let answers = prompts
                .ask(Prompt::Choice {
                    instructions,
                    choices,
                })
                .await?
                .answers;
            *otp_selected = otp.is_some_and(|value| answers.first() == Some(&value));
            return Ok(answers);
        }
        if mfa::is_otp(&title, &instructions, &field.prompt) {
            *otp_selected = previous_otp;
            if *auto_otp == AutoOtp::Selected && previous_otp {
                prompts.send(Event::Progress { message: "正在生成并提交 OTP 验证码…".into() })?;
                match automation::fresh_code(profile, options).await {
                    Ok(Some(code)) => {
                        if prompts.cancelled.load(Ordering::Relaxed) {
                            return Err("SSH 登录已取消".into());
                        }
                        *auto_otp = AutoOtp::Submitted;
                        return Ok(vec![code.value]);
                    }
                    _ => auto_otp.stop(prompts, "无法取得有效的 TOTP 验证码，请手动完成验证。")?,
                }
            } else {
                auto_otp.stop(prompts, "无法确认 OTP 验证方式，请手动完成验证。")?;
            }
            let mut access = None;
            let mut has_totp = false;
            if let Some((store, fingerprint)) = profile.filter(|_| previous_otp).cloned() {
                let options = options.clone();
                match tauri::async_runtime::spawn_blocking(move || store.totp(options, fingerprint))
                    .await
                {
                    Ok(Ok(Some(credential))) => {
                        has_totp = credential.has_totp();
                        access = Some(Arc::new(Mutex::new(credential)));
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        let _ = prompts.send(Event::Notice {
                            message: "无法读取 TOTP 配置，请手动输入验证码。".into(),
                        });
                    }
                }
            }
            let reply = prompts
                .ask_with_totp(
                    Prompt::Otp {
                        instructions,
                        can_import: access.is_some(),
                        has_totp,
                    },
                    access,
                )
                .await?;
            return Ok(reply.answers);
        }
    }
    auto_otp.stop(prompts, "当前验证步骤不支持 OTP 自动化，请手动完成验证。")?;
    let reply = prompts
        .ask(Prompt::Credentials {
            title: if title.is_empty() {
                "SSH 交互认证".into()
            } else {
                title
            },
            instructions,
            fields: fields
                .into_iter()
                .map(|field| Field {
                    label: field.prompt,
                    echo: field.echo,
                })
                .collect(),
        })
        .await?;
    Ok(reply.answers)
}

async fn authenticate(
    client: &mut client::Handle<HostVerifier>,
    options: Options,
    prompts: &Prompts,
    profile: Option<(profiles::ProfileStore, String)>,
    auto_otp: bool,
) -> Result<(), String> {
    let mut auto_otp = automation::AutoOtp::new(auto_otp);
    let user = options.username.as_str();
    let mut result = network("查询 SSH 认证方式", client.authenticate_none(user)).await?;
    let mut attempted = Vec::new();
    let mut identity = options.identity_file.clone();
    let mut completed_factors = 0;
    let mut password_profile = profile.clone();
    while let AuthResult::Failure {
        remaining_methods,
        partial_success,
    } = result
    {
        if partial_success {
            completed_factors += 1;
            if completed_factors > 8 {
                return Err("SSH 服务端要求的认证阶段过多".into());
            }
            attempted.clear();
        }
        let method = [
            MethodKind::PublicKey,
            MethodKind::KeyboardInteractive,
            MethodKind::Password,
        ]
        .into_iter()
        .find(|method| {
            remaining_methods.contains(method)
                && !attempted.contains(method)
                && (*method != MethodKind::PublicKey || identity.is_some())
        });
        let Some(method) = method else {
            if remaining_methods.contains(&MethodKind::PublicKey)
                && !attempted.contains(&MethodKind::PublicKey)
            {
                return Err("认证仍需 SSH 私钥。请检查连接使用的私钥和服务端认证要求".into());
            }
            return Err("SSH 认证失败。请检查用户名、凭证和服务端认证要求".into());
        };
        attempted.push(method);
        result = match method {
            MethodKind::PublicKey => {
                let key = load_key(&identity.take().unwrap(), prompts).await?;
                let hash = if key.algorithm().is_rsa() {
                    network("选择 RSA 签名算法", client.best_supported_rsa_hash())
                        .await?
                        .flatten()
                        .or(Some(HashAlg::Sha256))
                } else {
                    None
                };
                let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
                network("SSH 公钥认证", client.authenticate_publickey(user, key)).await?
            }
            MethodKind::KeyboardInteractive => {
                keyboard_interactive(client, &options, prompts, profile.as_ref(), &mut auto_otp).await?
            }
            MethodKind::Password => {
                authenticate_password(client, &options, prompts, password_profile.take()).await?
            }
            _ => unreachable!(),
        };
    }
    Ok(())
}

async fn authenticate_password(
    client: &mut client::Handle<HostVerifier>,
    options: &Options,
    prompts: &Prompts,
    saved: Option<(profiles::ProfileStore, String)>,
) -> Result<AuthResult, String> {
    let user = options.username.as_str();
    let (access, password) = if let Some((store, fingerprint)) = saved {
        let options = options.clone();
        let outcome = tauri::async_runtime::spawn_blocking(move || {
            let access = store.password(options, fingerprint)?;
            let password = access.as_ref().and_then(profiles::PasswordAccess::load);
            Ok::<_, String>((access, password))
        })
        .await;
        match outcome {
            Ok(Ok(credentials)) => credentials,
            _ => {
                let _ = prompts.send(Event::Notice {
                    message: "无法读取已保存的 SSH 密码，请手动输入。".into(),
                });
                (None, None)
            }
        }
    } else {
        (None, None)
    };
    let mut instructions = String::new();
    if let Some(password) = password {
        let result = network("SSH 密码认证", client.authenticate_password(user, password)).await?;
        match result {
            AuthResult::Failure {
                ref remaining_methods,
                partial_success: false,
            } if remaining_methods.contains(&MethodKind::Password) => {
                instructions = "已保存的服务器密码未通过认证，请重新输入。".into();
            }
            AuthResult::Failure {
                ref remaining_methods,
                partial_success: false,
            } if remaining_methods.is_empty() => {
                return Err("已保存的服务器密码未通过认证，请从侧栏清除密码后重新连接。".into());
            }
            _ => return Ok(result),
        }
    }
    let mut reply = prompts
        .ask(Prompt::Password {
            can_remember: access.is_some(),
            instructions,
        })
        .await?;
    let password = reply.answers.remove(0);
    let to_save = reply.remember.then(|| password.clone());
    let result = network("SSH 密码认证", client.authenticate_password(user, password)).await?;
    if let (true, Some(access), Some(password)) = (password_accepted(&result), access, to_save) {
        let outcome = tauri::async_runtime::spawn_blocking(move || access.remember(password)).await;
        if !matches!(outcome, Ok(Ok(()))) {
            let _ = prompts.send(Event::Notice {
                message: "服务器密码已通过认证，保存失败。请重新连接后再试。".into(),
            });
        }
    }
    Ok(result)
}

fn password_accepted(result: &AuthResult) -> bool {
    matches!(
        result,
        AuthResult::Success
            | AuthResult::Failure {
                partial_success: true,
                ..
            }
    )
}

// russh 在初次握手期间已启动内部任务。取消或超时也要关闭正在握手的 TCP 连接。
struct SocketGuard(std::net::TcpStream);

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

fn output(prompts: &Prompts, data: &[u8]) -> Result<(), String> {
    prompts.send(Event::Output {
        data: base64::engine::general_purpose::STANDARD.encode(data),
    })
}

async fn await_channel_reply(
    channel: &mut russh::Channel<client::Msg>,
    prompts: &Prompts,
) -> Result<(), String> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) => return Err("服务器拒绝请求".into()),
            Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                output(prompts, &data)?
            }
            Some(ChannelMsg::Close | ChannelMsg::Eof) | None => return Err("SSH 通道已关闭".into()),
            _ => {}
        }
    }
}

async fn run_session(
    options: Options,
    size: Size,
    files: SessionFiles,
    prompts: Arc<Prompts>,
    ready: &AtomicBool,
    mut input: mpsc::Receiver<TerminalAction>,
) -> Result<(), String> {
    let stream = network(
        "连接 SSH 主机",
        TcpStream::connect((options.host.as_str(), options.port)),
    )
    .await?;
    stream
        .set_nodelay(true)
        .map_err(|error| error.to_string())?;
    let stream = stream.into_std().map_err(|error| error.to_string())?;
    let _socket = SocketGuard(stream.try_clone().map_err(|error| error.to_string())?);
    let stream = TcpStream::from_std(stream).map_err(|error| error.to_string())?;
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        ..Default::default()
    });
    let verified_fingerprint = Arc::new(Mutex::new(None));
    let verifier = HostVerifier {
        host: format!("[{}]:{}", options.host, options.port),
        hosts: files.hosts,
        prompts: prompts.clone(),
        verified_fingerprint: verified_fingerprint.clone(),
    };
    let mut handshake = std::pin::pin!(client::connect_stream(config, stream, verifier));
    let result = tokio::select! {
        result = &mut handshake => result,
        _ = prompts.host_prompted.notified() => {
            timeout(LOGIN_TIMEOUT + NETWORK_TIMEOUT, &mut handshake).await.map_err(|_| "SSH 握手超时")?
        }
        _ = tokio::time::sleep(NETWORK_TIMEOUT) => return Err("SSH 握手超时".into()),
    };
    let mut client = result.map_err(|error| format!("SSH 握手失败：{}", error.0))?;
    let fingerprint = verified_fingerprint.lock().unwrap().take();
    authenticate(
        &mut client,
        options,
        &prompts,
        files.profile.zip(fingerprint),
        files.auto_otp,
    )
    .await?;

    let mut channel = network("打开 SSH 通道", client.channel_open_session()).await?;
    network(
        "请求远端终端",
        channel.request_pty(
            true,
            "xterm-256color",
            size.cols.into(),
            size.rows.into(),
            0,
            0,
            &[],
        ),
    )
    .await?;
    network("请求远端终端", await_channel_reply(&mut channel, &prompts)).await?;
    network("启动远端 Shell", channel.request_shell(true)).await?;
    network(
        "启动远端 Shell",
        await_channel_reply(&mut channel, &prompts),
    )
    .await?;
    ready.store(true, Ordering::Relaxed);
    prompts.send(Event::Connected)?;

    let (mut receive, send) = channel.split();
    let input_loop = async {
        while let Some(action) = input.recv().await {
            match action {
                TerminalAction::Input(data) => {
                    network("发送 SSH 输入", send.data_bytes(data.into_bytes())).await?
                }
                TerminalAction::Resize(size) => {
                    network(
                        "同步 SSH 终端尺寸",
                        send.window_change(size.cols.into(), size.rows.into(), 0, 0),
                    )
                    .await?
                }
            }
        }
        Ok(())
    };
    let output_loop = async {
        let mut exit_status = 0;
        while let Some(message) = receive.wait().await {
            match message {
                ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                    output(&prompts, &data)?
                }
                ChannelMsg::ExitStatus {
                    exit_status: status,
                } => exit_status = status,
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        if exit_status == 0 {
            Ok(())
        } else {
            Err(format!("远端 Shell 退出码 {exit_status}"))
        }
    };
    tokio::select! { result = input_loop => result, result = output_loop => result }
}
