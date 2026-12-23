use crate::{
    agent, agy_native, http,
    process::{self, Backend, Group},
    text, Result, MAX_FRAME,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::{fd::{AsRawFd, FromRawFd, OwnedFd}, unix::{fs::PermissionsExt, process::CommandExt}},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

struct Context {
    program: String,
    environment: BTreeMap<String, String>,
    cwd: PathBuf,
    group: Group,
}
struct Launch {
    parent: u32,
    identity: String,
    child: Option<u32>,
    agy_directory: Option<PathBuf>,
}
struct Listener {
    closed: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub struct Transport {
    directory: PathBuf,
    token: String,
    address: String,
    output: SyncSender<Value>,
    stopped: AtomicBool,
    requests: AtomicUsize,
    operations: Mutex<()>,
    pending: Mutex<HashMap<String, SyncSender<Value>>>,
    sockets: Mutex<HashMap<String, TcpStream>>,
    listeners: Mutex<HashMap<String, Listener>>,
    contexts: Mutex<HashMap<String, Context>>,
    launches: Mutex<HashMap<String, Launch>>,
    backends: Mutex<HashMap<String, Backend>>,
}

fn random() -> Result<String> {
    let mut bytes = [0; 32];
    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| error.to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn valid_id(value: &str) -> Result<&str> {
    if value.is_empty()
        || value.len() > 100
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    {
        return Err("无效运行实例".into());
    }
    Ok(value)
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn agy_directory(environment: &BTreeMap<String, String>) -> Result<PathBuf> {
    let home=environment.get("HOME").map(PathBuf::from).filter(|path|path.is_absolute())
        .ok_or("无法确定 Linux Antigravity 用户目录")?;
    Ok(home.join(".gemini/antigravity-cli"))
}

impl Transport {
    pub fn start(configuration: Value) -> Result<Arc<Self>> {
        let base = configuration["directory"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                    .join(".local/share/sterm/runtime")
            });
        fs::create_dir_all(&base).map_err(|error| error.to_string())?;
        let directory = base.join(random()?);
        fs::create_dir(&directory)
            .and_then(|_| fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)))
            .map_err(|error| error.to_string())?;
        let result = (|| {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .map_err(|error| error.to_string())?;
            let address = format!(
                "http://127.0.0.1:{}",
                listener
                    .local_addr()
                    .map_err(|error| error.to_string())?
                    .port()
            );
            let (output, messages) = mpsc::sync_channel::<Value>(128);
            thread::spawn(move || {
                let mut stdout = std::io::stdout().lock();
                for value in messages {
                    let Ok(mut bytes) = serde_json::to_vec(&value) else {
                        break;
                    };
                    bytes.push(b'\n');
                    if stdout
                        .write_all(&bytes)
                        .and_then(|_| stdout.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            });
            let transport = Arc::new(Self {
                directory: directory.clone(),
                token: random()?,
                address: address.clone(),
                output,
                stopped: AtomicBool::new(false),
                requests: AtomicUsize::new(0),
                operations: Mutex::new(()),
                pending: Default::default(),
                sockets: Default::default(),
                listeners: Default::default(),
                contexts: Default::default(),
                launches: Default::default(),
                backends: Default::default(),
            });
            let startup = directory.join("shell.bash");
            let cwd = if let Some(cwd) = configuration["cwd"].as_str() {
                let native = if cwd.as_bytes().get(1) == Some(&b':') {
                    process::output(
                        {
                            let mut command = Command::new("wslpath");
                            command.args(["-a", "-u", cwd]);
                            command
                        },
                        8192,
                    )?
                    .trim()
                    .to_string()
                } else {
                    cwd.to_string()
                };
                PathBuf::from(native)
                    .canonicalize()
                    .map_err(|_| "WSL 工作目录不存在")?
            } else {
                std::env::current_dir().map_err(|error| error.to_string())?
            };
            let overrides = configuration["environment"]
                .as_object()
                .filter(|values| !values.is_empty());
            let mut source = format!("cd -- {} || return\n", quote(&cwd.to_string_lossy()));
            if let Some(values) = overrides {
                for (key, value) in values {
                    if !key
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    {
                        return Err("无效测试环境键".into());
                    }
                    source.push_str(&format!(
                        "export {}={}\n",
                        key,
                        quote(value.as_str().ok_or("无效测试环境")?)
                    ));
                }
            } else {
                source.push_str("if [ -f \"$HOME/.bashrc\" ]; then . \"$HOME/.bashrc\"; fi\n");
            }
            let executable = directory.join("agent");
            fs::copy(
                std::env::current_exe().map_err(|error| error.to_string())?,
                &executable,
            )
            .and_then(|_| fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)))
            .map_err(|error| error.to_string())?;
            let helper=quote(&executable.to_string_lossy());
            source.push_str(&format!("export STERM_LINUX_BRIDGE={}\nexport STERM_LINUX_TOKEN={}\nunalias claude codex agy 2>/dev/null\nfunction claude {{ {helper} --agent claude \"$@\"; }}\nfunction codex {{ {helper} --agent codex \"$@\"; }}\nfunction agy {{ {helper} --agent agy \"$@\"; }}\n",
                quote(&address),quote(&transport.token)));
            source.push_str("export AGY_CLI_OSC7501=\"${AGY_CLI_OSC7501-on}\"\nfunction __sterm_prompt_marker { local status=$?; printf '\\033]133;A\\007'; return \"$status\"; }\n");
            source.push_str("if [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == 'declare -a '* ]]; then\n  PROMPT_COMMAND+=(__sterm_prompt_marker)\nelse\n  PROMPT_COMMAND=\"${PROMPT_COMMAND-}\"$'\\n'__sterm_prompt_marker\nfi\n");
            fs::write(&startup, source)
                .and_then(|_| fs::set_permissions(&startup, fs::Permissions::from_mode(0o600)))
                .map_err(|error| error.to_string())?;
            listener
                .set_nonblocking(true)
                .map_err(|error| error.to_string())?;
            let service = transport.clone();
            thread::spawn(move || {
                while !service.stopped.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            if service.requests.fetch_add(1, Ordering::Relaxed) >= 64 {
                                service.requests.fetch_sub(1, Ordering::Relaxed);
                                continue;
                            }
                            let transport = service.clone();
                            thread::spawn(move || {
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                                let result = transport.handle(&mut stream);
                                if let Err(message) = result {
                                    let _ =
                                        http::respond(&mut stream, 409, json!({"message":message}));
                                }
                                transport.requests.fetch_sub(1, Ordering::Relaxed);
                            });
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20))
                        }
                        Err(_) => break,
                    }
                }
            });
            transport.emit(json!({"type":"ready","protocolVersion":2,"shell":["bash","--rcfile",startup,"-i"],"cwd":cwd,"user":process::uid(),
                "distribution":std::env::var("WSL_DISTRO_NAME").unwrap_or_default(),"address":address,"token":transport.token}))?;
            Ok(transport)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&directory);
        }
        result
    }

    fn emit(&self, value: Value) -> Result<()> {
        if self.stopped.load(Ordering::Relaxed) {
            return Err("WSL 接入已关闭".into());
        }
        if serde_json::to_vec(&value)
            .map_err(|error| error.to_string())?
            .len()
            > MAX_FRAME
        {
            return Err("接入消息过大".into());
        }
        self.output
            .try_send(value)
            .map_err(|_| "WSL 接入通道积压或已断开".into())
    }

    fn handle(self: &Arc<Self>, stream: &mut TcpStream) -> Result<()> {
        let request = http::read(stream)?;
        let mut parts = request.first.split_whitespace();
        let method = parts.next().unwrap_or_default();
        let route = parts.next().unwrap_or_default();
        if !["GET", "POST"].contains(&method) || !route.starts_with('/') {
            return Err("无效接入请求".into());
        }
        if ["/launch", "/started", "/finish"].contains(&route)
            && !constant_equal(&request.token, &self.token)
        {
            return http::respond(stream, 401, json!({"message":"接入凭据无效"}));
        }
        if route == "/started" {
            let runtime = text(&request.body, "runtimeId")?;
            let parent = request.body["parent"]
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .ok_or("缺少启动进程")?;
            let child = request.body["pid"]
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .ok_or("缺少 Agent 进程")?;
            let mut launches = self.launches.lock().unwrap();
            let launch = launches.get_mut(runtime).ok_or("Linux 启动记录无效")?;
            let group = Group::wrapper(parent, &self.directory.join("agent"))?;
            if launch.parent != parent || launch.identity != group.identity || !group.owns(child) {
                return Err("Linux Agent 进程归属未确认".into());
            }
            launch.child=Some(child);
            let agy=launch.agy_directory.is_some();
            let exit_handle=if agy {
                let fd=unsafe { libc::syscall(libc::SYS_pidfd_open,child,0) } as i32;
                if fd>=0 { Some(unsafe { OwnedFd::from_raw_fd(fd) }) } else { None }
            } else { None };
            drop(launches);
            let body = if agy { json!({"runtimeId":runtime,"pid":child}) } else { json!({"runtimeId":runtime}) };
            let (status, body) = self.relay(route, body, &request.token)?;
            if status==200 { if let Some(handle)=exit_handle { self.watch_agy_exit(runtime.to_string(),child,handle); } }
            return http::respond(stream, status, body);
        }
        if route == "/launch" {
            let agent = text(&request.body, "agent")?;
            if !["claude", "codex", "agy"].contains(&agent) {
                return Err("不支持的 Agent".into());
            }
            self.reclaim_agy_launches();
            let program = text(&request.body, "program")?.to_string();
            if !PathBuf::from(&program).is_absolute()
                || !process::executable(&PathBuf::from(&program))
            {
                return Err("终端 Agent 路径无效".into());
            }
            let environment = agent::environment(&request.body["environment"])?;
            let agy_directory=if agent=="agy" { agy_directory(&environment).ok() } else { None };
            let parent = request.body["parent"]
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .ok_or("缺少启动进程")?;
            let group = Group::wrapper(parent, &self.directory.join("agent"))?;
            let cwd = PathBuf::from(text(&request.body, "cwd")?)
                .canonicalize()
                .map_err(|_| "Linux 工作目录不存在")?;
            if !cwd.is_dir() {
                return Err("Linux 工作目录不存在".into());
            }
            let context = random()?;
            self.contexts.lock().unwrap().insert(
                context.clone(),
                Context {
                    program: program.clone(),
                    environment,
                    cwd,
                    group,
                },
            );
            let response=self.relay(route,json!({"agent":agent,"args":request.body["args"],"cwd":request.body["cwd"],"context":context}),&request.token);
            let saved = self.contexts.lock().unwrap().remove(&context);
            let (status, body) = response?;
            if status == 200 {
                if let Some(runtime) = body["runtimeId"].as_str() {
                    let saved = saved.ok_or("启动环境已结束")?;
                    if process::identity(parent).ok().as_ref() != Some(&saved.group.identity) {
                        let _ = self.relay("/finish", json!({"runtimeId":runtime}), &request.token);
                        return Err("终端启动进程已退出".into());
                    }
                    self.launches.lock().unwrap().insert(
                        valid_id(runtime)?.into(),
                        Launch {
                            parent,
                            identity: saved.group.identity,
                            child: None,
                            agy_directory,
                        },
                    );
                }
            }
            return http::respond(stream, status, body);
        }
        let (status, body) = self.relay(route, request.body, &request.token)?;
        http::respond(stream, status, body)
    }

    fn relay(&self, route: &str, body: Value, token: &str) -> Result<(u16, Value)> {
        let id = random()?;
        let (tx, rx) = mpsc::sync_channel(1);
        self.pending.lock().unwrap().insert(id.clone(), tx);
        let result = (|| {
            self.emit(json!({"type":"request","id":id,"path":route,"token":token,"body":body}))?;
            let response = rx
                .recv_timeout(Duration::from_secs(45))
                .map_err(|_| "sTerm 宿主连接超时或已断开")?;
            Ok((
                response["status"].as_u64().unwrap_or(200) as u16,
                response["body"].clone(),
            ))
        })();
        self.pending.lock().unwrap().remove(&id);
        result
    }

    fn reclaim_agy_launches(&self) {
        let expired:Vec<_>=self.launches.lock().unwrap().iter().filter(|(_, launch)| {
            if launch.agy_directory.is_none() { return false; }
            match Group::wrapper(launch.parent,&self.directory.join("agent")) {
                Ok(group) if group.identity==launch.identity => launch.child.is_some_and(|pid| !group.owns(pid)),
                _ => true,
            }
        }).map(|(runtime,_)|runtime.clone()).collect();
        for runtime in expired { let _=self.relay("/finish",json!({"runtimeId":runtime}),&self.token); }
    }

    fn watch_agy_exit(self:&Arc<Self>, runtime:String, pid:u32, fd:OwnedFd) {
        // pidfd 在原生进程退出时变为可读，等待期间不轮询进程。
        let transport=self.clone();
        thread::spawn(move || {
            let mut event=libc::pollfd { fd:fd.as_raw_fd(), events:libc::POLLIN, revents:0 };
            loop {
                let result=unsafe { libc::poll(&mut event,1,-1) };
                if result>0 { break; }
                if result<0 && std::io::Error::last_os_error().kind()==std::io::ErrorKind::Interrupted { continue; }
                return;
            }
            let owned=transport.launches.lock().unwrap().get(&runtime).is_some_and(|launch|launch.child==Some(pid));
            if owned && !transport.stopped.load(Ordering::Relaxed) {
                let _=transport.relay("/finish",json!({"runtimeId":runtime}),&transport.token);
            }
        });
    }

    fn command(self: &Arc<Self>, method: &str, params: &Value) -> Result<Value> {
        let _operation = self.operations.lock().unwrap();
        if self.stopped.load(Ordering::Relaxed) {
            return Err("WSL 接入已关闭".into());
        }
        match method {
            "inspect" => {
                let contexts = self.contexts.lock().unwrap();
                let context = contexts
                    .get(text(params, "context")?)
                    .ok_or("终端启动环境已失效")?;
                let requested = PathBuf::from(text(params, "cwd")?);
                let cwd = if requested.is_absolute() {
                    requested
                } else {
                    context.cwd.join(requested)
                }
                .canonicalize()
                .map_err(|_| "Linux 工作目录不存在")?;
                if !cwd.is_dir() {
                    return Err("Linux 工作目录不存在".into());
                }
                let mut command = Command::new(&context.program);
                command
                    .arg("--version")
                    .env_clear()
                    .envs(&context.environment)
                    .current_dir(&context.cwd);
                let version = process::output(command, 4096)?;
                Ok(json!({"program":context.program,"version":version.trim(),"cwd":cwd}))
            }
            "claude" => {
                let runtime = valid_id(text(params, "runtimeId")?)?;
                let plugin = self.directory.join(runtime);
                fs::create_dir_all(plugin.join(".claude-plugin"))
                    .and_then(|_| fs::create_dir(plugin.join("hooks")))
                    .map_err(|error| error.to_string())?;
                fs::write(
                    plugin.join(".claude-plugin/plugin.json"),
                    r#"{"name":"sterm-agent","version":"0.1.0"}"#,
                )
                .map_err(|error| error.to_string())?;
                fs::write(
                    plugin.join("hooks/hooks.json"),
                    r#"{"modules":["./register.js"]}"#,
                )
                .map_err(|error| error.to_string())?;
                let config = json!({"url":format!("{}/bridge/{runtime}",self.address),"tokenEnv":"STERM_CLAUDE_REMOTE","remoteHistory":true});
                fs::write(
                    plugin.join("hooks/register.js"),
                    format!(
                        "const CONFIG = {config};\n{}",
                        text(params, "mod")?.replace("__STERM_TOKEN_ENV__", "STERM_CLAUDE_REMOTE")
                    ),
                )
                .map_err(|error| error.to_string())?;
                Ok(json!({"plugin":plugin}))
            }
            "agy_prepare" => {
                let contexts=self.contexts.lock().unwrap();
                let context=contexts.get(text(params,"context")?).ok_or("终端启动环境已失效")?;
                let settings=agy_native::launch_settings(&agy_directory(&context.environment)?)?;
                let title_command=format!("{} --agy-title",quote(&self.directory.join("agent").to_string_lossy()));
                Ok(json!({"settings":settings,"titleCommand":title_command}))
            }
            "agy_backend" | "agy_transcript" => {
                let runtime=valid_id(text(params,"runtimeId")?)?;
                let pid=params["pid"].as_u64().and_then(|value|u32::try_from(value).ok()).ok_or("缺少 Antigravity 进程")?;
                let launches=self.launches.lock().unwrap();
                let launch=launches.get(runtime).ok_or("Linux Antigravity 启动记录已结束")?;
                let group=Group::wrapper(launch.parent,&self.directory.join("agent"))?;
                if launch.child!=Some(pid)||launch.identity!=group.identity||!group.owns(pid) { return Err("Linux Antigravity 进程归属未确认".into()); }
                let directory=launch.agy_directory.clone().ok_or("缺少 Antigravity 用户目录")?;
                drop(launches);
                if method == "agy_backend" { return Ok(agy_native::discover(&directory,pid)?.value(pid)); }
                let conversation = text(params,"conversationId")?;
                let before = params["before"].as_u64().map(u32::try_from).transpose().map_err(|_| "无效历史位置")?;
                let limit = params["limit"].as_u64().unwrap_or(60).clamp(1,60) as usize;
                crate::agy_transcript::page(&directory, conversation, before, limit)
            }
            "codex" => {
                let runtime = valid_id(text(params, "runtimeId")?)?;
                let contexts = self.contexts.lock().unwrap();
                let context = contexts
                    .get(text(params, "context")?)
                    .ok_or("终端启动环境已失效")?;
                let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                    .map_err(|error| error.to_string())?;
                let port = listener
                    .local_addr()
                    .map_err(|error| error.to_string())?
                    .port();
                drop(listener);
                let digest = format!("{:x}", Sha256::digest(text(params, "token")?.as_bytes()));
                let mut child = Command::new(&context.program)
                    .args([
                        "app-server",
                        "--listen",
                        &format!("ws://127.0.0.1:{port}"),
                        "--ws-auth",
                        "capability-token",
                        "--ws-token-sha256",
                        &digest,
                    ])
                    .env_clear()
                    .envs(&context.environment)
                    .current_dir(text(params, "cwd")?)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .spawn()
                    .map_err(|error| format!("无法启动终端环境的 Codex 后端：{error}"))?;
                let group = Group {
                    pid: child.id(),
                    identity: match process::identity(child.id()) {
                        Ok(value) => value,
                        Err(error) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err(error);
                        }
                    },
                };
                let mut backend = Backend { child, group, port };
                drop(contexts);
                for _ in 0..100 {
                    if self.stopped.load(Ordering::Relaxed) {
                        return Err("WSL 接入已关闭".into());
                    }
                    if backend
                        .child
                        .try_wait()
                        .map_err(|error| error.to_string())?
                        .is_some()
                    {
                        return Err(
                            "Linux Codex app-server 已退出，请检查 CLI 的启动参数和配置".into()
                        );
                    }
                    if TcpStream::connect_timeout(
                        &([127, 0, 0, 1], port).into(),
                        Duration::from_millis(100),
                    )
                    .is_ok()
                    {
                        let mut backends = self.backends.lock().unwrap();
                        if self.stopped.load(Ordering::Relaxed) {
                            return Err("WSL 接入已关闭".into());
                        }
                        backends.insert(runtime.into(), backend);
                        return Ok(json!({"port":port}));
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                Err("Linux Codex app-server 未就绪".into())
            }
            "listen" => {
                let id = valid_id(text(params, "listener")?)?.to_string();
                let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                    .map_err(|error| error.to_string())?;
                let port = listener
                    .local_addr()
                    .map_err(|error| error.to_string())?
                    .port();
                listener
                    .set_nonblocking(true)
                    .map_err(|error| error.to_string())?;
                let closed = Arc::new(AtomicBool::new(false));
                let transport = self.clone();
                let stopped = closed.clone();
                let identity = id.clone();
                let worker = thread::spawn(move || {
                    while !stopped.load(Ordering::Relaxed)
                        && !transport.stopped.load(Ordering::Relaxed)
                    {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                let Ok(channel) = random() else { break };
                                if transport.emit(json!({"type":"accept","listener":identity,"channel":channel})).is_err()||transport.track(channel,stream).is_err(){break;}
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(20))
                            }
                            Err(_) => break,
                        }
                    }
                });
                let mut listeners = self.listeners.lock().unwrap();
                if self.stopped.load(Ordering::Relaxed) {
                    closed.store(true, Ordering::Relaxed);
                    let _ = worker.join();
                    return Err("WSL 接入已关闭".into());
                }
                listeners.insert(
                    id,
                    Listener {
                        closed,
                        worker: Some(worker),
                    },
                );
                Ok(json!({"port":port}))
            }
            "end" => {
                let runtime = valid_id(text(params, "runtimeId")?)?;
                let launches = self.launches.lock().unwrap();
                let launch = launches.get(runtime).ok_or("Linux Agent 启动记录已结束")?;
                let group = Group::wrapper(launch.parent, &self.directory.join("agent"))?;
                if launch.identity != group.identity { return Err("Linux Agent 启动身份已变化".into()); }
                drop(launches);
                group.stop();
                for _ in 0..50 {
                    if !group.running() { return Ok(json!({"ok":true})); }
                    thread::sleep(Duration::from_millis(20));
                }
                Err("Agent 结束结果尚未确认，请核对原生终端".into())
            }
            "retire" => {
                let runtime = valid_id(text(params, "runtimeId")?)?;
                self.listeners.lock().unwrap().remove(runtime);
                self.launches.lock().unwrap().remove(runtime);
                self.backends.lock().unwrap().remove(runtime);
                let plugin = self.directory.join(runtime);
                if plugin.is_dir() {
                    fs::remove_dir_all(plugin).map_err(|error| error.to_string())?;
                }
                Ok(json!({}))
            }
            _ => Err("未知接入命令".into()),
        }
    }

    fn track(self: &Arc<Self>, id: String, mut stream: TcpStream) -> Result<()> {
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .map_err(|error| error.to_string())?;
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        {
            let mut sockets = self.sockets.lock().unwrap();
            if sockets.len() >= 128 {
                return Err("WSL 字节通道过多".into());
            }
            sockets.insert(
                id.clone(),
                stream.try_clone().map_err(|error| error.to_string())?,
            );
        }
        let transport = self.clone();
        thread::spawn(move || {
            let mut buffer = [0; 32768];
            while !transport.stopped.load(Ordering::Relaxed) {
                match stream.read(&mut buffer){
                    Ok(0)=>break,
                    Ok(count)=>if transport.emit(json!({"type":"data","channel":id,"data":STANDARD.encode(&buffer[..count])})).is_err(){break;},
                    Err(error) if [std::io::ErrorKind::WouldBlock,std::io::ErrorKind::TimedOut].contains(&error.kind())=>continue,
                    Err(_)=>break,
                }
            }
            transport.close(&id);
            let _ = transport.emit(json!({"type":"closed","channel":id}));
        });
        Ok(())
    }

    fn close(&self, id: &str) {
        if let Some(stream) = self.sockets.lock().unwrap().remove(id) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub fn dispatch(self: &Arc<Self>, message: Value) -> Result<()> {
        match message["type"].as_str() {
            Some("response") => {
                if let Some(waiter) = self.pending.lock().unwrap().remove(text(&message, "id")?) {
                    let _ = waiter.try_send(message);
                }
            }
            Some("open") => {
                let port = message["port"]
                    .as_u64()
                    .and_then(|value| u16::try_from(value).ok())
                    .ok_or("无效端口")?;
                if !self
                    .backends
                    .lock()
                    .unwrap()
                    .values()
                    .any(|backend| backend.port == port)
                {
                    return Err("未授权的 Linux 端口".into());
                }
                let id = text(&message, "channel")?.to_string();
                match TcpStream::connect_timeout(
                    &([127, 0, 0, 1], port).into(),
                    Duration::from_secs(5),
                ) {
                    Ok(stream) => self.track(id, stream)?,
                    Err(_) => self.emit(json!({"type":"closed","channel":id}))?,
                }
            }
            Some("data") => {
                let id = text(&message, "channel")?;
                let bytes = STANDARD
                    .decode(text(&message, "data")?)
                    .map_err(|_| "无效通道字节")?;
                if bytes.len() > 32768 {
                    return Err("通道字节过大".into());
                }
                let mut stream = self
                    .sockets
                    .lock()
                    .unwrap()
                    .get(id)
                    .map(TcpStream::try_clone)
                    .transpose()
                    .map_err(|error| error.to_string())?;
                if let Some(stream) = stream.as_mut() {
                    if stream.write_all(&bytes).is_err() {
                        self.close(id);
                    }
                }
            }
            Some("close") => self.close(text(&message, "channel")?),
            _ if message.get("method").is_some() => {
                let transport = self.clone();
                thread::spawn(move || {
                    let result = transport.command(
                        message["method"].as_str().unwrap_or_default(),
                        &message["params"],
                    );
                    let response = match result {
                        Ok(result) => json!({"id":message["id"],"result":result}),
                        Err(error) => {
                            json!({"id":message["id"],"error":error.chars().take(500).collect::<String>()})
                        }
                    };
                    let _ = transport.emit(response);
                });
            }
            _ => return Err("未知接入消息".into()),
        }
        Ok(())
    }

    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::Relaxed) {
            return;
        }
        self.pending.lock().unwrap().clear();
        let _operation = self.operations.lock().unwrap();
        for context in self.contexts.lock().unwrap().values() {
            context.group.stop();
        }
        for launch in self.launches.lock().unwrap().values() {
            Group {
                pid: launch.parent,
                identity: launch.identity.clone(),
            }
            .stop();
        }
        self.backends.lock().unwrap().clear();
        self.listeners.lock().unwrap().clear();
        for stream in self.sockets.lock().unwrap().values() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn constant_equal(left: &str, right: &str) -> bool {
    let mut difference = left.len() ^ right.len();
    for (index, byte) in right.bytes().enumerate() {
        difference |= (byte ^ left.as_bytes().get(index).copied().unwrap_or(0)) as usize;
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn runtime_ids_quotes_and_tokens_preserve_boundaries() {
        assert!(valid_id("../other").is_err());
        assert!(valid_id("1234-abcd").is_ok());
        assert_eq!(quote("a'b"), "'a'\\''b'");
        assert!(constant_equal("secret", "secret"));
        assert!(!constant_equal("secret-more", "secret"));
        assert!(!constant_equal("", "secret"));
    }
}
