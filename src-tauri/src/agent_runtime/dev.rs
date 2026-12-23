//! 仅 debug 构建使用的本地文件驱动，用于隔离原生集成验证。
use super::State;
use serde_json::{json, Value};
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

pub fn start(app: AppHandle) {
    let Some(root) = std::env::var_os("STERM_DEV_DATA_DIR").map(PathBuf::from) else { return };
    if !root.is_absolute() || std::env::var("STERM_DEV_PROBE").as_deref() != Ok("1") { return; }
    if std::env::var("STERM_DEV_CAPTURE_TERMINAL").as_deref()==Ok("1") {
        use base64::Engine;
        use std::io::Write;
        use tauri::Listener;
        let output_root=root.clone();
        app.listen("pty-output",move |event|{
            let Ok(payload)=serde_json::from_str::<Value>(event.payload()) else{return};
            let Some(tab)=payload["id"].as_u64() else{return};
            let Some(encoded)=payload["data"].as_str() else{return};
            let Ok(bytes)=base64::engine::general_purpose::STANDARD.decode(encoded) else{return};
            if let Ok(mut file)=std::fs::OpenOptions::new().create(true).append(true).open(output_root.join(format!("probe-terminal-{tab}.ansi"))){let _=file.write_all(&bytes);}
        });
    }
    let inbox = root.join("probe-command.json");
    let outbox = root.join("probe-result.json");
    tauri::async_runtime::spawn(async move {
        let mut previous = std::fs::read_to_string(&inbox).unwrap_or_default();
        let _=std::fs::write(root.join("probe-ready"),"ready");
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let Ok(text) = std::fs::read_to_string(&inbox) else { continue };
            if text == previous { continue; }
            previous = text.clone();
            let Ok(command) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else { continue };
            let result = run(&app, &command).await;
            let payload = match result { Ok(result) => json!({"id":command["id"],"ok":true,"result":result}), Err(message) => json!({"id":command["id"],"ok":false,"error":message}) };
            let _ = std::fs::write(&outbox, payload.to_string());
        }
    });
}

