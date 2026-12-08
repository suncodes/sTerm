//! JSON-RPC 多连接客户端。只连接 sTerm 自有 app-server，不接管用户 daemon。
use super::{hub::SharedHub, protocol::*, codex_mapping as mapping};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{collections::{HashMap, HashSet}, sync::{atomic::{AtomicBool, AtomicU64, Ordering}, Arc, Mutex}, time::{Duration, Instant}};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::HeaderValue, Message};

struct PendingApproval { native_id: Value, params: Value, interaction: Interaction, waiter: Option<oneshot::Sender<()>>, sent: bool, reply: mpsc::Sender<Value>, peer: Option<u64> }

struct NativeSession {
    peer: u64,
    reply: Option<mpsc::Sender<Value>>,
    thread: String,
    subscribed: bool,
    pending_sync: bool,
    syncing: bool,
    retry_at: Instant,
}

pub struct Client {
    tx: mpsc::Sender<Value>,
    waiters: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
    next: AtomicU64,
    bindings: Arc<Mutex<HashMap<String, (String, String)>>>,
    approvals: Arc<Mutex<HashMap<String, PendingApproval>>>,
    seen_async: Mutex<HashSet<String>>,
    gates: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    hub: SharedHub,
    connected: AtomicBool,
    native: Mutex<HashMap<String, NativeSession>>,
    next_peer: AtomicU64,
}

