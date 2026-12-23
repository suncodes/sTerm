//! 当前 Shell 进程内的 Agent 包装与生命周期，不改写用户配置。
use super::{hub::{Hub, SharedHub}, launcher, State};
use crate::tunnel_process::{Job, ProcessExit};
use axum::{extract::{ConnectInfo, DefaultBodyLimit, Path, State as AxumState}, http::{HeaderMap, StatusCode}, routing::post, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashMap, fs, net::{Ipv4Addr, SocketAddr}, path::PathBuf, sync::{Arc, Mutex}};
use tauri::{AppHandle, Manager};

#[derive(Default)]
pub struct ShellState {
    service: tokio::sync::Mutex<Option<Service>>,
    bindings: Arc<Mutex<HashMap<String, Binding>>>,
    owned: Arc<Mutex<HashMap<String, NativeProcess>>>,
}
struct Service { address: String, shutdown: Arc<tokio::sync::Notify> }
impl Drop for Service { fn drop(&mut self) { self.shutdown.notify_one(); } }
#[derive(Clone)]
struct Binding { tab: u32, generation: u32, token: String, launch: Arc<tokio::sync::Mutex<()>> }
struct NativeProcess { tab: u32, generation: u32, program: PathBuf, running: Option<RunningProcess> }
struct RunningProcess { job: Job, exit: ProcessExit }

impl RunningProcess {
    fn start(pid: u32, parent: u32, program: &std::path::Path) -> Result<(Self, tokio::sync::oneshot::Receiver<()>), String> {
        let job = Job::new()?;
        let process = job.assign_native_child(pid, parent, program)?;
        let (exit, exited) = ProcessExit::watch(process)?;
        Ok((Self { job, exit }, exited))
    }
}

fn finish_owned(owned: &mut HashMap<String, NativeProcess>, hub: &Hub, runtime: &str) {
    if let Some(process) = owned.remove(runtime) {
        hub.finish(runtime);
        drop(process);
    }
}

pub struct Bootstrap { pub script: PathBuf, pub address: String, pub token: String }
#[derive(Deserialize)]
struct LaunchRequest { agent: String, cwd: String, args: Vec<String>, program: Option<PathBuf> }
#[derive(Deserialize)]
#[serde(rename_all="camelCase")]
struct Started { runtime_id: String, pid: u32 }
#[derive(Deserialize)]
#[serde(rename_all="camelCase")]
struct Finished { runtime_id: String }

pub fn enabled(app: &AppHandle) -> bool {
    crate::app_dirs::directory(app,"data").ok().and_then(|dir| fs::read(dir.join("agent-access.json")).ok())
        .and_then(|value|serde_json::from_slice::<Value>(&value).ok()).and_then(|v|v["enabled"].as_bool()).unwrap_or(true)
}
#[tauri::command]
pub fn agent_access_status(app: AppHandle) -> Value { json!({"enabled":enabled(&app),"shells":["pwsh","powershell","cmd"]}) }
#[tauri::command]
pub fn agent_access_set_enabled(app: AppHandle, window: tauri::WebviewWindow, enabled: bool) -> Result<(),String> {
    if window.label()!="main" {return Err("仅主窗口可修改 Agent 接入设置".into())}
    let directory=crate::app_dirs::directory(&app,"data")?;
    fs::create_dir_all(&directory).map_err(|e|e.to_string())?;
    crate::storage::write(&directory.join("agent-access.json"),json!({"enabled":enabled}).to_string().as_bytes(),false)
}
fn authorize(app:&AppHandle,id:&str,headers:&HeaderMap,peer:SocketAddr)->Result<Binding,StatusCode>{
    if !peer.ip().is_loopback()||headers.contains_key("origin"){return Err(StatusCode::UNAUTHORIZED)}
    let state=app.state::<State>();
    let bindings=state.shell.bindings.lock().unwrap();
    let binding=bindings.get(id).ok_or(StatusCode::UNAUTHORIZED)?;
    let supplied=headers.get("authorization").and_then(|v|v.to_str().ok()).and_then(|v|v.strip_prefix("Bearer ")).ok_or(StatusCode::UNAUTHORIZED)?;
    let expected=ring::hmac::Key::new(ring::hmac::HMAC_SHA256,binding.token.as_bytes());
    let supplied=ring::hmac::Key::new(ring::hmac::HMAC_SHA256,supplied.as_bytes());
    if ring::hmac::verify(&supplied,b"sterm-shell",ring::hmac::sign(&expected,b"sterm-shell").as_ref()).is_err(){return Err(StatusCode::UNAUTHORIZED)}
    if !app.state::<crate::AppState>().ptys.has_generation(binding.tab,binding.generation){return Err(StatusCode::CONFLICT)}
    Ok(binding.clone())
}
type Reply=Result<Json<Value>,(StatusCode,Json<Value>)>;
fn failure(error:impl ToString)->(StatusCode,Json<Value>){(StatusCode::CONFLICT,Json(json!({"message":error.to_string()})))}
fn authorized(app:&AppHandle,id:&str,headers:&HeaderMap,peer:SocketAddr)->Result<Binding,(StatusCode,Json<Value>)>{authorize(app,id,headers,peer).map_err(|status|(status,Json(json!({"message":"Shell 接入凭据已失效"}))))}