async fn run(app: &AppHandle, command: &Value) -> Result<Value, String> {
    let state = app.state::<State>();
    match command["action"].as_str().unwrap_or_default() {
        "feishu" => {
            crate::feishu::debug_enable(app, command["port"].as_u64().ok_or("port")? as u16, command["progress"].as_bool().unwrap_or(true));
            Ok(json!({}))
        }
        "ssh" => {
            crate::ssh::debug_connect(app,command["tab"].as_u64().ok_or("tab")? as u32,command["port"].as_u64().ok_or("port")? as u16,command["fingerprint"].as_str().ok_or("fingerprint")?).await?;
            Ok(json!({}))
        }
        "ssh_write" => { app.state::<crate::ssh::State>().write(command["tab"].as_u64().ok_or("tab")? as u32,2,command["data"].as_str().ok_or("data")?)?; Ok(json!({})) }
        "ssh_close" => { crate::ssh::debug_close(app,command["tab"].as_u64().ok_or("tab")? as u32); Ok(json!({})) }
        "shell" => {
            let tab=command["tab"].as_u64().ok_or("tab")? as u32;
            crate::pty_spawn(app.clone(),app.state::<crate::AppState>(),tab,2,command["shell"].as_str().unwrap_or("pwsh").into(),Some(command["cwd"].as_str().ok_or("cwd")?.into()),130,38).await?;
            Ok(json!({"pid":app.state::<crate::AppState>().ptys.shell_pid(tab,2)}))
        }
        "spawn" => {
            let tab = command["tab"].as_u64().ok_or("tab")? as u32;
            let cwd = command["cwd"].as_str().ok_or("cwd")?;
            let agent = command["agent"].as_str().ok_or("agent")?;
            // 与实际电脑端一致：普通 Shell 内直接执行 Agent，保留原 Shell 和终端代际。
            crate::pty_spawn(app.clone(),app.state::<crate::AppState>(),tab,2,command["shell"].as_str().unwrap_or("pwsh").into(),Some(cwd.into()),130,38).await?;
            tokio::time::sleep(std::time::Duration::from_millis(1800)).await;
            app.state::<crate::AppState>().ptys.write(tab,2,&format!("{agent}\r"))?;
            for _ in 0..300{
                if let Some(row)=state.hub.list(false)["sessions"].as_array().and_then(|rows|rows.iter().find(|row|row["tabId"]==tab&&row["state"]!="exited")).cloned(){
                    return Ok(json!({"runtimeId":row["runtimeId"]}));
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Err("终端启动 Agent 超时".into())
        }
        "write" => {
            app.state::<crate::AppState>().ptys.write(command["tab"].as_u64().ok_or("tab")? as u32,2,command["data"].as_str().ok_or("data")?)?;
            Ok(json!({}))
        }
        "agent_event" => {
            let report=serde_json::from_value(json!({"id":command["tab"],"generation":2,"agent":command["agent"],
                "event":command["event"],"title":command["title"].as_str().unwrap_or("sTerm 隔离测试")})).map_err(|_|"event")?;
            let window=app.get_webview_window("main").ok_or("主窗口不存在")?;
            crate::feishu::feishu_agent_event(app.clone(),window,report)?;
            Ok(json!({}))
        }
        "agent_sessions" => Ok(json!(crate::agents::agent_sessions(command["cwd"].as_str().ok_or("cwd")?,20))),
        "agent_imports" => Ok(json!(crate::agents::scan_import())),
        "list" => Ok(state.hub.list(false)),
        "snapshot" => Ok(json!(state.hub.snapshot(command["runtimeId"].as_str().ok_or("runtime")?,false)?)),
        "share" => {
            state.hub.share(command["runtimeId"].as_str().ok_or("runtime")?,2,command["shared"].as_bool().unwrap_or(true),command["control"].as_bool().unwrap_or(true))?;
            Ok(json!({}))
        }
        "codex_turns" => {
            let thread=match command["sessionId"].as_str(){
                Some(id)=>id.to_owned(),
                None=>state.hub.snapshot(command["runtimeId"].as_str().ok_or("runtime")?,false)?.session_id,
            };
            let server=state.codex.lock().await;
            let client=server.as_ref().ok_or("Codex backend")?.client.clone();
            drop(server);
            client.call("thread/turns/list",json!({"threadId":thread,"limit":1,"sortDirection":"desc"})).await
        }
        "codex_mode" => {
            let session=state.hub.snapshot(command["runtimeId"].as_str().ok_or("runtime")?,false)?;
            let mode=command["mode"].as_str().filter(|m|["plan","default"].contains(m)).ok_or("mode")?;
            let client=if state.hub.is_remote(&session.runtime_id) {state.linux.codex_client(session.tab_id,session.generation).await?}
            else {state.codex.lock().await.as_ref().ok_or("Codex backend")?.client.clone()};
            client.call("thread/settings/update",json!({"threadId":session.session_id,"collaborationMode":{"mode":mode,"settings":{"model":session.model,"reasoning_effort":null,"developer_instructions":null}}})).await
        }
        "codex_features" => {
            let server=state.codex.lock().await;
            let client=server.as_ref().ok_or("Codex backend")?.client.clone();drop(server);
            client.call("experimentalFeature/list",json!({"limit":100,"cursor":command["cursor"]})).await
        }
        "disconnect_codex" => {
            let server = state.codex.lock().await;
            server.as_ref().ok_or("Codex backend")?.client.debug_disconnect().await?;
            Ok(json!({}))
        }
        "size" => Ok(json!(app.state::<crate::AppState>().ptys.debug_size(command["tab"].as_u64().ok_or("tab")? as u32)?)),
        "close" => {
            crate::pty_kill(app.clone(),app.state::<crate::AppState>(), command["tab"].as_u64().ok_or("tab")? as u32, 2)?;
            Ok(json!({}))
        }
        "remote_stop" => { crate::remote::remote_stop(app.clone()).await?; Ok(json!({})) }
        "revoke" => { crate::remote::remote_revoke_clients(app.state::<crate::remote::RemoteState>()); Ok(json!({})) }
        "remote" => {
            let status=crate::remote::remote_start(app.clone(),0,false).await?;
            Ok(json!(status))
        }
        "pair" => Ok(crate::remote::remote_pair(app.state::<crate::remote::RemoteState>(),command["origin"].as_str().ok_or("origin")?.into())?),
        "stop" => {
            app.state::<crate::ssh::State>().close_all();
            app.state::<crate::feishu::State>().stop();
            app.state::<crate::AppState>().ptys.kill_all();
            app.state::<State>().stop();
            app.state::<crate::remote::RemoteState>().stop();
            app.exit(0);Ok(json!({}))
        }
        _ => Err("未知调试操作".into()),
    }
}