pub fn item(value: &Value, turn: &str) -> Option<Item> {
    let native_kind = value["type"].as_str()?;
    let (kind, title, text) = match native_kind {
        "userMessage" => ("user", String::new(), value["content"].as_array()?.iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n")),
        "agentMessage" => ("assistant", String::new(), value["text"].as_str().unwrap_or_default().into()),
        "reasoning" => ("thinking", "思考摘要".into(), mapping::reasoning_text(value)),
        "plan" => ("plan", "计划".into(), value["text"].as_str().unwrap_or_default().into()),
        "commandExecution" => ("tool", "命令执行".into(), format!("{}\n\n{}", value["command"].as_str().unwrap_or_default(), value["aggregatedOutput"].as_str().unwrap_or_default())),
        "fileChange" => ("tool", "文件变更".into(), String::new()),
        "collabAgentToolCall" | "subAgentActivity" => ("tool", "协作任务".into(), value["prompt"].as_str().unwrap_or_default().into()),
        "mcpToolCall" | "dynamicToolCall" => ("tool", value["tool"].as_str().unwrap_or("工具").into(), mapping::tool_output(value)),
        "functionCallOutput" => ("tool", value["name"].as_str().unwrap_or("工具").into(), mapping::tool_output(value)),
        "webSearch" => ("tool", "搜索网页".into(), value["query"].as_str().or(value["action"]["query"].as_str()).unwrap_or_default().into()),
        "imageView" => ("image", "查看图片".into(), value["path"].as_str().unwrap_or_default().into()),
        "imageGeneration" => ("image", "生成图片".into(), value["revisedPrompt"].as_str().unwrap_or_default().into()),
        "sleep" => ("activity", "等待".into(), format!("{} ms",value["durationMs"])),
        "enteredReviewMode" => ("activity", "开始审查".into(), value["review"].as_str().unwrap_or_default().into()),
        "exitedReviewMode" => ("activity", "审查结果".into(), value["review"].as_str().unwrap_or_default().into()),
        "contextCompaction" => ("activity", "压缩上下文".into(), String::new()),
        "hookPrompt" => ("activity", "Hook 上下文".into(), value["fragments"].as_array().into_iter().flatten().filter_map(|fragment|fragment["text"].as_str()).collect::<Vec<_>>().join("\n")),
        _ => ("activity", format!("原生记录 · {native_kind}"), String::new()),
    };
    let mut data=value.clone();
    if let Some(fields)=data.as_object_mut(){fields.remove("aggregatedOutput");fields.remove("text");}
    if serde_json::to_vec(&data).is_ok_and(|bytes|bytes.len()>240*1024){data=json!({"type":native_kind,"truncated":true,"path":value["path"],"savedPath":value["savedPath"]});}
    Some(Item { id: value["id"].as_str()?.into(), kind: kind.into(), title, text,
        status: value["status"].as_str().unwrap_or("completed").into(), turn_id: turn.into(), agent_id: String::new(),data })
}

fn settings(value: &Value) -> Event {
    let sandbox = value.get("sandboxPolicy").or_else(|| value.get("sandbox"));
    Event::Settings { model: value["model"].as_str().map(str::to_string),
        policy: Some(format!("{} · {}", sandbox.and_then(|s| s["type"].as_str()).unwrap_or("unknown"), value["approvalPolicy"].as_str().unwrap_or("managed"))) }
}
impl Client {
    pub async fn connect(endpoint: &str, token: &str, hub: SharedHub) -> Result<Arc<Self>, String> {
        let mut request = endpoint.into_client_request().map_err(|e| e.to_string())?;
        request.headers_mut().insert("authorization", HeaderValue::from_str(&format!("Bearer {token}")).map_err(|e| e.to_string())?);
        let (socket, _) = tokio_tungstenite::connect_async(request).await.map_err(|e| e.to_string())?;
        let (mut writer, mut reader) = socket.split();
        let (tx, mut rx) = mpsc::channel::<Value>(128);
        let client = Arc::new(Self { tx, waiters: Default::default(), next: AtomicU64::new(1), bindings: Default::default(), approvals: Default::default(), seen_async: Default::default(), gates: Default::default(), hub,
            connected:AtomicBool::new(false),native:Default::default(),next_peer:AtomicU64::new(1) });
        let weak = Arc::downgrade(&client);
        let endpoint = endpoint.to_string(); let token = token.to_string();
        tokio::spawn(async move {
          loop {
            loop {
                tokio::select! {
                    out = rx.recv() => {
                        let Some(out) = out else { break };
                        #[cfg(debug_assertions)]
                        if out["_sterm_disconnect"] == true { let _ = writer.send(Message::Close(None)).await; break; }
                        if writer.send(Message::Text(out.to_string().into())).await.is_err() { break; }
                    }
                    incoming = reader.next() => {
                        let Some(Ok(message)) = incoming else { break };
                        match message {
                            Message::Text(text) => {
                                let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                                let Some(client) = weak.upgrade() else { break };
                                if value.get("method").is_some() { client.notification(value); }
                                else if let Some(id) = value["id"].as_u64() {
                                    if let Some(waiter) = client.waiters.lock().unwrap().remove(&id) {
                                        let answer = if value.get("error").is_some() { Err(value["error"].to_string()) } else { Ok(value["result"].clone()) };
                                        let _ = waiter.send(answer);
                                    }
                                }
                            }
                            Message::Ping(data) => { if writer.send(Message::Pong(data)).await.is_err() { break; } }
                            Message::Close(_) => break,
                            _ => {}
                        }
                    }
                }
            }
            let Some(client) = weak.upgrade() else { break };
            client.connected.store(false,Ordering::Release);
            for (runtime, root) in client.bindings.lock().unwrap().values() {
                if !client.native.lock().unwrap().get(runtime).is_some_and(|session|session.thread==*root&&session.reply.is_some()) {client.hub.disconnect(runtime);}
            }
            client.seen_async.lock().unwrap().clear();
            client.waiters.lock().unwrap().clear();
            client.approvals.lock().unwrap().retain(|_,request|request.peer.is_some());
            while rx.try_recv().is_ok() {}
            drop(client);
            let mut delay = 250;
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                if weak.strong_count() == 0 { return; }
                let Ok(mut request) = endpoint.clone().into_client_request() else { return };
                let Ok(bearer) = HeaderValue::from_str(&format!("Bearer {token}")) else { return };
                request.headers_mut().insert("authorization", bearer);
                if let Ok((socket, _)) = tokio_tungstenite::connect_async(request).await {
                    (writer, reader) = socket.split();
                    if let Some(client) = weak.upgrade() {
                        tokio::spawn(async move {
                            if client.initialize().await.is_err() { return; }
                            for native in client.native.lock().unwrap().values_mut() {
                                native.pending_sync |= native.subscribed;
                                native.subscribed=false;native.syncing=false;native.retry_at=Instant::now();
                            }
                            let bindings = client.bindings.lock().unwrap().clone();
                            for (thread, (runtime, root)) in bindings {
                                if thread==root {continue;}
                                let gate = client.gate(&runtime); let _guard = gate.lock().await;
                                if !client.hub.is_alive(&runtime) { continue; }
                                if !client.is_current(&runtime,&root) { continue; }
                                match client.call("thread/resume", json!({"threadId":thread,"excludeTurns":true})).await {
                                    Ok(_) => { client.refresh_child(&runtime,&root,&thread).await; }
                                    Err(message) => { let _ = client.hub.apply(&runtime, &root, vec![Event::Error { message }]); }
                                }
                            }
                        });
                    }
                    break;
                }
                delay = (delay * 2).min(3000);
            }
          }
        });
        client.initialize().await?;
        Ok(client)
    }

    #[cfg(debug_assertions)]
    pub async fn debug_disconnect(&self) -> Result<(), String> { self.tx.send(json!({"_sterm_disconnect":true})).await.map_err(|e|e.to_string()) }

    async fn initialize(&self) -> Result<(), String> {
        self.call("initialize", json!({"clientInfo":{"name":"sterm","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}})).await?;
        self.tx.send(json!({"method":"initialized"})).await.map_err(|e| e.to_string())?;
        self.connected.store(true,Ordering::Release);
        Ok(())
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        if method!="initialize" && !self.connected.load(Ordering::Acquire) {return Err("Codex 后端已断开，操作未发送".into());}
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().unwrap().insert(id, tx);
        if self.tx.send(json!({"id":id,"method":method,"params":params})).await.is_err() {
            self.waiters.lock().unwrap().remove(&id); return Err("Codex 后端已断开".into());
        }
        let result = tokio::time::timeout(std::time::Duration::from_secs(20), rx).await;
        self.waiters.lock().unwrap().remove(&id);
        match result { Ok(Ok(result)) => result, _ => Err("Codex 操作结果尚未确认，请核对会话后再操作".into()) }
    }

    #[cfg(test)]
    pub async fn bind(self: &Arc<Self>, runtime: &str, thread: &str, response: &Value) -> Result<(), String> {
        let gate = self.gate(runtime); let _guard = gate.lock().await;
        {
            let mut bindings = self.bindings.lock().unwrap();
            if bindings.get(thread).is_some_and(|(owner, _)| owner != runtime) {
                return Err("此会话已在其他终端运行".into());
            }
            bindings.insert(thread.into(), (runtime.into(), thread.into()));
        }
        if let Err(error) = self.configure(runtime, thread, response).await {
            self.forget(thread);
            self.gates.lock().unwrap().remove(runtime);
            return Err(error);
        }
        self.refresh(runtime,thread).await;
        self.watch_runtime(runtime);
        self.hub.set_codex_history(runtime,Some(Arc::downgrade(self)));
        Ok(())
    }

    pub fn watch_runtime(self: &Arc<Self>, runtime: &str) {
        let client = self.clone(); let runtime = runtime.to_string();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(150));
            while client.hub.is_alive(&runtime) {
                interval.tick().await;
                client.sync_native_history(&runtime);
                for command in client.hub.commands(&runtime) {
                    let adapter = client.clone(); let runtime = runtime.clone();
                    let is_approval = matches!(command.action, Action::RespondApproval { .. } | Action::RespondInteraction { .. });
                    let dispatch = async move {
                        let gate = adapter.gate(&runtime); let guard = gate.lock().await;
                        let native_approval = match &command.action { Action::RespondInteraction{request_id,..} => adapter.hub.snapshot(&runtime,false).is_ok_and(|session|session.interactions.iter().any(|interaction|interaction.id==*request_id&&interaction.kind!="asyncQuestion")), Action::RespondApproval{..}=>true, _=>false };
                        let _guard = if native_approval { drop(guard); None } else { Some(guard) };
                        let thread = command.session_id.clone();
                        let result = adapter.execute(&thread, &command).await;
                        let message = match result.as_ref() {
                            Ok(()) if is_approval => Some("原生 Agent 已处理回答".into()),
                            Err(error) => Some(error.clone()),
                            _ => None,
                        };
                        let _ = adapter.hub.apply(&runtime, &thread, vec![Event::Result { id: command.id, ok: result.is_ok(), message }]);
                    };
                    // 审批确认不阻挡停止；其他操作按拉取顺序提交上游，避免设置与输入互相越过。
                    if is_approval { tokio::spawn(dispatch); } else { dispatch.await; }
                }
            }
            // TUI 退出或标签关闭后，释放共用后端中的对应回合与订阅。
            // 保留网页历史不代表 Agent 仍存活，不能让后台继续执行。
            let threads:Vec<_>=client.bindings.lock().unwrap().iter().filter(|(_, (owner,_))|owner==&runtime).map(|(id,_)|id.clone()).collect();
            for thread in threads {
                let _=client.release_thread(&thread).await;
                client.forget(&thread);
            }
            client.gates.lock().unwrap().remove(&runtime);
            client.native.lock().unwrap().remove(&runtime);
        });
    }

    fn gate(&self, runtime: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.gates.lock().unwrap().entry(runtime.into()).or_default().clone()
    }

    pub fn is_current(&self, runtime: &str, thread: &str) -> bool {
        !thread.is_empty() && self.hub.snapshot(runtime,false).is_ok_and(|session|session.session_id==thread)
    }

    pub fn needs_sync(&self, runtime: &str) -> bool {
        self.hub.snapshot(runtime,false).is_ok_and(|session|["connecting","offline"].contains(&session.state.as_str()))
    }

    pub fn owned_elsewhere(&self, runtime: &str, thread: &str) -> bool {
        self.bindings.lock().unwrap().get(thread).is_some_and(|(owner,_)|owner!=runtime)
            || self.hub.owned_in_environment(runtime,"codex",thread)
    }

    fn forget(&self, thread: &str) {
        self.bindings.lock().unwrap().remove(thread);
        self.seen_async.lock().unwrap().retain(|key|!key.starts_with(&format!("{thread}:")));
        self.approvals.lock().unwrap().retain(|key,_|!key.starts_with(&format!("{thread}:")));
    }

    pub async fn pause(&self, runtime: &str) {
        let gate = self.gate(runtime); let _guard = gate.lock().await;
        let _ = self.hub.suspend(runtime);
    }

    pub fn binding_error(&self, runtime: &str, message: String) {
        if let Ok(session)=self.hub.snapshot(runtime,false) {
            let _=self.hub.suspend(runtime);
            let _=self.hub.apply(runtime,&session.session_id,vec![Event::Error{message:format!("会话同步失败：{message}；请在终端重新选择会话后重试")}]);
        }
    }

    pub(super) fn native_open(&self, runtime: &str, reply: mpsc::Sender<Value>) -> u64 {
        let peer=self.next_peer.fetch_add(1,Ordering::Relaxed);
        let previous=self.native.lock().unwrap().insert(runtime.into(),NativeSession {peer,reply:Some(reply),thread:String::new(),subscribed:false,pending_sync:false,syncing:false,retry_at:Instant::now()});
        if let Some(previous)=previous {self.approvals.lock().unwrap().retain(|_,request|request.peer!=Some(previous.peer));}
        peer
    }

    pub(super) fn native_live(&self, runtime: &str, peer: u64) -> bool {
        self.hub.is_alive(runtime) && self.native.lock().unwrap().get(runtime).is_some_and(|session|session.peer==peer&&session.reply.is_some())
    }

    pub(super) fn native_current(&self,runtime:&str,peer:u64,thread:&str)->bool {
        self.native.lock().unwrap().get(runtime).is_some_and(|session|session.peer==peer&&session.thread==thread&&session.reply.is_some())
    }

    pub(super) fn native_closed(&self, runtime: &str, peer: u64) {
        let closed={
            let mut native=self.native.lock().unwrap();
            if let Some(session)=native.get_mut(runtime).filter(|session|session.peer==peer) {session.reply=None;session.syncing=false;true} else {false}
        };
        if closed {
            self.approvals.lock().unwrap().retain(|_,request|request.peer!=Some(peer));
            self.hub.disconnect(runtime);
        }
    }

    pub(super) fn native_answered(&self, runtime: &str, peer: u64, response: &Value) {
        if !self.native_live(runtime,peer) {return;}
        for request in self.approvals.lock().unwrap().values_mut() {
            if request.peer==Some(peer) && request.native_id==response["id"] {request.sent=true;}
        }
    }

    pub(super) fn native_notification(self:&Arc<Self>,runtime:&str,peer:u64,value:Value) {
        self.notification_from(value,Some((runtime,peer)));
    }

    fn sync_native_history(self:&Arc<Self>,runtime:&str) {
        if !self.connected.load(Ordering::Acquire) {return;}
        let pending={
            let mut native=self.native.lock().unwrap();
            let Some(session)=native.get_mut(runtime) else {return};
            if session.reply.is_none() || session.thread.is_empty() || !session.pending_sync || session.syncing || Instant::now()<session.retry_at {return;}
            session.syncing=true;
            (session.peer,session.thread.clone())
        };
        let client=self.clone();let runtime=runtime.to_string();
        tokio::spawn(async move {
            let (peer,thread)=pending;
            let result=client.call("thread/resume",json!({"threadId":thread,"excludeTurns":true})).await;
            let current={
                let mut native=client.native.lock().unwrap();
                let Some(session)=native.get_mut(&runtime).filter(|session|session.peer==peer&&session.thread==thread&&session.reply.is_some()) else {return};
                session.syncing=false;session.retry_at=Instant::now()+Duration::from_secs(1);
                if result.is_ok() {session.subscribed=true;session.pending_sync=false;}
                result.is_ok()
            };
            if current && client.is_current(&runtime,&thread) {
                client.hub.set_codex_history(&runtime,Some(Arc::downgrade(&client)));
                client.refresh(&runtime,&thread).await;
            }
        });
    }

    pub async fn switch(&self, runtime: &str, response: &Value, fresh: bool, peer: u64) -> Result<(),String> {
        let thread = response["thread"]["id"].as_str().ok_or("Codex 没有返回当前会话标识")?;
        let gate = self.gate(runtime); let _guard = gate.lock().await;
        if !self.native_live(runtime,peer) {return Err("原生终端连接已替换".into());}
        if !self.hub.is_alive(runtime) { return Err("终端已结束".into()); }
        let previous:Vec<_> = {
            let mut bindings=self.bindings.lock().unwrap();
            if bindings.get(thread).is_some_and(|(owner,_)|owner!=runtime) { return Err("此会话已在其他终端运行".into()); }
            let previous=bindings.iter().filter(|(_, (owner,_))|owner==runtime).map(|(id,_)|id.clone()).collect();
            bindings.retain(|_,(owner,_)|owner!=runtime);
            bindings.insert(thread.into(),(runtime.into(),thread.into()));
            previous
        };
        for old in &previous {
            self.seen_async.lock().unwrap().retain(|key|!key.starts_with(&format!("{old}:")));
            self.approvals.lock().unwrap().retain(|key,_|!key.starts_with(&format!("{old}:")));
        }
        self.hub.apply(runtime,thread,vec![Event::Ready{session_id:thread.into(),model:String::new(),models:vec![],capabilities:Capabilities::default()}])?;
        self.hub.suspend(runtime)?;
        self.hub.set_codex_history(runtime,None);
        if let Some(native)=self.native.lock().unwrap().get_mut(runtime) {native.thread=thread.into();native.subscribed=false;native.pending_sync=false;native.syncing=false;native.retry_at=Instant::now();}
        for old in previous.into_iter().filter(|old|old!=thread) { let _ = self.call("thread/unsubscribe",json!({"threadId":old})).await; }
        self.configure(runtime,thread,response).await?;
        if !fresh {self.restore_turn(runtime,thread).await;}
        let mut native=self.native.lock().unwrap();
        let session=native.get_mut(runtime).filter(|session|session.peer==peer&&session.reply.is_some()).ok_or("原生终端连接已替换")?;
        session.pending_sync=!fresh;
        Ok(())
    }

    async fn continue_blocked(&self, thread:&str, command:&Command, turn:&str, review:&str)->Result<(),String> {
        let session=self.hub.snapshot(&command.runtime_id,false)?;
        if session.state!="blocked" || session.turns.iter().rev().find(|entry|entry["agentId"].as_str().unwrap_or_default().is_empty()).is_some_and(|entry|entry["id"]!=turn) {
            return Err("阻断回合已变化，请重新查看当前状态".into());
        }
        let params=super::codex_block::params(thread,&session.activity,turn,review)?;
        match self.call("turn/start",params).await {
            Ok(_)=>Ok(()),
            Err(error)=>{
                let rejected=serde_json::from_str::<Value>(&error).is_ok_and(|value|value["code"].is_i64());
                if rejected {
                    if let Ok(current)=self.hub.snapshot(&command.runtime_id,false) {
                        if current.state=="blocked" && current.activity["turnId"]==turn && current.activity["reviewId"]==review {
                            let mut activity=current.activity;activity["reviewId"]=json!(uuid::Uuid::new_v4().to_string());activity["continuationStatus"]=json!("rejected");
                            let _=self.hub.apply(&command.runtime_id,thread,vec![Event::Activity{value:activity}]);
                        }
                    }
                }
                Err(if rejected{"原生未接受继续请求，请重新查看最新说明后再决定"}else{"继续请求的结果尚未确认，请等待原生状态；不会重复发送"}.into())
            }
        }
    }

    async fn release_thread(&self, thread: &str) -> Result<(), String> {
        let turns = self.call("thread/turns/list", json!({"threadId":thread,"limit":1,"sortDirection":"desc"})).await.unwrap_or(Value::Null);
        for turn in turns["data"].as_array().into_iter().flatten().filter(|turn| turn["status"] == "inProgress") {
            let id = turn["id"].as_str().ok_or("Codex 活跃回合没有标识")?;
            self.call("turn/interrupt", json!({"threadId":thread,"turnId":id})).await?;
        }
        self.call("thread/unsubscribe", json!({"threadId":thread})).await?;
        Ok(())
    }

    async fn configure(&self, runtime: &str, thread: &str, response: &Value) -> Result<(), String> {
        let mut models: Vec<String> = self.call("model/list", json!({})).await.ok().and_then(|v| v["data"].as_array().cloned()).unwrap_or_default()
            .iter().filter_map(|m| m["model"].as_str().map(str::to_string)).collect();
        if let Some(model) = response["model"].as_str() { if !models.iter().any(|item| item == model) { models.push(model.into()); } }
        self.hub.apply(runtime, thread, vec![Event::Ready { session_id: thread.into(),
            model: response["model"].as_str().unwrap_or_default().into(), models,
            capabilities: Capabilities { send: true, stop: true, models: true, plan: false, policy: true, approvals: true, end: false, queue: true } },
            Event::Settings { model: None, policy: Some(format!("{} · {}", response["sandbox"]["type"].as_str().unwrap_or_default(), response["approvalPolicy"].as_str().unwrap_or_default())) }])?;
        let cwd=response["cwd"].as_str().or(response["thread"]["cwd"].as_str()).map(str::to_string).unwrap_or_else(||self.hub.snapshot(runtime,false).map(|session|session.cwd).unwrap_or_default());
        let title=response["thread"]["name"].as_str().map(str::to_string).unwrap_or_else(||format!("codex · {}",std::path::Path::new(&cwd).file_name().unwrap_or_default().to_string_lossy()));
        let _=self.hub.apply(runtime,thread,vec![Event::Metadata{value:json!({"title":title,"cwd":cwd})}]);
        self.load_permissions(runtime,thread,response).await;
        self.refresh_queue(runtime,thread).await;
        Ok(())
    }

    async fn restore_turn(&self,runtime:&str,thread:&str) {
        let Ok(turns)=self.call("thread/turns/list",json!({"threadId":thread,"limit":1,"sortDirection":"desc"})).await else {return};
        if let Some(turn)=turns["data"].as_array().and_then(|rows|rows.first()) {
            let (state,activity)=if turn["status"]=="inProgress" {("running",json!({}))} else {mapping::terminal_state(turn)};
            let _=self.hub.apply(runtime,thread,vec![Event::Turn{value:super::presentation::turn(turn,"")},Event::Activity{value:activity},
                Event::State{state:state.into(),turn_id:if state=="running" {turn["id"].as_str().unwrap_or_default().into()} else {String::new()}}]);
        }
    }

    async fn execute(&self, thread: &str, command: &Command) -> Result<(), String> {
        if thread != command.session_id || !self.is_current(&command.runtime_id,thread) { return Err("原生会话已切换，操作已取消".into()); }
        if self.native.lock().unwrap().get(&command.runtime_id).is_some_and(|native|native.thread!=thread||native.reply.is_none()) {return Err("原生终端连接已断开或正在切换，操作未发送".into());}
        self.hub.claim(&command.runtime_id, command)?;
        match &command.action {
            Action::SendText { text } => { self.call("turn/start", json!({"threadId":thread,"input":[{"type":"text","text":text}]})).await?; }
            Action::ContinueBlocked { turn_id, review_id } => { self.continue_blocked(thread,command,turn_id,review_id).await?; }
            Action::StopTurn { turn_id } => { self.call("turn/interrupt", json!({"threadId":thread,"turnId":turn_id})).await?; }
            Action::SetModel { model } => {
                self.call("thread/settings/update", json!({"threadId":thread,"model":model})).await?;
                self.confirm_settings(&command.runtime_id, Some(model), None).await?;
            }
            Action::RespondApproval { request_id, allow } => {
                self.respond(&command.runtime_id,thread,request_id,&json!({"decision":if *allow {"accept"} else {"cancel"}})).await?;
            }
            Action::RespondInteraction { request_id, response } => {
                self.respond(&command.runtime_id,thread,request_id,response).await?;
            }
            Action::SetPermissions { profile, approval_policy, reviewer } => {
                self.call("thread/settings/update",json!({"threadId":thread,"permissions":profile,"approvalPolicy":approval_policy,"approvalsReviewer":reviewer})).await?;
                for index in 0..50 {
                    let s=self.hub.snapshot(&command.runtime_id,false)?;
                    if s.permissions["current"]["profile"]==*profile && s.permissions["current"]["approvalPolicy"]==*approval_policy && s.permissions["current"]["reviewer"]==*reviewer { return Ok(()); }
                    if index<49 { tokio::time::sleep(std::time::Duration::from_millis(50)).await; }
                }
                return Err("原生 Agent 尚未确认权限变化，请核对终端".into());
            }
            Action::Queue { operation,id,text,ids } => {
                let mut params=json!({"threadId":thread});
                match operation.as_str() {
                    "add"|"update"=>{params["input"]=json!([{"type":"text","text":text,"text_elements":[]}]);}
                    "reorder"=>{params["queuedSubmissionIds"]=json!(ids);}
                    _=>{}
                }
                if !id.is_empty(){params["queuedSubmissionId"]=json!(id);}
                if operation=="add"{params["clientUserMessageId"]=json!(command.id);}
                self.call(&format!("thread/queue/{operation}"),params).await?;
                self.refresh_queue(&command.runtime_id,thread).await;
            }
            Action::SetPolicy { sandbox, approval_policy } => {
                let profile=if sandbox=="read-only"{":read-only"}else{":workspace"};
                let session=self.hub.snapshot(&command.runtime_id,false)?;
                super::interactions::validate_permissions(&session,profile,approval_policy,"user")?;
                self.call("thread/settings/update", json!({"threadId":thread,"permissions":profile,"approvalPolicy":approval_policy,"approvalsReviewer":"user"})).await?;
                self.confirm_settings(&command.runtime_id, None, Some(if sandbox == "read-only" {"readOnly"} else {"workspaceWrite"})).await?;
            }
            Action::EnterPlan => return Err("当前 Codex 适配器未启用 Plan 操作".into()),
        }
        Ok(())
    }

    async fn confirm_settings(&self, runtime: &str, model: Option<&str>, policy: Option<&str>) -> Result<(), String> {
        // RPC 返回接收结果后，还要核对原生设置通知，不能先覆盖本地展示。
        for _ in 0..50 {
            let session = self.hub.snapshot(runtime, false)?;
            if model.is_none_or(|value| session.model == value) && policy.is_none_or(|value| session.policy.starts_with(value)) { return Ok(()); }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Err("原生 Agent 尚未确认设置变化，请核对终端".into())
    }
    pub(super) async fn history_page(&self, thread: &str, before: Option<&str>, cursor: Option<&str>, limit: usize) -> Result<(Vec<Item>, Option<String>), String> {
        let mut native_cursor = cursor.map(str::to_owned);
        let mut latest = None;
        for _ in 0..16 {
            let history = self.call("thread/items/list", json!({
                "threadId":thread, "limit":limit, "sortDirection":"desc", "cursor":native_cursor
            })).await.map_err(|_| "Codex 暂时无法读取历史记录")?;
            let data = history["data"].as_array().ok_or("Codex 历史格式无法读取")?;
            let next = history["nextCursor"].as_str().filter(|next| Some(*next) != native_cursor.as_deref()).map(str::to_owned);
            let start = if cursor.is_some() || before.is_none() { Some(0) } else {
                data.iter().position(|entry| entry["item"]["id"].as_str() == before).map(|index| index + 1)
            };
            if let Some(start) = start {
                return Ok((map_history(&data[start..]), next));
            }
            if latest.is_none() { latest = Some((map_history(data), next.clone())); }
            let Some(next) = next else { break };
            native_cursor = Some(next);
        }
        Ok(latest.unwrap_or_default())
    }

    async fn refresh(&self, runtime: &str, thread: &str) {
        let before = self.hub.snapshot(runtime,false).map(|session|session.items).unwrap_or_default();
        let mut entries = Vec::new(); let mut cursor = Value::Null;
        let mut cursors = HashSet::new();
        loop {
            let history = match self.call("thread/items/list", json!({"threadId":thread,"limit":200,"sortDirection":"desc","cursor":cursor})).await {
                Ok(history) => history,
                Err(message) => { let _ = self.hub.apply(runtime,thread,vec![Event::Error{message:format!("历史记录加载失败：{message}")}]); return; }
            };
            entries.extend(history["data"].as_array().into_iter().flatten().cloned());
            cursor = history["nextCursor"].clone();
            if cursor.is_null() || entries.len()>=800 || !cursors.insert(cursor.to_string()) { break; }
        }
        let has_more = !cursor.is_null();
        entries.truncate(800);
        {
            let mut rows = map_history(&entries);
            if let Ok(session) = self.hub.snapshot(runtime,false) {
                if session.session_id != thread { return; }
                let active_turn=session.turn_id.clone();
                let live=["running","waiting","retrying"].contains(&session.state.as_str());
                for current in session.items.into_iter().filter(|item|item.agent_id.is_empty()) {
                    if live && !active_turn.is_empty() && current.turn_id==active_turn
                        || before.iter().find(|item|item.id==current.id).is_none_or(|previous|serde_json::to_value(previous).ok()!=serde_json::to_value(&current).ok()) {
                        if let Some(index)=rows.iter().position(|item|item.id==current.id) { rows[index]=current; } else { rows.push(current); }
                    }
                }
            }
            if rows.len()>800 { rows.drain(..rows.len()-800); }
            let mut resolved=rows.iter().filter_map(super::presentation::command_task).map(|task|Event::Task{task}).collect::<Vec<_>>();
            let loaded = rows.len();
            let _ = self.hub.apply(runtime, thread, vec![Event::Items { items: rows },Event::Metadata{value:json!({"history":{"loaded":loaded,"hasMore":has_more,"status":"ready"}})}]);
            for entry in &entries {
                if entry["item"]["type"]=="agentMessage"&&entry["item"]["delivery"]=="async" {self.async_questions(thread,entry["turnId"].as_str().unwrap_or_default(),"",&entry["item"],&mut resolved);}
            }
            if !resolved.is_empty(){let _=self.hub.apply(runtime,thread,resolved);}
            let mut resolved=vec![];
            for entry in &entries {if entry["item"]["type"]=="userMessage"{self.resolve_async_answers(thread,&entry["item"],&mut resolved);}}
            if !resolved.is_empty(){let _=self.hub.apply(runtime,thread,resolved);}
        }
    }

    fn notification(self: &Arc<Self>, value: Value) {
        self.notification_from(value,None);
    }

    fn notification_from(self:&Arc<Self>,value:Value,native_peer:Option<(&str,u64)>) {
        let method=value["method"].as_str().unwrap_or_default();
        let p=&value["params"];
        let native_reply=if let Some((runtime,peer))=native_peer {
            let mut native=self.native.lock().unwrap();
            let Some(session)=native.get_mut(runtime).filter(|session|session.peer==peer&&session.reply.is_some()) else {return};
            if session.thread.is_empty() || p["threadId"].as_str()!=Some(session.thread.as_str()) {return;}
            if !session.subscribed && matches!(method,"turn/started"|"item/started"|"item/completed"|"turn/completed") {session.pending_sync=true;}
            session.reply.clone()
        } else {None};
        // 子线程仅挂到已接入父线程，不能因广播泄漏其他会话内容。
        if method=="thread/started" {
            let child=&p["thread"];
            if let (Some(id),Some(parent))=(child["id"].as_str(),child["parentThreadId"].as_str()) {
                let binding=self.bindings.lock().unwrap().get(parent).cloned();
                if let Some((runtime,root))=binding {
                    let task=AgentTask{id:id.into(),parent_id:if parent==root{String::new()}else{parent.into()},title:child["agentNickname"].as_str().unwrap_or("子 Agent").into(),model:child["model"].as_str().unwrap_or_default().into(),state:"running".into(),..Default::default()};
                    let _=self.hub.apply(&runtime,&root,vec![Event::Task{task}]);
                    self.attach_child(runtime,root,id.to_string());
                }
            }
            return;
        }
        let thread=p["threadId"].as_str().unwrap_or_default();
        if thread.is_empty() {
            if let Some(id)=value.get("id") {
                let _=self.tx.try_send(json!({"id":id,"error":{"code":-32601,"message":"sTerm does not implement this host callback"}}));
            } else if let Some(notice)=mapping::notice(method,p,"") {
                let roots:HashSet<_>=self.bindings.lock().unwrap().values().cloned().collect();
                for (runtime,root) in roots {let _=self.hub.apply(&runtime,&root,vec![Event::Notice{value:notice.clone()}]);}
            }
            return;
        }
        let binding=self.bindings.lock().unwrap().get(thread).cloned();
        let Some((runtime,root))=binding else{return};
        // 主会话以 TUI 实际接入的连接为准，独立历史订阅不能重复追加正文或争抢原生审批。
        if native_peer.is_none() && thread==root && self.native.lock().unwrap().contains_key(&runtime) {return;}
        let reply=native_reply.unwrap_or_else(||self.tx.clone());
        let agent=if thread==root{""}else{thread};
        let turn=p["turnId"].as_str().unwrap_or_default();
        let event_turn=p["turn"]["id"].as_str().unwrap_or(turn);
        if agent.is_empty() && matches!(method,"error"|"turn/completed") && !event_turn.is_empty() {
            if let Ok(session)=self.hub.snapshot(&runtime,false) {
                if session.turns.iter().rev().find(|entry|entry["agentId"].as_str().unwrap_or_default().is_empty()).is_some_and(|entry|entry["id"]!=event_turn) { return; }
            }
        }
        let mut events=vec![];
        if value.get("id").is_some(){
            if method=="item/tool/call" {
                if native_peer.is_some() {return;}
                let _=reply.try_send(json!({"id":value["id"],"result":{"success":false,"contentItems":[{"type":"inputText","text":"sTerm does not implement this dynamic tool. No action was executed."}]}}));
                events.push(Event::Notice{value:json!({"id":format!("unsupported:{}",value["id"]),"agentId":agent,"title":"工具调用未执行","message":"当前客户端未实现此动态工具，已向 Codex 返回失败。","severity":"warning"})});
            } else {
            let id=format!("{thread}:{}",value["id"]);
            if let Some(interaction)=mapping::request(method,&id,p,agent){
                self.approvals.lock().unwrap().entry(id).or_insert(PendingApproval{native_id:value["id"].clone(),params:p.clone(),interaction:interaction.clone(),waiter:None,sent:false,reply:reply.clone(),peer:native_peer.map(|(_,peer)|peer)});
                events.push(Event::Interaction{interaction});
            } else {
                if native_peer.is_none() {let _=reply.try_send(json!({"id":value["id"],"error":{"code":-32601,"message":"sTerm does not implement this host callback"}}));}
            }
            }
        } else {
            match method {
                "turn/started"=>{
                    events.push(Event::Turn{value:super::presentation::turn(&p["turn"],agent)});
                    let turn=p["turn"]["id"].as_str().unwrap_or_default();
                    if agent.is_empty(){events.push(Event::Activity{value:json!({})});events.push(Event::State{state:"running".into(),turn_id:turn.into()});}
                    else{let mut task=self.task_state(&runtime,agent,"running",turn,"");super::presentation::merge(&mut task.data,&super::presentation::turn(&p["turn"],agent));events.push(Event::Task{task});}
                }
                "turn/completed"=>{
                    events.push(Event::Turn{value:super::presentation::turn(&p["turn"],agent)});
                    let previous=self.hub.snapshot(&runtime,false).map(|session|session.activity).unwrap_or(Value::Null);
                    let (state,activity)=mapping::terminal_state_live(&p["turn"],&previous);
                    let pending:Vec<_>=self.approvals.lock().unwrap().iter().filter(|(id,r)|id.starts_with(&format!("{thread}:"))&&(r.interaction.turn_id.is_empty()||r.interaction.turn_id==p["turn"]["id"])).map(|(id,_)|id.clone()).collect();
                    for id in pending{self.approvals.lock().unwrap().remove(&id);events.push(Event::Resolved{id});}
                    if let Ok(session)=self.hub.snapshot(&runtime,false){
                        for i in session.interactions.into_iter().filter(|i|i.agent_id==agent&&i.turn_id==p["turn"]["id"]&&(i.kind!="asyncQuestion"||state=="blocked")){
                            events.push(Event::Resolved{id:i.id});
                        }
                    }
                    if agent.is_empty(){events.push(Event::Activity{value:activity});events.push(Event::State{state:state.into(),turn_id:String::new()});}
                    else{let mut task=self.task_state(&runtime,agent,if state=="idle"{"completed"}else{state},"",activity["message"].as_str().unwrap_or_default());super::presentation::merge(&mut task.data,&super::presentation::turn(&p["turn"],agent));events.push(Event::Task{task});}
                }
                "item/started"|"item/completed"=>{
                    let native=&p["item"];
                    if let Some(mut item)=mapping::scoped_item(native,turn,agent){
                        if method=="item/started"{item.status="running".into();}
                        if let Some(task)=super::presentation::command_task(&item){events.push(Event::Task{task});}
                        events.push(Event::Upsert{item});
                    }
                    self.track_collaboration(&runtime,&root,thread,native,&mut events);
                    if native["type"]=="agentMessage"&&native["delivery"]=="async"{self.async_questions(thread,turn,agent,native,&mut events);}
                    if native["type"]=="userMessage"{self.resolve_async_answers(thread,native,&mut events);}
                }
                "item/agentMessage/delta"|"item/commandExecution/outputDelta"|"item/plan/delta"=>{
                    let id=p["itemId"].as_str().unwrap_or_default();
                    let scoped=if agent.is_empty(){id.into()}else{format!("{agent}:{id}")};
                    if !self.hub.snapshot(&runtime,false).is_ok_and(|session|session.items.iter().any(|item|item.id==scoped)) {
                        events.push(Event::Upsert{item:Item{id:scoped.clone(),kind:if method.contains("commandExecution"){"tool"}else if method.contains("/plan/"){"plan"}else{"assistant"}.into(),status:"running".into(),turn_id:turn.into(),agent_id:agent.into(),..Default::default()}});
                    }
                    events.push(Event::Delta{id:scoped,delta:p["delta"].as_str().unwrap_or_default().into()});
                    if agent.is_empty() { if self.hub.snapshot(&runtime,false).is_ok_and(|s|s.state=="retrying"){events.push(Event::State{state:"running".into(),turn_id:turn.into()});events.push(Event::Activity{value:json!({})});} }
                }
                "thread/settings/updated" if agent.is_empty()=>{
                    let native=&p["threadSettings"];
                    events.push(settings(native));
                    if let Ok(s)=self.hub.snapshot(&runtime,false){
                        let mut catalog=s.permissions;catalog["current"]=mapping::permission_current(native);events.push(Event::Permissions{value:catalog});
                    }
                }
                "thread/queue/changed" if agent.is_empty()=>{
                    let client=self.clone();let runtime=runtime.clone();let root=root.clone();
                    tokio::spawn(async move{client.refresh_queue(&runtime,&root).await;});
                }
                "thread/reverted" if agent.is_empty()=>{let client=self.clone();let runtime=runtime.clone();let root=root.clone();tokio::spawn(async move{client.refresh(&runtime,&root).await;});}
                "thread/status/changed"=>{
                    let status=&p["status"];
                    if !agent.is_empty(){
                        let state=match status["type"].as_str(){Some("active")=>if status["activeFlags"].as_array().is_some_and(|f|!f.is_empty()){"waiting"}else{"running"},Some("systemError")=>"failed",Some("idle")=>"idle",_=>"unknown"};
                        events.push(Event::Task{task:self.task_state(&runtime,agent,state,"","")});
                    } else if status["type"]=="active" {
                        let waiting=status["activeFlags"].as_array().is_some_and(|flags|!flags.is_empty());
                        events.push(Event::State{state:if waiting{"waiting"}else{"running"}.into(),turn_id:self.hub.snapshot(&runtime,false).map(|s|s.turn_id).unwrap_or_default()});
                    }
                }
                "thread/closed"=>{
                    if agent.is_empty(){events.push(Event::State{state:"offline".into(),turn_id:String::new()});}
                    else{
                        let previous=self.task_state(&runtime,agent,"unknown","","子线程连接已关闭，结果以原生终态为准");
                        let task=self.hub.snapshot(&runtime,false).ok().and_then(|s|s.tasks.into_iter().find(|task|task.id==agent&&["completed","failed","interrupted","killed"].contains(&task.state.as_str()))).unwrap_or(previous);
                        events.push(Event::Task{task});
                    }
                }
                "serverRequest/resolved"=>{
                    let id=format!("{thread}:{}",p["requestId"]);
                    if let Some(pending)=self.approvals.lock().unwrap().remove(&id){if let Some(waiter)=pending.waiter{let _=waiter.send(());}}
                    events.push(Event::Resolved{id});
                }
                "error"=>{
                    let session=self.hub.snapshot(&runtime,false).ok();
                    let blocked=super::codex_block::is_block(&p["error"]);
                    if agent.is_empty() && !blocked && session.as_ref().is_some_and(|session|session.activity["kind"]=="blocked") {
                        events.push(Event::Notice{value:json!({"id":format!("blocked-error:{turn}"),"title":"原生运行提示","message":p["error"]["message"],"severity":"warning"})});
                    } else {
                        let state=if blocked{"blocked"}else if p["willRetry"]==true{"retrying"}else{"failed"};
                        let previous=session.as_ref().map(|session|&session.activity).unwrap_or(&Value::Null);
                        let activity=if blocked{super::codex_block::activity(turn,&p["error"],previous,true)}else{json!({"kind":state,"message":p["error"]["message"],"code":p["error"]["codexErrorInfo"]})};
                        if agent.is_empty(){events.push(Event::Activity{value:activity});events.push(Event::State{state:state.into(),turn_id:turn.into()});}
                        else{events.push(Event::Task{task:self.task_state(&runtime,agent,state,turn,activity["message"].as_str().unwrap_or_default())});}
                    }
                }
                _=>{
                    let scoped=if agent.is_empty(){p["itemId"].as_str().unwrap_or_default().to_owned()}else{format!("{agent}:{}",p["itemId"].as_str().unwrap_or_default())};
                    let existing=self.hub.snapshot(&runtime,false).ok().and_then(|session|session.items.into_iter().find(|item|item.id==scoped));
                    if let Some(item)=mapping::incremental_item(method,p,turn,agent,existing){events.push(Event::Upsert{item});if agent.is_empty()&&self.hub.snapshot(&runtime,false).is_ok_and(|s|s.state=="retrying"){events.push(Event::State{state:"running".into(),turn_id:turn.into()});events.push(Event::Activity{value:json!({})});}}
                    if let Some(event)=mapping::passive_event(method,p,agent){events.push(event);}
                    if let Some(notice)=mapping::notice(method,p,agent){events.push(Event::Notice{value:notice});}
                }
            }
        }
        if !events.is_empty(){let _=self.hub.apply(&runtime,&root,events);}
    }
}
impl Client {
    async fn load_permissions(&self,runtime:&str,root:&str,response:&Value){
        let mut profiles=vec![]; let mut cursor=Value::Null;
        for _ in 0..16{
            let Ok(page)=self.call("permissionProfile/list",json!({"cwd":response["cwd"],"cursor":cursor,"limit":100})).await else{break};
            profiles.extend(page["data"].as_array().into_iter().flatten().cloned());
            cursor=page["nextCursor"].clone();if cursor.is_null(){break;}
        }
        let requirements=self.call("configRequirements/read",Value::Null).await;
        let mut features=vec![];let mut cursor=Value::Null;
        for _ in 0..16{
            let Ok(page)=self.call("experimentalFeature/list",json!({"limit":100,"cursor":cursor})).await else{break};
            features.extend(page["data"].as_array().into_iter().flatten().cloned());
            cursor=page["nextCursor"].clone();if cursor.is_null(){break;}
        }
        let auto=features.iter().any(|f|(f["name"]=="auto_review"||f["name"]=="guardian_approval")&&f["enabled"]==true);
        let options=if let Ok(requirements)=requirements{mapping::permission_options(&profiles,&requirements["requirements"],auto)}else{vec![]};
        let _=self.hub.apply(runtime,root,vec![Event::Permissions{value:json!({"current":mapping::permission_current(response),"options":options})}]);
    }

    async fn refresh_queue(&self,runtime:&str,root:&str){
        let mut items=vec![];let mut cursor=Value::Null;
        for _ in 0..16{
            let Ok(page)=self.call("thread/queue/list",json!({"threadId":root,"cursor":cursor,"limit":100})).await else{return};
            items.extend(page["data"].as_array().into_iter().flatten().map(|entry|json!({"id":entry["id"],"text":entry["input"].as_array().into_iter().flatten().filter_map(|i|i["text"].as_str()).collect::<Vec<_>>().join("\n")})));
            cursor=page["nextCursor"].clone();if cursor.is_null(){break;}
        }
        let _=self.hub.apply(runtime,root,vec![Event::Queue{items}]);
    }

    async fn respond(&self,runtime:&str,root:&str,id:&str,response:&Value)->Result<(),String>{
        let interaction=self.hub.snapshot(runtime,false)?.interactions.into_iter().find(|i|i.id==id).ok_or("交互已处理或失效")?;
        if interaction.kind=="asyncQuestion"{
            let text=mapping::async_reply(&interaction,response)?;
            let thread=if interaction.agent_id.is_empty(){root}else{&interaction.agent_id};
            self.call("turn/start",json!({"threadId":thread,"input":[{"type":"text","text":text,"text_elements":[]}]})).await?;
            self.hub.apply(runtime,root,vec![Event::Resolved{id:id.into()}])?;
            return Ok(());
        }
        let (tx,rx)=oneshot::channel();
        let (native_id,result,reply)={
            let mut pending=self.approvals.lock().unwrap();
            let request=pending.get_mut(id).ok_or("交互已处理或失效")?;
            if request.sent{return Err("已有回复正在确认".into())}
            let result=mapping::response(&request.interaction,&request.params,response)?;
            request.sent=true;request.waiter=Some(tx);
            (request.native_id.clone(),result,request.reply.clone())
        };
        reply.send(json!({"id":native_id,"result":result})).await.map_err(|_|"Codex 后端已断开")?;
        tokio::time::timeout(std::time::Duration::from_secs(8),rx).await.map_err(|_|"回答结果尚未确认，请核对原生终端")?.map_err(|_|"交互已失效或连接已断开".into())
    }

    fn task_state(&self,runtime:&str,agent:&str,state:&str,turn:&str,message:&str)->AgentTask{
        let mut task=self.hub.snapshot(runtime,false).ok().and_then(|s|s.tasks.into_iter().find(|t|t.id==agent)).unwrap_or_else(||AgentTask{id:agent.into(),title:"子 Agent".into(),..Default::default()});
        task.state=state.into();task.turn_id=turn.into();task.message=message.chars().take(2000).collect();
        if task.kind.is_empty(){task.kind="agent".into();}task
    }

    fn attach_child(self:&Arc<Self>,runtime:String,root:String,child:String){
        if self.bindings.lock().unwrap().contains_key(&child){return}
        if self.bindings.lock().unwrap().values().filter(|(_,parent)|parent==&root).count()>=65{return}
        self.bindings.lock().unwrap().insert(child.clone(),(runtime.clone(),root.clone()));
        let client=self.clone();
        tokio::spawn(async move{
            let mut error=None;
            // 创建广播可早于子线程元数据落盘；只重试明确的短暂空记录，保持来源绑定接收期间事件。
            for attempt in 0..35{
                if !client.hub.is_alive(&runtime)||!client.is_current(&runtime,&root){return;}
                match client.call("thread/resume",json!({"threadId":child,"excludeTurns":true})).await{
                    Ok(response)=>{
                        error=None;
                        let state=match response["thread"]["status"]["type"].as_str(){Some("idle")=>"idle",Some("active")=>"running",Some("systemError")=>"failed",_=>"unknown"};
                        let task=client.task_state(&runtime,&child,state,"","");
                        let _=client.hub.apply(&runtime,&root,vec![Event::Task{task}]);break;
                    }
                    Err(message)=>{
                        let transient=message.contains("rollout")&&message.contains("is empty");
                        error=Some(message);
                        if !transient{break;}
                        tokio::time::sleep(std::time::Duration::from_millis(200*(attempt+1).min(5))).await;
                    }
                }
            }
            if let Some(error)=error{
                let task=client.task_state(&runtime,&child,"unknown","",&format!("子任务内容暂不可用：{error}"));
                let _=client.hub.apply(&runtime,&root,vec![Event::Task{task}]);
            }
            client.refresh_child(&runtime,&root,&child).await;
        });
    }

    async fn refresh_child(&self,runtime:&str,root:&str,child:&str){
        if let Ok(history)=self.call("thread/items/list",json!({"threadId":child,"limit":200,"sortDirection":"desc"})).await{
            let mut items:Vec<_>=history["data"].as_array().into_iter().flatten().filter_map(|r|mapping::scoped_item(&r["item"],r["turnId"].as_str().unwrap_or_default(),child)).collect();
            items.reverse();let _=self.hub.apply(runtime,root,vec![Event::TaskItems{agent_id:child.into(),items}]);
        }
    }

    fn track_collaboration(self:&Arc<Self>,runtime:&str,root:&str,sender:&str,item:&Value,events:&mut Vec<Event>){
        let mut children=vec![];
        if item["type"]=="subAgentActivity"{
            if let Some(id)=item["agentThreadId"].as_str(){
                let state=match item["kind"].as_str(){Some("completed")=>"completed",Some("interrupted")=>"interrupted",_=>"running"};
                let mut task=self.task_state(runtime,id,state,"","");
                task.parent_id=if sender==root{String::new()}else{sender.into()};
                task.title=item["agentPath"].as_str().unwrap_or("子 Agent").into();
                task.model=item["model"].as_str().unwrap_or_default().into();
                events.push(Event::Task{task});children.push(id.to_string());
            }
        }else if item["type"]=="collabAgentToolCall"{
            for id in item["receiverThreadIds"].as_array().into_iter().flatten().filter_map(Value::as_str){
                let native=&item["agentsStates"][id];
                let state=match native["status"].as_str(){Some("pendingInit")=>"pending",Some("completed")=>"completed",Some("errored")=>"failed",Some("shutdown")=>"killed",Some("notFound")=>"unknown",Some(s)=>s,None=>"pending"};
                let mut task=self.task_state(runtime,id,state,"",native["message"].as_str().unwrap_or_default());
                if task.title=="子 Agent"{task.title=item["prompt"].as_str().unwrap_or("子 Agent").chars().take(120).collect();}
                if task.model.is_empty(){task.model=item["model"].as_str().unwrap_or_default().into();}
                task.parent_id=if sender==root{String::new()}else{sender.into()};
                events.push(Event::Task{task});children.push(id.to_string());
            }
        }
        for child in children{if child!=root&&child!=sender{self.attach_child(runtime.into(),root.into(),child);}}
    }

    fn async_questions(&self,thread:&str,turn:&str,agent:&str,item:&Value,events:&mut Vec<Event>){
        let message=item["id"].as_str().unwrap_or_default();
        for (index,q) in item["questions"].as_array().into_iter().flatten().enumerate(){
            let qid=json!(["request_user_input_async",message,index]).to_string();
            let key=format!("{thread}:{qid}");
            {
                let mut seen=self.seen_async.lock().unwrap();
                if qid.len()>512||seen.len()>=8192||!seen.insert(key){continue;}
            }
            let mut questions=mapping::questions(&json!([q]));questions[0]["id"]=json!(qid);
            events.push(Event::Interaction{interaction:Interaction{id:format!("{thread}:async:{message}:{index}"),kind:"asyncQuestion".into(),title:"可随时回答".into(),detail:String::new(),agent_id:agent.into(),turn_id:turn.into(),blocking:false,data:json!({"questions":questions})}});
        }
    }

    fn resolve_async_answers(&self,thread:&str,item:&Value,events:&mut Vec<Event>){
        let Some((runtime,_))=self.bindings.lock().unwrap().get(thread).cloned() else{return};
        let Ok(session)=self.hub.snapshot(&runtime,false) else{return};
        for content in item["content"].as_array().into_iter().flatten(){
            let text=content["text"].as_str().unwrap_or_default();
            let Some(body)=text.strip_prefix("<send_user_message_question_reply>").and_then(|t|t.strip_suffix("</send_user_message_question_reply>")) else{continue};
            let Ok(replies)=serde_json::from_str::<Value>(body) else{continue};
            for reply in replies.as_array().into_iter().flatten(){
                for interaction in &session.interactions{
                    if interaction.kind=="asyncQuestion" && interaction.data["questions"].as_array().is_some_and(|qs|qs.iter().any(|q|q["id"]==reply["questionItemId"])){
                        events.push(Event::Resolved{id:interaction.id.clone()});
                    }
                }
            }
        }
    }
}

fn map_history(entries: &[Value]) -> Vec<Item> {
    entries.iter().rev().filter_map(|entry| item(&entry["item"], entry["turnId"].as_str().unwrap_or_default())).collect()
}



#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn history_page_uses_an_exclusive_anchor_and_continues_the_native_cursor() {
        let (client, mut outgoing, _) = fixture();
        let worker = {
            let client = client.clone();
            tokio::spawn(async move {
                let (rows, cursor) = client.history_page("root", Some("second"), None, 60).await.unwrap();
                assert_eq!(rows.iter().map(|item|item.id.as_str()).collect::<Vec<_>>(), ["first"]);
                assert_eq!(cursor.as_deref(), Some("native-page-2"));
                client.history_page("root", None, cursor.as_deref(), 60).await.unwrap()
            })
        };
        for (cursor, ids, next) in [
            (Value::Null, vec!["third", "second", "first"], json!("native-page-2")),
            (json!("native-page-2"), vec!["older"], Value::Null)
        ] {
            let request = outgoing.recv().await.unwrap();
            assert_eq!(request["method"], "thread/items/list");
            assert_eq!(request["params"]["cursor"], cursor);
            assert_eq!(request["params"]["threadId"], "root");
            let data = ids.iter().map(|id|json!({"item":{"id":id,"type":"agentMessage"}})).collect::<Vec<_>>();
            client.waiters.lock().unwrap().remove(&request["id"].as_u64().unwrap()).unwrap()
                .send(Ok(json!({"data":data,"nextCursor":next}))).unwrap();
        }
        let (older, cursor) = worker.await.unwrap();
        assert_eq!(older[0].id, "older");
        assert!(cursor.is_none());
    }

    #[tokio::test]
    async fn history_follows_cursors_retains_latest_records_and_surfaces_failures() {
        let(client,mut rx,runtime)=fixture();
        let worker=client.clone();let owner=runtime.clone();let refresh=tokio::spawn(async move{worker.refresh(&owner,"root").await});
        for page in 0..4 {
            let wire=rx.recv().await.unwrap();assert_eq!(wire["method"],"thread/items/list");
            assert_eq!(wire["params"]["cursor"],if page==0{Value::Null}else{json!(page.to_string())});
            let entries=(0..200).map(|index|{let offset=999-page*200-index;json!({"turnId":"turn","item":{"id":format!("item-{offset}"),"type":"agentMessage","text":format!("history-{offset}")}})}).collect::<Vec<_>>();
            client.waiters.lock().unwrap().remove(&wire["id"].as_u64().unwrap()).unwrap().send(Ok(json!({"data":entries,"nextCursor":(page+1).to_string()}))).unwrap();
        }
        refresh.await.unwrap();let session=client.hub.snapshot(&runtime,false).unwrap();assert_eq!(session.items.len(),800);assert_eq!(session.items[0].text,"history-200");assert_eq!(session.items[799].text,"history-999");assert_eq!(session.metadata["history"]["hasMore"],true);assert!(rx.try_recv().is_err());
        let worker=client.clone();let owner=runtime.clone();let refresh=tokio::spawn(async move{worker.refresh(&owner,"root").await});
        let wire=rx.recv().await.unwrap();client.waiters.lock().unwrap().remove(&wire["id"].as_u64().unwrap()).unwrap().send(Err("history unavailable".into())).unwrap();
        refresh.await.unwrap();let session=client.hub.snapshot(&runtime,false).unwrap();assert_eq!(session.items.len(),800);assert!(session.error.unwrap().contains("历史记录加载失败"));
    }

    #[tokio::test]
    async fn history_subscription_cannot_erase_the_live_first_turn_even_without_a_new_delta() {
        let(client,mut rx,runtime)=fixture();
        client.notification(json!({"method":"turn/started","params":{"threadId":"root","turn":{"id":"turn","status":"inProgress"}}}));
        client.notification(json!({"method":"item/agentMessage/delta","params":{"threadId":"root","turnId":"turn","itemId":"first","delta":"first chunk"}}));
        let worker=client.clone();let owner=runtime.clone();
        let refresh=tokio::spawn(async move {worker.refresh(&owner,"root").await});
        let wire=rx.recv().await.unwrap();
        client.waiters.lock().unwrap().remove(&wire["id"].as_u64().unwrap()).unwrap().send(Ok(json!({"data":[],"nextCursor":null}))).unwrap();
        refresh.await.unwrap();
        let session=client.hub.snapshot(&runtime,false).unwrap();
        assert_eq!(session.state,"running");assert_eq!(session.items[0].text,"first chunk");
        client.notification(json!({"method":"item/agentMessage/delta","params":{"threadId":"root","turnId":"turn","itemId":"first","delta":" tail"}}));
        assert_eq!(client.hub.snapshot(&runtime,false).unwrap().items[0].text,"first chunk tail");
    }

    #[tokio::test]
    async fn native_resume_and_new_rebind_web_input_without_crossing_other_terminals() {
        let hub=Arc::new(super::super::hub::Hub::default());let(runtime,token)=hub.register("codex",1,2,"D:/isolated".into());
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let endpoint=format!("ws://{}",listener.local_addr().unwrap());
        let observed=Arc::new(Mutex::new(Vec::<Value>::new()));let requests=observed.clone();
        tokio::spawn(async move {
            while let Ok((socket,_))=listener.accept().await {
                let requests=requests.clone();
                tokio::spawn(async move {
                    let mut socket=tokio_tungstenite::accept_async(socket).await.unwrap();
                    while let Some(Ok(Message::Text(text)))=socket.next().await {
                        let request:Value=serde_json::from_str(&text).unwrap();requests.lock().unwrap().push(request.clone());
                        if request.get("id").is_none(){continue;}
                        let thread=request["params"]["threadId"].as_str().unwrap_or("new-thread");
                        if thread=="missing" {
                            let _=socket.send(Message::Text(json!({"id":request["id"],"error":{"code":-32600,"message":"missing session"}}).to_string().into())).await;
                            continue;
                        }
                        let response=match request["method"].as_str().unwrap_or_default(){
                            "thread/resume"|"thread/start"|"thread/fork"=>json!({"thread":{"id":if request["method"]=="thread/fork"{"forked"}else{thread},"path":"D:/isolated/history","cwd":"D:/isolated"},"model":"mock","cwd":"D:/isolated"}),
                            "thread/items/list"=>json!({"data":[{"turnId":"turn","item":{"id":format!("{thread}-history"),"type":"userMessage","content":[{"text":format!("history for {thread}")}]}}]}),
                            _=>json!({"data":[]}),
                        };
                        if socket.send(Message::Text(json!({"id":request["id"],"result":response}).to_string().into())).await.is_err(){break;}
                    }
                });
            }
        });
        let client=Client::connect(&endpoint,"upstream-token",hub.clone()).await.unwrap();
        client.bind(&runtime,"original",&json!({"model":"mock"})).await.unwrap();hub.share(&runtime,2,true,true).unwrap();
        let(other,other_token)=hub.register("codex",2,2,"D:/isolated".into());client.bind(&other,"other-thread",&json!({"model":"mock"})).await.unwrap();
        let endpoint=super::super::codex_proxy::start(&runtime,&endpoint,"upstream-token",client.clone(),hub.clone()).await.unwrap();
        for (bearer,origin) in [(&other_token,None),(&token,Some("http://foreign.example"))] {
            let mut request=endpoint.as_str().into_client_request().unwrap();request.headers_mut().insert("authorization",HeaderValue::from_str(&format!("Bearer {bearer}")).unwrap());
            if let Some(origin)=origin{request.headers_mut().insert("origin",HeaderValue::from_str(origin).unwrap());}
            assert!(tokio_tungstenite::connect_async(request).await.is_err());
        }
        let mut request=endpoint.as_str().into_client_request().unwrap();request.headers_mut().insert("authorization",HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
        let(mut native,_)=tokio_tungstenite::connect_async(request).await.unwrap();
        for (index,method,target) in [(1,"thread/read","preview"),(2,"thread/resume","resumed"),(3,"thread/start","new-thread")] {
            native.send(Message::Text(json!({"id":index,"method":method,"params":{"threadId":target}}).to_string().into())).await.unwrap();
            let message=tokio::time::timeout(std::time::Duration::from_secs(3),native.next()).await.unwrap().unwrap().unwrap();
            let response:Value=serde_json::from_str(message.to_text().unwrap()).unwrap();assert!(response.get("error").is_none(),"{response}");
            if method=="thread/read"{assert_eq!(hub.snapshot(&runtime,false).unwrap().session_id,"original");continue;}
            let current=hub.snapshot(&runtime,true).unwrap();assert_eq!(current.session_id,target);
            if method=="thread/resume" {
                tokio::time::timeout(Duration::from_secs(3),async {loop {
                    if hub.snapshot(&runtime,false).unwrap().items.iter().any(|item|item.text==format!("history for {target}")){break;}
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }}).await.unwrap();
            } else {assert!(current.items.is_empty());}
            let command=Command{id:format!("web-{index}"),runtime_id:runtime.clone(),generation:2,session_id:target.into(),settings_revision:None,action:Action::SendText{text:format!("input-{index}")}};
            hub.submit(command,true).unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(2),async{loop{if observed.lock().unwrap().iter().any(|request|request["method"]=="turn/start"&&request["params"]["threadId"]==target){break;}tokio::time::sleep(std::time::Duration::from_millis(20)).await;}}).await.unwrap();
            assert_eq!(hub.snapshot(&other,false).unwrap().session_id,"other-thread");
        }
        native.send(Message::Text(json!({"id":4,"method":"thread/resume","params":{"threadId":"other-thread"}}).to_string().into())).await.unwrap();
        let response:Value=serde_json::from_str(native.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();assert!(response.get("error").is_some());
        assert_eq!(hub.snapshot(&runtime,false).unwrap().session_id,"new-thread");
        native.send(Message::Text(json!({"id":5,"method":"thread/fork","params":{"threadId":"new-thread"}}).to_string().into())).await.unwrap();
        let response:Value=serde_json::from_str(native.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();assert!(response.get("error").is_none());
        assert_eq!(hub.snapshot(&runtime,false).unwrap().session_id,"forked");
        native.send(Message::Text(json!({"id":6,"method":"thread/resume","params":{"threadId":"missing"}}).to_string().into())).await.unwrap();
        let response:Value=serde_json::from_str(native.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();assert_eq!(response["error"]["message"],"missing session");
        assert_eq!(hub.snapshot(&runtime,false).unwrap().state,"connecting");
        native.send(Message::Text(json!({"id":7,"method":"thread/resume","params":{"threadId":"forked"}}).to_string().into())).await.unwrap();
        let response:Value=serde_json::from_str(native.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();assert!(response.get("error").is_none());
        assert_eq!(hub.snapshot(&runtime,false).unwrap().state,"idle");
        let mut stale=Command{id:"stale".into(),runtime_id:runtime.clone(),generation:2,session_id:"original".into(),settings_revision:None,action:Action::SendText{text:"stale".into()}};
        assert!(hub.submit(stale.clone(),true).is_err());stale.session_id="new-thread".into();assert!(client.execute("original",&stale).await.is_err());
        native.close(None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2),async {loop {
            if hub.snapshot(&runtime,false).unwrap().state=="offline" {break;}
            tokio::time::sleep(Duration::from_millis(20)).await;
        }}).await.unwrap();
        let mut request=endpoint.as_str().into_client_request().unwrap();request.headers_mut().insert("authorization",HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
        let(mut reconnected,_)=tokio_tungstenite::connect_async(request).await.unwrap();
        reconnected.send(Message::Text(json!({"id":1,"method":"thread/resume","params":{"threadId":"forked"}}).to_string().into())).await.unwrap();
        let response:Value=serde_json::from_str(reconnected.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();assert!(response.get("error").is_none());
        assert_eq!(hub.snapshot(&runtime,false).unwrap().state,"idle");
        assert_eq!(hub.snapshot(&runtime,false).unwrap().session_id,"forked");
        assert!(!observed.lock().unwrap().iter().any(|request|request["method"]=="thread/name/set"));
        hub.finish(&runtime);hub.finish(&other);
    }
    fn fixture()->(Arc<Client>,mpsc::Receiver<Value>,String){
        let hub=Arc::new(super::super::hub::Hub::default());
        let(runtime,_)=hub.register("codex",1,2,"D:/isolated".into());
        hub.apply(&runtime,"root",vec![Event::Ready{session_id:"root".into(),model:"mock".into(),models:vec![],capabilities:Capabilities{send:true,approvals:true,..Default::default()}}]).unwrap();
        let(tx,rx)=mpsc::channel(32);
        let client=Arc::new(Client{tx,waiters:Default::default(),next:AtomicU64::new(1),bindings:Default::default(),approvals:Default::default(),seen_async:Default::default(),gates:Default::default(),hub,
            connected:AtomicBool::new(true),native:Default::default(),next_peer:AtomicU64::new(1)});
        client.bindings.lock().unwrap().insert("root".into(),(runtime.clone(),"root".into()));
        (client,rx,runtime)
    }

    #[tokio::test]
    async fn native_proxy_owns_live_events_and_approval_responses_without_duplicate_streams() {
        let(client,mut direct,runtime)=fixture();
        let(tx,mut native)=mpsc::channel(16);
        let peer=client.native_open(&runtime,tx);
        client.native.lock().unwrap().get_mut(&runtime).unwrap().thread="root".into();
        let delta=json!({"method":"item/agentMessage/delta","params":{"threadId":"root","turnId":"turn","itemId":"message","delta":"one"}});
        client.native_notification(&runtime,peer,delta.clone());
        client.notification(delta);
        assert_eq!(client.hub.snapshot(&runtime,false).unwrap().items[0].text,"one");
        let request=json!({"id":77,"method":"item/commandExecution/requestApproval","params":{"threadId":"root","turnId":"turn","availableDecisions":["accept","cancel"]}});
        client.native_notification(&runtime,peer,request.clone());
        client.notification(request);
        assert_eq!(client.hub.snapshot(&runtime,false).unwrap().interactions.len(),1);
        let worker=client.clone();let copy=runtime.clone();
        let response=tokio::spawn(async move {worker.respond(&copy,"root","root:77",&json!({"decision":"accept"})).await});
        let wire=native.recv().await.unwrap();assert_eq!(wire,json!({"id":77,"result":{"decision":"accept"}}));
        assert!(direct.try_recv().is_err());
        client.native_notification(&runtime,peer,json!({"method":"serverRequest/resolved","params":{"threadId":"root","requestId":77}}));
        assert!(response.await.unwrap().is_ok());
        let(tx,_next)=mpsc::channel(16);let next=client.native_open(&runtime,tx);
        client.native.lock().unwrap().get_mut(&runtime).unwrap().thread="root".into();
        client.native_closed(&runtime,peer);
        client.native_notification(&runtime,peer,json!({"method":"item/agentMessage/delta","params":{"threadId":"root","itemId":"message","delta":"stale"}}));
        assert_eq!(client.hub.snapshot(&runtime,false).unwrap().items[0].text,"one");
        assert!(client.native_live(&runtime,next));
        client.native_closed(&runtime,next);
        assert_eq!(client.hub.snapshot(&runtime,false).unwrap().state,"offline");
    }
    #[tokio::test]
    async fn all_native_items_keep_content_and_dynamic_tool_callbacks_fail_without_hanging() {
        for kind in ["userMessage","hookPrompt","agentMessage","functionCallOutput","plan","reasoning","commandExecution","fileChange","mcpToolCall","dynamicToolCall","collabAgentToolCall","subAgentActivity","webSearch","imageView","sleep","imageGeneration","enteredReviewMode","exitedReviewMode","contextCompaction"] {
            let mapped=item(&json!({"id":"item","type":kind,"content":[],"changes":[{"path":"a"}],"startedAtMs":100,"completedAtMs":200}),"turn").unwrap();
            assert_eq!(mapped.data["type"],kind);assert_eq!(mapped.data["startedAtMs"],100);
        }
        let(client,mut rx,runtime)=fixture();
        client.notification(json!({"id":9,"method":"item/tool/call","params":{"threadId":"root","turnId":"turn","tool":"unknown"}}));
        let wire=rx.recv().await.unwrap();assert_eq!(wire["result"]["success"],false);assert!(client.hub.snapshot(&runtime,false).unwrap().interactions.is_empty());
    }
    #[tokio::test]
    async fn async_item_identity_deduplicates_and_another_clients_answer_closes_the_card(){
        let(client,_rx,runtime)=fixture();
        let item=json!({"type":"agentMessage","id":"async-item","delivery":"async","text":"","questions":[{"title":"Pick?","options":["A","B"]}]});
        client.notification(json!({"method":"item/started","params":{"threadId":"root","turnId":"turn","item":item}}));
        let s=client.hub.snapshot(&runtime,false).unwrap();assert_eq!(s.interactions.len(),1);assert!(!s.interactions[0].blocking);
        client.notification(json!({"method":"turn/completed","params":{"threadId":"root","turn":{"id":"turn","status":"completed"}}}));
        assert_eq!(client.hub.snapshot(&runtime,false).unwrap().interactions.len(),1);
        client.notification(json!({"method":"turn/started","params":{"threadId":"root","turn":{"id":"followup","status":"inProgress"}}}));
        assert_eq!(client.hub.snapshot(&runtime,false).unwrap().interactions.len(),1);
        client.hub.disconnect(&runtime);
        assert_eq!(client.hub.snapshot(&runtime,false).unwrap().interactions.len(),1);
        client.hub.apply(&runtime,"root",vec![Event::State{state:"running".into(),turn_id:"turn".into()}]).unwrap();
        let qid=s.interactions[0].data["questions"][0]["id"].as_str().unwrap();
        let text=mapping::async_reply(&s.interactions[0],&json!({"answers":{qid:["B"]}})).unwrap();
        client.notification(json!({"method":"item/completed","params":{"threadId":"root","turnId":"turn","item":{"type":"userMessage","id":"answer","content":[{"type":"text","text":text}]}}}));
        client.notification(json!({"method":"item/completed","params":{"threadId":"root","turnId":"turn","item":item}}));
        assert!(client.hub.snapshot(&runtime,false).unwrap().interactions.is_empty());
    }
    #[tokio::test]
    async fn child_question_response_keeps_the_native_request_and_resolution_identity(){
        let(client,mut rx,runtime)=fixture();
        client.bindings.lock().unwrap().insert("child".into(),(runtime.clone(),"root".into()));
        client.notification(json!({"id":77,"method":"item/tool/requestUserInput","params":{"threadId":"child","turnId":"child-turn","questions":[{"id":"q","question":"Pick?","options":[{"label":"A"}]}]}}));
        let s=client.hub.snapshot(&runtime,false).unwrap();let request=s.interactions[0].clone();
        assert_eq!(request.agent_id,"child");assert_eq!(s.state,"idle");
        let child=client.clone();let id=request.id.clone();let runtime_copy=runtime.clone();
        let response=tokio::spawn(async move{child.respond(&runtime_copy,"root",&id,&json!({"answers":{"q":["A"]}})).await});
        let wire=rx.recv().await.unwrap();assert_eq!(wire["id"],77);assert_eq!(wire["result"],json!({"answers":{"q":{"answers":["A"]}}}));
        client.notification(json!({"method":"serverRequest/resolved","params":{"threadId":"child","requestId":77}}));
        assert!(response.await.unwrap().is_ok());assert!(client.hub.snapshot(&runtime,false).unwrap().interactions.is_empty());
    }
    fn block_error()->Value {
        json!({"codexErrorInfo":"misalignmentPolicyViolation","message":"This request was blocked by our safety systems. Reason: Potentially unintended activity.","misalignment":{"detailedExplanation":"Review this detected action before continuing.","steer":{"message":"Continue within the requested scope only."},"reviewTarget":"opaque"}})
    }
    fn block_notification(client:&Arc<Client>,error:Value) {
        client.notification(json!({"method":"error","params":{"threadId":"root","turnId":"turn","willRetry":false,"error":error}}));
    }
    fn continuation(client:&Client,runtime:&str,id:&str)->Command {
        let s=client.hub.snapshot(runtime,false).unwrap();
        Command{id:id.into(),runtime_id:runtime.into(),generation:2,session_id:"root".into(),settings_revision:None,
            action:Action::ContinueBlocked{turn_id:"turn".into(),review_id:s.activity["reviewId"].as_str().unwrap().into()}}
    }
    #[tokio::test]
    async fn live_safety_review_survives_terminal_duplicates_and_continues_once_with_native_input() {
        let(client,mut rx,runtime)=fixture();client.hub.share(&runtime,2,true,true).unwrap();
        client.notification(json!({"method":"turn/started","params":{"threadId":"root","turn":{"id":"turn","status":"inProgress"}}}));
        block_notification(&client,block_error());
        let first=client.hub.snapshot(&runtime,false).unwrap();assert_eq!(first.state,"blocked");
        let mut duplicate=block_error();duplicate.as_object_mut().unwrap().remove("misalignment");
        client.notification(json!({"method":"turn/completed","params":{"threadId":"root","turn":{"id":"turn","status":"failed","error":duplicate}}}));
        let completed=client.hub.snapshot(&runtime,false).unwrap();
        assert_eq!(completed.activity["reviewId"],first.activity["reviewId"]);
        assert!(completed.turns[0]["error"].get("misalignment").is_none());
        let a=continuation(&client,&runtime,"continue-a");
        client.hub.submit(a.clone(),true).unwrap();client.hub.submit(a.clone(),true).unwrap();
        assert_eq!(client.hub.commands(&runtime).len(),1);
        let worker=client.clone();let copy=a.clone();let dispatch=tokio::spawn(async move{worker.execute("root",&copy).await});
        let wire=rx.recv().await.unwrap();assert_eq!(wire["method"],"turn/start");
        assert_eq!(wire["params"]["threadId"],"root");assert_eq!(wire["params"]["input"][0]["text"],block_error()["misalignment"]["steer"]["message"]);
        assert!(wire["params"]["responsesapiClientMetadata"]["misalignment_override"].is_string());
        let mut b=a.clone();b.id="continue-b".into();assert!(client.hub.submit(b,true).is_err());
        let async_request=Interaction{id:"old-question".into(),kind:"asyncQuestion".into(),blocking:false,data:json!({"questions":[{"id":"q"}]}),..Default::default()};
        client.hub.apply(&runtime,"root",vec![Event::Interaction{interaction:async_request}]).unwrap();
        let mut bypass=a.clone();bypass.id="old-answer".into();bypass.action=Action::RespondInteraction{request_id:"old-question".into(),response:json!({"answers":{"q":["continue"]}})};
        assert!(client.hub.submit(bypass,true).is_err());
        let id=wire["id"].as_u64().unwrap();client.waiters.lock().unwrap().remove(&id).unwrap().send(Ok(json!({"turn":{"id":"new-turn","status":"inProgress"}}))).unwrap();
        assert!(dispatch.await.unwrap().is_ok());assert_eq!(client.hub.snapshot(&runtime,false).unwrap().state,"blocked");
        client.notification(json!({"method":"turn/started","params":{"threadId":"root","turn":{"id":"new-turn","status":"inProgress"}}}));
        block_notification(&client,block_error());
        let current=client.hub.snapshot(&runtime,false).unwrap();assert_eq!(current.state,"running");assert!(current.activity["reviewId"].is_null());
    }
    #[tokio::test]
    async fn withdrawn_findings_revoke_queued_confirmation_and_rpc_rejections_require_fresh_review() {
        let(client,mut rx,runtime)=fixture();client.hub.share(&runtime,2,true,true).unwrap();block_notification(&client,block_error());
        let stale=continuation(&client,&runtime,"stale");client.hub.submit(stale.clone(),true).unwrap();client.hub.commands(&runtime);
        let mut withdrawn=block_error();withdrawn["misalignment"]["detailedExplanation"]=Value::Null;block_notification(&client,withdrawn);
        assert!(client.execute("root",&stale).await.is_err());assert!(rx.try_recv().is_err());
        block_notification(&client,block_error());let valid=continuation(&client,&runtime,"valid");client.hub.submit(valid.clone(),true).unwrap();client.hub.commands(&runtime);
        let old_review=client.hub.snapshot(&runtime,false).unwrap().activity["reviewId"].clone();
        let worker=client.clone();let copy=valid.clone();let dispatch=tokio::spawn(async move{worker.execute("root",&copy).await});
        let wire=rx.recv().await.unwrap();
        client.waiters.lock().unwrap().remove(&wire["id"].as_u64().unwrap()).unwrap().send(Err(json!({"code":-32000,"message":"private steer should not reach the browser"}).to_string())).unwrap();
        let result=dispatch.await.unwrap().unwrap_err();assert!(!result.contains("private steer"));
        let current=client.hub.snapshot(&runtime,false).unwrap();assert_eq!(current.state,"blocked");assert_ne!(current.activity["reviewId"],old_review);
        assert_eq!(current.activity["continuationStatus"],"rejected");
        let mut missing=block_error();missing.as_object_mut().unwrap().remove("misalignment");block_notification(&client,missing);
        assert_eq!(client.hub.snapshot(&runtime,false).unwrap().activity["reviewId"],current.activity["reviewId"]);
    }
    #[test]
    fn history_only_blocks_and_native_disconnect_cannot_recreate_continuation_materials() {
        let(client,_rx,runtime)=fixture();block_notification(&client,block_error());
        let original=client.hub.snapshot(&runtime,false).unwrap();let mut action=continuation(&client,&runtime,"readonly");
        assert!(client.hub.submit(action.clone(),true).is_err());client.hub.share(&runtime,2,true,true).unwrap();
        client.hub.disconnect(&runtime);let offline=client.hub.snapshot(&runtime,false).unwrap();assert!(offline.activity["details"].is_null());assert!(offline.activity["reviewId"].is_null());
        let (_,history)=mapping::terminal_state(&json!({"id":"turn","status":"failed","error":block_error()}));
        client.hub.apply(&runtime,"root",vec![Event::Activity{value:history},Event::State{state:"blocked".into(),turn_id:String::new()}]).unwrap();
        if let Action::ContinueBlocked{ref mut review_id,..}=action.action{*review_id=original.activity["reviewId"].as_str().unwrap().into();}
        assert!(client.hub.submit(action,true).is_err());
    }
    #[tokio::test]
    async fn unknown_continuation_result_never_reenables_retry_and_terminal_blocks_close_old_async_questions() {
        let(client,mut rx,runtime)=fixture();client.hub.share(&runtime,2,true,true).unwrap();
        block_notification(&client,block_error());
        let request=Interaction{id:"async".into(),turn_id:"turn".into(),kind:"asyncQuestion".into(),blocking:false,data:json!({"questions":[{"id":"q"}]}),..Default::default()};
        client.hub.apply(&runtime,"root",vec![Event::Interaction{interaction:request}]).unwrap();
        client.notification(json!({"method":"turn/completed","params":{"threadId":"root","turn":{"id":"turn","status":"failed","error":{"codexErrorInfo":"misalignmentPolicyViolation","message":"Blocked"}}}}));
        assert!(client.hub.snapshot(&runtime,false).unwrap().interactions.is_empty());
        let action=continuation(&client,&runtime,"unknown-result");client.hub.submit(action.clone(),true).unwrap();client.hub.commands(&runtime);
        let worker=client.clone();let copy=action.clone();let dispatch=tokio::spawn(async move{worker.execute("root",&copy).await});
        let wire=rx.recv().await.unwrap();client.waiters.lock().unwrap().remove(&wire["id"].as_u64().unwrap()).unwrap().send(Err("Codex operation result unknown".into())).unwrap();
        assert!(dispatch.await.unwrap().unwrap_err().contains("结果尚未确认"));
        let mut retry=action;retry.id="retry".into();assert!(client.hub.submit(retry,true).is_err());
        assert_eq!(client.hub.snapshot(&runtime,false).unwrap().activity["continuationStatus"],"submitted");
    }
}