#[derive(Default,Debug)]
pub(super) struct Options { pub resume:Option<String>,pub resume_picker:bool,pub cwd:String,pub tui:Vec<String> }
pub(super) fn codex_options(args:&[String],cwd:&str)->Option<Options>{
    if args.first().is_some_and(|s|["exec","review","login","logout","mcp","mcp-server","app-server","app","completion","debug","apply","fork","cloud","features","help"].contains(&s.as_str())){return None}
    let mut result=Options{cwd:cwd.into(),..Default::default()};
    let mut index=0;
    if args.first().is_some_and(|s|s=="resume"){
        index=1;
        if let Some(id)=args.get(index).filter(|id|!id.starts_with('-')) {
            result.resume=Some(id.clone());index+=1;
        } else {
            result.resume_picker=true;
        }
    }
    while index<args.len(){
        let value=&args[index];
        match value.as_str(){
            "-m"|"--model"|"-s"|"--sandbox"|"-a"|"--ask-for-approval"|"-C"|"--cd"=>{
                let next=args.get(index+1)?.clone();
                match value.as_str(){
                    "-m"|"--model"|"-s"|"--sandbox"|"-a"|"--ask-for-approval"=>{result.tui.extend([value.clone(),next]);}
                    _=>{result.cwd=next;}
                }
                index+=2;
            }
            "--no-alt-screen"=>{result.tui.push(value.clone());index+=1;}
            "--last"|"--all"|"--include-non-interactive" if result.resume_picker=>{result.tui.push(value.clone());index+=1;}
            _ if !value.starts_with('-')&&result.resume.is_none()&&index==args.len()-1&&index==0=>{
                result.tui.push(value.clone());index+=1;
            }
            _=>return None,
        }
    }
    Some(result)
}
pub(super) fn interactive_claude(args:&[String])->bool{
    !args.iter().any(|a|["-p","--print","-h","--help","-v","--version","--bare","--safe-mode","--bg","--background","--remote-control"].contains(&a.as_str()))
        &&args.first().is_none_or(|a|!["auth","agents","attach","logs","stop","kill","rm","mcp","plugin","plugins","update","upgrade","install","doctor","setup-token","purge","gateway","import","respawn","ultrareview"].contains(&a.as_str()))
}
/// 按 Windows CommandLineToArgvW 的约定传递字面参数，防止 PowerShell 再解析命令。
fn quote_argument(value:&str)->String{
    let mut result=String::from("\"");let mut slashes=0;
    for c in value.chars(){
        if c=='\\'{slashes+=1;continue}
        if c=='"'{result.push_str(&"\\".repeat(slashes*2+1));result.push(c);}
        else{result.push_str(&"\\".repeat(slashes));result.push(c);}
        slashes=0;
    }
    result.push_str(&"\\".repeat(slashes*2));result.push('"');result
}
async fn launch(AxumState(app):AxumState<AppHandle>,Path(id):Path<String>,ConnectInfo(peer):ConnectInfo<SocketAddr>,headers:HeaderMap,Json(request):Json<LaunchRequest>)->Reply{
    let binding=authorized(&app,&id,&headers,peer)?;
    if !["claude","codex","agy"].contains(&request.agent.as_str())||request.args.len()>100||request.args.iter().any(|a|a.len()>32768||a.contains('\0')){return Err(failure("无效的 Agent 参数"))}
    let program=if request.agent=="agy" {
        match request.program {
            Some(program) if program.is_absolute() && program.is_file() && program.file_name().is_some_and(|name|name.to_string_lossy().eq_ignore_ascii_case("agy.exe")) => program,
            Some(_) => return Err(failure("Antigravity 原生程序路径无效")),
            None => launcher::executable("agy").map_err(failure)?,
        }
    } else { launcher::executable(&request.agent).map_err(failure)? };
    let remote = app.state::<crate::remote::RemoteState>().current().is_some();
    let feishu = app.state::<crate::feishu::State>().streams_progress();
    if !enabled(&app) || !(remote || feishu) { return Ok(Json(json!({"passthrough":true,"program":program}))) }
    let options=if request.agent=="codex"{codex_options(&request.args,&request.cwd)}else if (request.agent=="claude"&&interactive_claude(&request.args))||(request.agent=="agy"&&super::antigravity::interactive(&request.args)){Some(Options{cwd:request.cwd.clone(),tui:request.args.clone(),..Default::default()})}else{None};
    let Some(mut options)=options else{return Ok(Json(json!({"passthrough":true,"program":program,"message":"当前命令或参数使用原生 CLI，未启用 Agent 结构化接入。"})))};
    let state=app.state::<State>();
    let _launch = binding.launch.lock().await;
    authorized(&app,&id,&headers,peer)?;
    state.shell.ensure_launch_available(&state.hub,binding.tab,binding.generation).map_err(failure)?;
    if !PathBuf::from(&options.cwd).is_absolute(){
        options.cwd=PathBuf::from(&request.cwd).join(&options.cwd).to_string_lossy().into_owned();
    }
    options.cwd=std::path::absolute(&options.cwd).map_err(failure)?.to_string_lossy().into_owned();
    state.hub.retire(binding.tab,binding.generation);
    if !PathBuf::from(&options.cwd).is_dir(){return Err(failure("工作目录不存在"))}
    let launch=match launcher::prepare_arguments(&app,&state,binding.tab,binding.generation,&request.agent,program.clone(),&options.cwd,options.resume,options.resume_picker,options.tui).await{
        Ok(launch)=>launch,
        Err(message)=>return Ok(Json(json!({"passthrough":true,"program":program,"message":format!("Agent 接入未启用，继续使用原生 CLI：{message}")}))),
    };
    let bindings = state.shell.bindings.lock().unwrap();
    if !bindings.contains_key(&id) || !app.state::<crate::AppState>().ptys.has_generation(binding.tab,binding.generation){state.hub.remove(&launch.runtime_id);return Err(failure("终端已关闭或替换"))}
    state.shell.owned.lock().unwrap().insert(launch.runtime_id.clone(),NativeProcess{tab:binding.tab,generation:binding.generation,program:PathBuf::from(&launch.program),running:None});
    drop(bindings);
    let command_line=launch.args.iter().map(|arg|quote_argument(arg)).collect::<Vec<_>>().join(" ");
    Ok(Json(json!({"runtimeId":launch.runtime_id,"program":launch.program,"commandLine":command_line,"env":launch.env,"cwd":options.cwd})))
}
async fn started(AxumState(app):AxumState<AppHandle>,Path(id):Path<String>,ConnectInfo(peer):ConnectInfo<SocketAddr>,headers:HeaderMap,Json(request):Json<Started>)->Reply{
    let binding=authorized(&app,&id,&headers,peer)?;
    let state=app.state::<State>();
    let parent=app.state::<crate::AppState>().ptys.shell_pid(binding.tab,binding.generation).ok_or_else(||failure("原 Shell 已退出"))?;
    state.shell.register_started(&state.hub,&binding,&request,parent).map_err(failure)?;
    state.agy.started(&request.runtime_id, request.pid);
    Ok(Json(json!({"ok":true})))
}
async fn finish(AxumState(app):AxumState<AppHandle>,Path(id):Path<String>,ConnectInfo(peer):ConnectInfo<SocketAddr>,headers:HeaderMap,Json(request):Json<Finished>)->Reply{
    let binding=authorized(&app,&id,&headers,peer)?;let state=app.state::<State>();
    let mut owned=state.shell.owned.lock().unwrap();
    if owned.get(&request.runtime_id).is_some_and(|p|p.tab==binding.tab&&p.generation==binding.generation){
        finish_owned(&mut owned,&state.hub,&request.runtime_id);
    }
    Ok(Json(json!({"ok":true})))
}
async fn wsl(AxumState(app):AxumState<AppHandle>,Path(id):Path<String>,ConnectInfo(peer):ConnectInfo<SocketAddr>,headers:HeaderMap,Json(request):Json<super::linux::WslRequest>)->Reply{
    let binding=authorized(&app,&id,&headers,peer)?;
    super::linux::wsl(&app,binding.tab,binding.generation,request).await.map(Json).map_err(failure)
}
async fn linux_finish(AxumState(app):AxumState<AppHandle>,Path(id):Path<String>,ConnectInfo(peer):ConnectInfo<SocketAddr>,headers:HeaderMap)->Reply{
    let binding=authorized(&app,&id,&headers,peer)?;
    app.state::<State>().linux.retire(binding.tab,binding.generation);
    Ok(Json(json!({"ok":true})))
}
impl ShellState{
    fn ensure_launch_available(&self, hub: &Hub, tab: u32, generation: u32) -> Result<(), String> {
        let mut owned = self.owned.lock().unwrap();
        let mut finished = Vec::new();
        for (runtime, process) in owned.iter().filter(|(_,p)| p.tab == tab && p.generation == generation) {
            if let Some(running) = &process.running {
                if !running.exit.has_exited()? { return Err("此终端已有 Agent 会话".into()); }
            }
            // 同一 Shell 的 launch 已串行，未完成 started 的旧登记可以由新请求替换。
            finished.push(runtime.clone());
        }
        for runtime in finished { finish_owned(&mut owned, hub, &runtime); }
        if ["claude", "codex", "agy"].iter().any(|agent| hub.has_live_agent(tab, generation, agent)) {
            return Err("此终端已有 Agent 会话".into());
        }
        Ok(())
    }

