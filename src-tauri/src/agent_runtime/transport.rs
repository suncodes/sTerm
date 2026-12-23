use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex}, time::Duration};
use tauri::{AppHandle, Manager};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream, sync::{mpsc, oneshot, Notify}};

const MAX_FRAME: usize = 2 * 1024 * 1024;

pub(super) struct Connection {
    pub app: AppHandle,
    pub tab: u32,
    pub generation: u32,
    pub environment: String,
    pub ready: Mutex<Option<Value>>,
    pub runtimes: Mutex<Vec<String>>,
    pub codex: tokio::sync::Mutex<Option<super::linux::RemoteCodex>>,
    pub launch: tokio::sync::Mutex<()>,
    pub stopped: Notify,
    shutdown: Notify,
    ready_notify: Notify,
    tx: mpsc::Sender<Value>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    next: AtomicU64,
    sockets: Mutex<HashMap<String, mpsc::Sender<Vec<u8>>>>,
    listeners: Mutex<HashMap<String, u16>>,
    forwards: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    closed: std::sync::atomic::AtomicBool,
}

impl Connection {
    pub fn start(app: AppHandle, tab: u32, generation: u32, environment: String, mut input: mpsc::Receiver<Vec<u8>>, output: mpsc::Sender<Vec<u8>>) -> Arc<Self> {
        let (tx, mut messages) = mpsc::channel::<Value>(128);
        let connection = Arc::new(Self {
            app, tab, generation, environment, ready: Default::default(), runtimes: Default::default(),
            codex: Default::default(), launch: Default::default(), stopped: Notify::new(), shutdown: Notify::new(), ready_notify: Notify::new(),
            tx, pending: Default::default(), next: AtomicU64::new(1), sockets: Default::default(), listeners: Default::default(), forwards: Default::default(),
            closed: std::sync::atomic::AtomicBool::new(false),
        });
        let writer = connection.clone();
        tokio::spawn(async move {
            loop {
                let value = tokio::select! {
                    biased;
                    _ = writer.shutdown.notified() => {
                        let _ = tokio::time::timeout(Duration::from_secs(2),output.send(b"{\"type\":\"shutdown\"}\n".to_vec())).await;
                        break;
                    }
                    _ = writer.stopped.notified() => break,
                    value = messages.recv() => { let Some(value) = value else { break }; value }
                };
                let Ok(mut data) = serde_json::to_vec(&value) else { break };
                if data.len() > MAX_FRAME { break; }
                data.push(b'\n');
                if !matches!(tokio::time::timeout(Duration::from_secs(5),output.send(data)).await,Ok(Ok(()))) { break; }
                if value["type"] == "shutdown" { break; }
            }
            writer.disconnect();
        });
        let reader = connection.clone();
        tokio::spawn(async move {
            let mut buffer = Vec::new();
            'receive: while let Some(data) = input.recv().await {
                buffer.extend(data);
                while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
                    if end > MAX_FRAME { break 'receive; }
                    let line: Vec<_> = buffer.drain(..=end).collect();
                    let Ok(value) = serde_json::from_slice::<Value>(&line) else { break 'receive };
                    if reader.receive(value).await.is_err() { break 'receive; }
                }
                if buffer.len() > MAX_FRAME { break; }
            }
            reader.disconnect();
        });
        connection
    }

    pub async fn send(&self, value: Value) -> Result<(), String> {
        if self.closed.load(Ordering::Relaxed) { return Err("Linux 接入通道已断开".into()); }
        tokio::time::timeout(Duration::from_secs(5), self.tx.send(value)).await
            .map_err(|_| "Linux 接入通道积压".to_string())?.map_err(|_| "Linux 接入通道已断开".into())
    }

    pub async fn wait_ready(&self) -> Result<Value, String> {
        let ready = async {
            loop {
                let notified = self.ready_notify.notified();
                tokio::pin!(notified); notified.as_mut().enable();
                if let Some(value) = self.ready.lock().unwrap().clone() { return Ok(value); }
                if self.closed.load(Ordering::Relaxed) { return Err("WSL 原生辅助进程不可用，请检查架构、执行权限与 bash".into()); }
                notified.await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), ready).await.map_err(|_| "Linux 接入启动超时".to_string())?
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let result = async {
            self.send(json!({"id":id,"method":method,"params":params})).await?;
            tokio::time::timeout(Duration::from_secs(30), rx).await.map_err(|_| "Linux 操作结果尚未确认".to_string())?
                .map_err(|_| "Linux 接入通道已断开".to_string())?
        }.await;
        self.pending.lock().unwrap().remove(&id);
        result
    }

    async fn receive(self: &Arc<Self>, value: Value) -> Result<(), String> {
        match value["type"].as_str() {
            Some("ready") => {
                if value["protocolVersion"] != 2 { return Err("不支持的 Linux 接入协议".into()); }
                *self.ready.lock().unwrap() = Some(value);
                self.ready_notify.notify_waiters();
            }
            Some("request") => {
                let connection = self.clone();
                tokio::spawn(async move {
                    let result = super::linux::request(&connection, &value).await;
                    let (status, body) = match result { Ok(body) => (200, body), Err(message) => (409, json!({"message":message})) };
                    let _ = connection.send(json!({"type":"response","id":value["id"],"status":status,"body":body})).await;
                });
            }
            Some("data") => {
                let channel = value["channel"].as_str().ok_or("缺少通道标识")?;
                let data = STANDARD.decode(value["data"].as_str().ok_or("缺少通道数据")?).map_err(|_| "无效通道数据")?;
                let sender = self.sockets.lock().unwrap().get(channel).cloned();
                if let Some(sender) = sender {
                    if sender.try_send(data).is_err() {
                        self.sockets.lock().unwrap().remove(channel);
                        self.send(json!({"type":"close","channel":channel})).await?;
                    }
                }
            }
            Some("closed") => { self.sockets.lock().unwrap().remove(value["channel"].as_str().unwrap_or_default()); }
            Some("accept") => {
                let target = self.listeners.lock().unwrap().get(value["listener"].as_str().unwrap_or_default()).copied();
                let channel = value["channel"].as_str().ok_or("缺少通道标识")?.to_string();
                let Some(target) = target else {
                    self.send(json!({"type":"close","channel":channel})).await?;
                    return Ok(());
                };
                let Ok(socket) = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, target)).await else {
                    self.send(json!({"type":"close","channel":channel})).await?;
                    return Ok(());
                };
                self.pipe(channel, socket, None).await?;
            }
            _ => {
                if let Some(id) = value["id"].as_u64() {
                    if let Some(waiter) = self.pending.lock().unwrap().remove(&id) {
                        let result = value["error"].as_str().map_or_else(|| Ok(value["result"].clone()), |error| Err(error.into()));
                        let _ = waiter.send(result);
                    }
                }
            }
        }
        Ok(())
    }

    async fn pipe(self: &Arc<Self>, channel: String, socket: TcpStream, port: Option<u16>) -> Result<(), String> {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(128);
        self.sockets.lock().unwrap().insert(channel.clone(), tx);
        if let Some(port) = port { self.send(json!({"type":"open","channel":channel,"port":port})).await?; }
        let connection = self.clone();
        tokio::spawn(async move {
            let (mut reader, mut writer) = socket.into_split();
            let incoming = async { while let Some(data) = rx.recv().await { writer.write_all(&data).await?; } Ok::<_, std::io::Error>(()) };
            let outgoing = async {
                let mut buffer = vec![0; 32768];
                loop {
                    let count = reader.read(&mut buffer).await.map_err(|_| "协议端点已断开".to_string())?;
                    if count == 0 { break; }
                    connection.send(json!({"type":"data","channel":channel,"data":STANDARD.encode(&buffer[..count])})).await?;
                }
                Ok::<_, String>(())
            };
            tokio::select! { _ = incoming => {}, _ = outgoing => {} }
            connection.sockets.lock().unwrap().remove(&channel);
            let _ = connection.send(json!({"type":"close","channel":channel})).await;
        });
        Ok(())
    }

    pub async fn forward_port(self: &Arc<Self>, port: u16, runtime: &str) -> Result<u16, String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|error| error.to_string())?;
        let local_port = listener.local_addr().map_err(|error| error.to_string())?.port();
        let runtimes = self.runtimes.lock().unwrap();
        if self.closed.load(Ordering::Relaxed) || !runtimes.iter().any(|owned| owned == runtime) { return Err("原生运行实例已结束".into()); }
        let connection = self.clone();
        let task = tokio::spawn(async move {
            loop {
                if connection.closed.load(Ordering::Relaxed) { break; }
                tokio::select! {
                    _ = connection.stopped.notified() => break,
                    socket = listener.accept() => {
                        let Ok((socket, _)) = socket else { break };
                        if connection.closed.load(Ordering::Relaxed) { break; }
                        let _ = connection.pipe(uuid::Uuid::new_v4().to_string(), socket, Some(port)).await;
                    }
                }
            }
        });
        if let Some(previous) = self.forwards.lock().unwrap().insert(runtime.into(), task) { previous.abort(); }
        Ok(local_port)
    }

    pub async fn reverse(&self, endpoint: &str, runtime: &str) -> Result<String, String> {
        let target = url::Url::parse(endpoint).map_err(|_| "无效的本地代理端点")?.port().ok_or("缺少代理端口")?;
        let listener = runtime.to_string();
        self.listeners.lock().unwrap().insert(listener.clone(), target);
        let result = self.call("listen", json!({"listener":listener})).await?;
        let port = result["port"].as_u64().and_then(|port|u16::try_from(port).ok()).ok_or("缺少 Linux 代理端口")?;
        Ok(format!("ws://127.0.0.1:{port}"))
    }

    pub async fn retire_runtime(&self, runtime: &str) {
        {
            let mut runtimes = self.runtimes.lock().unwrap();
            runtimes.retain(|owned|owned != runtime);
            if let Some(forward) = self.forwards.lock().unwrap().remove(runtime) { forward.abort(); }
        }
        self.listeners.lock().unwrap().remove(runtime);
        let _ = self.call("retire",json!({"runtimeId":runtime})).await;
        self.codex.lock().await.take();
    }

    pub fn stop(&self) {
        let hub = &self.app.state::<super::State>().hub;
        for runtime in self.runtimes.lock().unwrap().iter() { hub.finish(runtime); }
        self.shutdown.notify_one();
    }

    fn disconnect(&self) {
        if self.closed.swap(true, Ordering::Relaxed) { return; }
        crate::diagnostics::record(&format!("linux disconnected tab={} generation={}",self.tab,self.generation));
        self.pending.lock().unwrap().clear(); self.sockets.lock().unwrap().clear();
        for (_, forward) in std::mem::take(&mut *self.forwards.lock().unwrap()) { forward.abort(); }
        let hub = &self.app.state::<super::State>().hub;
        for runtime in self.runtimes.lock().unwrap().iter() { hub.disconnect(runtime); }
        self.ready_notify.notify_waiters(); self.stopped.notify_waiters();
    }
}
