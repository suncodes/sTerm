use super::{codex::Client, hub::SharedHub};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::{HeaderValue, StatusCode}, Message};

fn changes_session(request: &Value) -> bool {
    matches!(request["method"].as_str(), Some("thread/start" | "thread/resume" | "thread/fork"))
        && request["params"]["attachToSource"] != true
        && request["params"]["ephemeral"] != true
}

pub async fn start(runtime: &str, upstream: &str, upstream_token: &str, client: Arc<Client>, hub: SharedHub) -> Result<String, String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|error|error.to_string())?;
    let endpoint = format!("ws://127.0.0.1:{}",listener.local_addr().map_err(|error|error.to_string())?.port());
    let runtime = runtime.to_string(); let upstream = upstream.to_string(); let upstream_token = upstream_token.to_string();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
        loop {
            tokio::select! {
                _ = interval.tick() => { if !hub.is_alive(&runtime) { break; } }
                incoming = listener.accept() => {
                    let Ok((socket,peer)) = incoming else { break };
                    if !peer.ip().is_loopback() { continue; }
                    let runtime = runtime.clone(); let upstream = upstream.clone(); let upstream_token = upstream_token.clone(); let client = client.clone(); let hub = hub.clone();
                    tokio::spawn(async move {
                        let authorize = |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
                            let allowed = request.headers().get("origin").is_none() && request.headers().get("authorization").and_then(|header|header.to_str().ok())
                                .and_then(|header|header.strip_prefix("Bearer ")).is_some_and(|bearer|hub.authorize(&runtime,bearer));
                            if allowed { Ok(response) } else { Err(tokio_tungstenite::tungstenite::http::Response::builder().status(StatusCode::UNAUTHORIZED).body(None).unwrap()) }
                        };
                        let Ok(local) = tokio_tungstenite::accept_hdr_async(socket,authorize).await else { return };
                        let Ok(mut request) = upstream.into_client_request() else { return };
                        let Ok(bearer) = HeaderValue::from_str(&format!("Bearer {upstream_token}")) else { return };
                        request.headers_mut().insert("authorization",bearer);
                        let Ok((remote,_)) = tokio_tungstenite::connect_async(request).await else { return };
                        let (mut local_writer,mut local_reader) = local.split();
                        let (mut remote_writer,mut remote_reader) = remote.split();
                        let (reply,mut replies)=tokio::sync::mpsc::channel::<Value>(32);
                        let peer=client.native_open(&runtime,reply);
                        let mut health=tokio::time::interval(std::time::Duration::from_millis(250));
                        let mut pending = HashMap::new();
                        loop {
                            tokio::select! {
                                _=health.tick()=>{if !client.native_live(&runtime,peer){break;}}
                                reply=replies.recv()=>{
                                    let Some(reply)=reply else {break};
                                    if remote_writer.send(Message::Text(reply.to_string().into())).await.is_err(){break;}
                                }
                                message = local_reader.next() => {
                                    let Some(Ok(message)) = message else { break };
                                    if let Message::Text(text) = &message {
                                        if let Ok(value) = serde_json::from_str::<Value>(text) {
                                            if value.get("method").is_none() && value.get("id").is_some() {client.native_answered(&runtime,peer,&value);}
                                            if changes_session(&value) && value.get("id").is_some() {
                                                let target = value["params"]["threadId"].as_str().unwrap_or_default();
                                                if value["method"]=="thread/resume" && client.owned_elsewhere(&runtime,target) {
                                                    client.pause(&runtime).await;
                                                    client.binding_error(&runtime,"目标会话正在另一终端运行，请切换到对应终端或重新选择会话".into());
                                                    let error = json!({"id":value["id"],"error":{"code":-32600,"message":"This session is already attached to another sTerm terminal."}});
                                                    if local_writer.send(Message::Text(error.to_string().into())).await.is_err() { break; }
                                                    continue;
                                                }
                                                if value["method"]!="thread/resume" || !client.is_current(&runtime,target) || client.needs_sync(&runtime) || !client.native_current(&runtime,peer,target) {
                                                    client.pause(&runtime).await;
                                                    pending.insert(value["id"].to_string(),value["method"]=="thread/start");
                                                }
                                            }
                                        }
                                    }
                                    if remote_writer.send(message).await.is_err() { break; }
                                }
                                message = remote_reader.next() => {
                                    let Some(Ok(message)) = message else { break };
                                    if let Message::Text(text) = &message {
                                        if let Ok(value) = serde_json::from_str::<Value>(text) {
                                            if let Some(fresh) = value.get("method").is_none().then(||pending.remove(&value["id"].to_string())).flatten() {
                                                let response = &value["result"];
                                                let result = if value.get("error").is_none() && response["thread"]["parentThreadId"].as_str().is_none() {
                                                    client.switch(&runtime,response,fresh,peer).await
                                                } else { Err(if value.get("error").is_some(){"原生尚未确认可操作的会话"}else{"终端当前查看子 Agent，请返回主会话"}.into()) };
                                                if let Err(error) = result {
                                                    if client.native_live(&runtime,peer) {client.binding_error(&runtime,error);}
                                                }
                                            }
                                            if value.get("method").is_some() {client.native_notification(&runtime,peer,value);}
                                        }
                                    }
                                    if local_writer.send(message).await.is_err() { break; }
                                }
                            }
                        }
                        if !pending.is_empty() && client.native_live(&runtime,peer) { client.binding_error(&runtime,"原生连接已断开，切换结果尚未确认".into()); }
                        client.native_closed(&runtime,peer);
                    });
                }
            }
        }
    });
    Ok(endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_native_session_attachment_requests_change_the_binding() {
        for method in ["thread/start","thread/resume","thread/fork"] { assert!(changes_session(&json!({"method":method}))); }
        for method in ["thread/read","thread/list","thread/items/list","turn/start"] { assert!(!changes_session(&json!({"method":method}))); }
        assert!(!changes_session(&json!({"method":"thread/fork","params":{"attachToSource":true}})));
    }
}