    fn register_started(&self, hub: &SharedHub, binding: &Binding, request: &Started, parent: u32) -> Result<(), String> {
        let exited = {
            let mut owned = self.owned.lock().unwrap();
            let process = owned.get_mut(&request.runtime_id).ok_or("Agent 启动记录失效")?;
            if process.tab != binding.tab || process.generation != binding.generation || process.running.is_some() {
                return Err("Agent 启动记录不匹配".into());
            }
            match RunningProcess::start(request.pid, parent, &process.program) {
                Ok((running, exited)) => {
                    process.running = Some(running);
                    hub.set_end_capability(&request.runtime_id);
                    exited
                }
                Err(error) => {
                    finish_owned(&mut owned, hub, &request.runtime_id);
                    return Err(error);
                }
            }
        };
        let owned = Arc::downgrade(&self.owned);
        let hub = hub.clone();
        let runtime = request.runtime_id.clone();
        tokio::spawn(async move {
            if exited.await.is_ok() {
                if let Some(owned) = owned.upgrade() {
                    finish_owned(&mut owned.lock().unwrap(), &hub, &runtime);
                }
            }
        });
        Ok(())
    }

    pub async fn bootstrap(&self,app:&AppHandle,tab:u32,generation:u32)->Result<Option<Bootstrap>,String>{
        let directory=crate::app_dirs::directory(app,"data")?.join("agent-runtime").join("shell");
        fs::create_dir_all(&directory).map_err(|e|e.to_string())?;
        let script=directory.join("agent-shell.ps1");
        fs::write(&script,format!("\u{feff}{}",include_str!("../../../integrations/agent-shell.ps1"))).map_err(|e|e.to_string())?;
        let mut service=self.service.lock().await;
        if service.is_none(){
            let listener=tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST,0)).await.map_err(|e|e.to_string())?;
            let address=format!("http://127.0.0.1:{}",listener.local_addr().map_err(|e|e.to_string())?.port());
            let shutdown=Arc::new(tokio::sync::Notify::new());let done=shutdown.clone();
            let router=Router::new().route("/shell/{id}/launch",post(launch)).route("/shell/{id}/wsl",post(wsl)).route("/shell/{id}/linux-finish",post(linux_finish)).route("/shell/{id}/started",post(started)).route("/shell/{id}/finish",post(finish)).layer(DefaultBodyLimit::max(64*1024)).with_state(app.clone());
            tokio::spawn(async move{let _=axum::serve(listener,router.into_make_service_with_connect_info::<SocketAddr>()).with_graceful_shutdown(async move{done.notified().await}).await;});
            *service=Some(Service{address,shutdown});
        }
        let id=uuid::Uuid::new_v4().simple().to_string();
        let token=format!("{}{}",uuid::Uuid::new_v4().simple(),uuid::Uuid::new_v4().simple());
        self.bindings.lock().unwrap().insert(id.clone(),Binding{tab,generation,token:token.clone(),launch:Arc::new(tokio::sync::Mutex::new(()))});
        Ok(Some(Bootstrap{script,address:format!("{}/shell/{id}",service.as_ref().unwrap().address),token}))
    }
    pub fn stop(&self){self.bindings.lock().unwrap().clear();self.owned.lock().unwrap().clear();}
    pub fn retire(&self,tab:u32,generation:u32){
        self.bindings.lock().unwrap().retain(|_,b|b.tab!=tab||b.generation!=generation);
        self.owned.lock().unwrap().retain(|_,p|p.tab!=tab||p.generation!=generation);
    }
    pub fn end(&self,runtime:&str)->Result<(),String>{
        let owned=self.owned.lock().unwrap();
        let process=owned.get(runtime).ok_or("此 Agent 不是由当前 Shell 接入的进程")?;
        process.running.as_ref().ok_or("Agent 尚未启动完成")?.job.terminate()
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::tunnel_process::tests::{ping_executable, sleeper};
    use std::{os::windows::io::AsRawHandle, process::Child, time::Duration};
    use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject};

    struct TestChild(Child);

    impl TestChild {
        fn wait(&mut self) {
            assert_eq!(unsafe { WaitForSingleObject(self.0.as_raw_handle(), 5000) }, WAIT_OBJECT_0);
            self.0.wait().unwrap();
        }
    }

    impl Drop for TestChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn test_binding(tab: u32, generation: u32) -> Binding {
        Binding { tab, generation, token: String::new(), launch: Default::default() }
    }

    fn pending(shell: &ShellState, hub: &Hub, binding: &Binding) -> String {
        let (runtime, _) = hub.register("codex", binding.tab, binding.generation, "D:/probe".into());
        shell.owned.lock().unwrap().insert(runtime.clone(), NativeProcess {
            tab: binding.tab, generation: binding.generation, program: ping_executable(), running: None,
        });
        runtime
    }

    fn start_process(shell: &ShellState, hub: &SharedHub, binding: &Binding) -> (String, TestChild) {
        let runtime = pending(shell, hub, binding);
        let child = TestChild(sleeper(ping_executable()).spawn().unwrap());
        let request = Started { runtime_id: runtime.clone(), pid: child.0.id() };
        shell.register_started(hub, binding, &request, std::process::id()).unwrap();
        (runtime, child)
    }

    #[tokio::test]
    async fn process_exit_finishes_without_shell_callback() {
        let shell = ShellState::default();
        let hub = Arc::new(Hub::default());
        let binding = test_binding(1, 2);
        let (runtime, mut child) = start_process(&shell, &hub, &binding);
        let (other, mut other_child) = start_process(&shell, &hub, &test_binding(2, 2));
        hub.disconnect(&runtime);
        assert!(shell.ensure_launch_available(&hub, 1, 2).is_err());

        child.0.kill().unwrap();
        child.wait();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let changed = hub.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if !hub.is_alive(&runtime) { break; }
                changed.await;
            }
        }).await.unwrap();

        let ended = hub.snapshot(&runtime, false).unwrap();
        assert_eq!(ended.state, "exited");
        assert!(!shell.owned.lock().unwrap().contains_key(&runtime));
        finish_owned(&mut shell.owned.lock().unwrap(), &hub, &runtime);
        assert_eq!(hub.snapshot(&runtime, false).unwrap().seq, ended.seq);
        assert!(shell.ensure_launch_available(&hub, 1, 2).is_ok());
        assert!(hub.is_alive(&other));
        assert!(other_child.0.try_wait().unwrap().is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn launch_reclaims_exited_handle_before_notification_task_runs() {
        let shell = ShellState::default();
        let hub = Arc::new(Hub::default());
        let binding = test_binding(1, 2);
        let (runtime, mut child) = start_process(&shell, &hub, &binding);
        child.0.kill().unwrap();
        child.wait();
        // 当前线程尚未让出执行权，退出通知的 Rust 任务仍未处理。
        assert!(hub.is_alive(&runtime));
        assert!(shell.ensure_launch_available(&hub, 1, 2).is_ok());
        assert_eq!(hub.snapshot(&runtime, false).unwrap().state, "exited");
        let next = pending(&shell, &hub, &binding);
        tokio::task::yield_now().await;
        assert!(hub.is_alive(&next));
    }

    #[test]
    fn launch_replaces_unstarted_record_and_rejects_late_started() {
        let shell = ShellState::default();
        let hub = Arc::new(Hub::default());
        let binding = test_binding(1, 2);
        let runtime = pending(&shell, &hub, &binding);
        assert!(shell.ensure_launch_available(&hub, 1, 2).is_ok());
        let next = pending(&shell, &hub, &binding);
        let request = Started { runtime_id: runtime.clone(), pid: 0 };
        assert!(shell.register_started(&hub, &binding, &request, std::process::id()).is_err());
        assert!(!hub.is_alive(&runtime));
        assert!(hub.is_alive(&next));
    }

    #[tokio::test]
    async fn retiring_tab_cancels_wait_and_preserves_new_generation() {
        let shell = ShellState::default();
        let hub = Arc::new(Hub::default());
        let (runtime, mut child) = start_process(&shell, &hub, &test_binding(1, 2));
        shell.retire(1, 2);
        hub.retire(1, 2);
        child.wait();
        let next = pending(&shell, &hub, &test_binding(1, 3));
        tokio::task::yield_now().await;
        assert!(hub.snapshot(&runtime, false).is_err());
        assert!(hub.is_alive(&next));
    }

    #[test]fn codex_flags_are_forwarded_without_losing_native_settings(){
        let args=vec!["-m".into(),"custom-model".into(),"-C".into(),"D:/work project".into(),"-s".into(),"workspace-write".into()];
        let options=codex_options(&args,"D:/old").unwrap();
        assert_eq!(options.cwd,"D:/work project");assert_eq!(options.tui,["-m","custom-model","-s","workspace-write"]);
        assert!(codex_options(&["exec".into(),"task".into()],"D:/work").is_none());
        assert!(codex_options(&["resume".into(),"--last".into()],"D:/work").unwrap().resume_picker);
        let picker=codex_options(&["resume".into()],"D:/work").unwrap();
        assert!(picker.resume_picker && picker.resume.is_none());
        let picker=codex_options(&["resume".into(),"--all".into(),"-C".into(),"D:/other".into()],"D:/work").unwrap();
        assert!(picker.resume_picker);assert_eq!(picker.cwd,"D:/other");assert_eq!(picker.tui,["--all"]);
    }
    #[test]fn native_windows_arguments_are_literal(){
        assert_eq!(quote_argument("hello world"),"\"hello world\"");
        assert_eq!(quote_argument("a\"b"),"\"a\\\"b\"");
        assert_eq!(quote_argument("D:\\work\\"),"\"D:\\work\\\\\"");
        assert_eq!(quote_argument("$(echo x)"),"\"$(echo x)\"");
    }
    #[test]fn claude_non_interactive_commands_do_not_create_sessions(){
        for argument in ["--help","--version","--print","--bare","auth"]{assert!(!interactive_claude(&[argument.into()]));}
        assert!(interactive_claude(&["--resume".into(),"abc".into()]));
    }
}
