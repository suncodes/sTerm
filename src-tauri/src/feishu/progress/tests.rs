use super::*;
use crate::{agent_runtime::protocol::{Capabilities, Event, Interaction}, agent_turn::AgentEvent, feishu::Config};
use axum::{extract::State as AxumState, http::{Method, StatusCode, Uri}, routing::any, Json, Router};
use tokio::sync::mpsc;

#[derive(Debug)]
struct Request {
    method: Method,
    path: String,
    body: Value,
}

async fn mock_feishu(failure: Option<&'static str>) -> (Api, mpsc::UnboundedReceiver<Request>, tokio::task::JoinHandle<()>) {
    let (sent, requests) = mpsc::unbounded_channel();
    let counts = Arc::new(std::sync::Mutex::new((0, false, false)));
    let server = Router::new().fallback(any(
        move |AxumState((sent, counts)): AxumState<(mpsc::UnboundedSender<Request>, Arc<std::sync::Mutex<(usize, bool, bool)>>)>,
         method: Method, uri: Uri, Json(body): Json<Value>| async move {
            let path = uri.path().to_owned();
            let (status, reply) = {
                let mut counts = counts.lock().unwrap();
                match path.as_str() {
                    path if failure.is_some_and(|suffix| path.ends_with(suffix)) => (
                        StatusCode::BAD_REQUEST, json!({"code":99991672}),
                    ),
                    "/open-apis/auth/v3/tenant_access_token/internal" => (
                        StatusCode::OK, json!({"code":0, "tenant_access_token":"local-test", "expire":7200}),
                    ),
                    "/open-apis/cardkit/v1/cards" => (
                        StatusCode::OK, json!({"code":0, "data":{"card_id":"987654321"}}),
                    ),
                    "/open-apis/im/v1/messages" => {
                        counts.0 += 1;
                        (StatusCode::OK, json!({"code":0, "data":{"message_id":format!("om_group_{}", counts.0)}}))
                    }
                    path if path.ends_with("/reply") => (
                        StatusCode::OK, json!({"code":0, "data":{"message_id":"om_reply", "thread_id":"omt_thread"}}),
                    ),
                    path if path.ends_with("/progress_body/content") && !counts.1 => {
                        counts.1 = true;
                        (StatusCode::TOO_MANY_REQUESTS, json!({"code":230020}))
                    }
                    path if path.ends_with("/progress_body/content") && body["content"] == "甲乙" && !counts.2 => {
                        counts.2 = true;
                        (StatusCode::BAD_REQUEST, json!({"code":200850}))
                    }
                    _ => (StatusCode::OK, json!({"code":0})),
                }
            };
            let _ = sent.send(Request { method, path, body });
            (status, Json(reply))
        },
    )).with_state((sent, counts));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = Api::mock(Config { chat_id:"oc_test".into(), ..Config::default() }, listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, server).await.unwrap(); });
    (api, requests, task)
}

fn start(hub: &Hub, agent: &str, key: SessionKey) -> TurnStart {
    let (runtime_id, _) = hub.register(agent, key.id, key.generation, "D:/test".into());
    let start = TurnStart { runtime_id, session_id:"native".into(), turn_id:"turn".into() };
    hub.apply(&start.runtime_id, &start.session_id, vec![
        Event::Ready { session_id:start.session_id.clone(), model:String::new(), models:vec![], capabilities:Capabilities::default() },
        Event::State { state:"running".into(), turn_id:start.turn_id.clone() },
        Event::Turn { value:json!({"id":start.turn_id, "agentId":"", "state":"inProgress"}) },
    ]).unwrap();
    start
}

fn assistant(id: &str, text: &str) -> Item {
    Item { id:id.into(), kind:"assistant".into(), text:text.into(), turn_id:"turn".into(), ..Item::default() }
}

#[test]
fn preview_contains_only_the_current_main_agent_text_and_bounds_utf8() {
    let previous = Item { turn_id:"earlier".into(), ..assistant("earlier", "历史消息") };
    let child = Item { agent_id:"child".into(), ..assistant("child", "子 Agent 输出") };
    let tool = Item { kind:"tool".into(), ..assistant("tool", "工具正文") };
    let prompt = Item { kind:"user".into(), ..assistant("prompt", "用户输入") };
    let reasoning = Item { kind:"thinking".into(), ..assistant("thinking", "思考详情") };
    let text = preview(&[previous, assistant("a", "正文\u{001b}\n内容"), child, tool, prompt, reasoning, assistant("b", "第二段")], "turn");
    assert_eq!(text, "正文\n内容\n\n第二段");
    let long = preview(&[assistant("long", &"界😀".repeat(MAX_PREVIEW_BYTES))], "turn");
    assert!(long.len() <= MAX_PREVIEW_BYTES);
    assert!(long.ends_with("…正文过长，请查看原会话"));
}

#[tokio::test]
async fn sends_partial_text_then_closes_card_with_final_text_after_rate_limit_and_timeout() {
    let (api, mut requests, server) = mock_feishu(None).await;
    let hub = Hub::default();
    let key = SessionKey { id:7, generation:2 };
    let mut starts = hub.turn_starts();
    let turn = start(&hub, "codex", key);
    assert_eq!(starts.try_recv().unwrap(), turn);
    hub.apply(&turn.runtime_id, &turn.session_id, vec![Event::State{state:"running".into(), turn_id:turn.turn_id.clone()}]).unwrap();
    assert!(starts.try_recv().is_err());

    let turn = ProgressTurn { hub: &hub, start: turn, key, agent: "codex".into() };
    let frame = turn.frame().unwrap();
    let state = State::default();
    state.inner.lock().unwrap().config.enabled = true;
    state.opened(key.id, key.generation);
    state.report_terminal(key, "codex", AgentEvent::Prompt, "隔离测试", Some(0), true);
    let finish = async {
        let auth = requests.recv().await.unwrap();
        let create = requests.recv().await.unwrap();
        let sent = requests.recv().await.unwrap();
        assert!(auth.path.ends_with("/tenant_access_token/internal"));
        assert_eq!(create.method, Method::POST);
        let schema: Value = serde_json::from_str(create.body["data"].as_str().unwrap()).unwrap();
        assert_eq!(schema["config"]["streaming_mode"], true);
        assert_eq!(schema["body"]["elements"][1]["text"]["element_id"], BODY_ELEMENT);
        assert_eq!(sent.path, "/open-apis/im/v1/messages");
        let content: Value = serde_json::from_str(sent.body["content"].as_str().unwrap()).unwrap();
        assert_eq!(content, json!({"type":"card","data":{"card_id":"987654321"}}));

        hub.apply(&turn.start.runtime_id, &turn.start.session_id, vec![
            Event::Upsert { item: assistant("answer", "甲") },
            Event::Interaction { interaction: Interaction { id:"approval".into(), blocking:true, ..Interaction::default() } },
        ]).unwrap();
        let first = requests.recv().await.unwrap();
        let retry = requests.recv().await.unwrap();
        let waiting = requests.recv().await.unwrap();
        assert_eq!(first.method, Method::PUT);
        assert_eq!(first.body["content"], "甲");
        assert_eq!(first.body, retry.body);
        assert!(waiting.path.ends_with("/progress_status/content"));
        assert!(waiting.body["content"].as_str().unwrap().contains("等待审批"));
        assert!(!state.report_terminal(key, "codex", AgentEvent::Complete, "隔离测试", Some(0), false));
        hub.apply(&turn.start.runtime_id, &turn.start.session_id, vec![
            Event::Resolved { id:"approval".into() },
            Event::Delta { id:"answer".into(), delta:"乙".into() },
            Event::Turn { value:json!({"id":turn.start.turn_id, "agentId":"", "state":"completed", "completedAtMs":0}) },
            Event::State { state:"idle".into(), turn_id:String::new() },
        ]).unwrap();
        let closed = requests.recv().await.unwrap();
        let reopen = requests.recv().await.unwrap();
        let final_text = requests.recv().await.unwrap();
        let final_state = requests.recv().await.unwrap();
        let final_config = requests.recv().await.unwrap();
        assert_eq!(closed.body["content"], "甲乙");
        assert_eq!(reopen.method, Method::PATCH);
        let config = |request: &Request| serde_json::from_str::<Value>(request.body["settings"].as_str().unwrap()).unwrap();
        assert_eq!(config(&reopen)["config"]["streaming_mode"], true);
        assert_eq!(final_text.body["content"], "甲乙");
        assert_eq!(final_state.body["content"], "Codex 已完成 · 会话 #7\n1970-01-01 08:00 UTC+08:00");
        assert_eq!(config(&final_config)["config"]["streaming_mode"], false);
        assert_eq!(config(&final_config)["config"]["summary"]["content"], "已完成");
        let sequence = [waiting, closed, reopen, final_text, final_state, final_config].map(|request| request.body["sequence"].as_u64().unwrap());
        assert!(sequence.windows(2).all(|pair| pair[0] < pair[1]));
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        let (result, _) = tokio::join!(turn.send_card(&state, 0, &api, frame, "隔离测试", None), finish);
        result.unwrap();
    }).await.unwrap();
    assert!(requests.try_recv().is_err());
    server.abort();
}

#[tokio::test]
async fn failed_card_creation_or_update_can_fall_back_to_the_same_turn_completion() {
    for failure in ["/cardkit/v1/cards", "/progress_status/content"] {
        let (api, mut requests, server) = mock_feishu(Some(failure)).await;
        let hub = Hub::default();
        let state = State::default();
        let key = SessionKey { id:7, generation:2 };
        state.inner.lock().unwrap().config.enabled = true;
        state.opened(key.id, key.generation);
        let turn = ProgressTurn { hub: &hub, start: start(&hub, "codex", key), key, agent: "codex".into() };
        let frame = turn.frame().unwrap();
        let finish = || hub.apply(&turn.start.runtime_id, &turn.start.session_id, vec![
            Event::Turn { value:json!({"id":turn.start.turn_id, "agentId":"", "state":"completed", "completedAtMs":0}) },
            Event::State { state:"idle".into(), turn_id:String::new() },
            Event::State { state:"running".into(), turn_id:"followup".into() },
        ]).unwrap();
        if failure.ends_with("/content") { finish(); }
        assert!(turn.send_card(&state, 0, &api, frame, "隔离测试", None).await.is_err());
        let at = if failure.ends_with("/content") {
            turn.wait_for_completion().await.unwrap()
        } else {
            let (at, ()) = tokio::join!(turn.wait_for_completion(), async { finish() });
            at.unwrap()
        };
        assert_eq!(at, SystemTime::UNIX_EPOCH);
        let completion = Completion { key, title: "隔离测试".into(), agent: "codex".into(), at, uuid: "fallback".into() };
        assert!(state.send_completion(0, &api, &completion, || None).await.unwrap());
        let mut messages = Vec::new();
        while let Ok(request) = requests.try_recv() {
            if request.path.starts_with("/open-apis/im/v1/messages") {
                messages.push(request);
            }
        }
        let fallback = messages.pop().unwrap();
        let body: Value = serde_json::from_str(fallback.body["content"].as_str().unwrap()).unwrap();
        assert_eq!(body["elements"][0]["text"]["content"], "Codex 已完成 · 会话 #7\n1970-01-01 08:00 UTC+08:00");
        if failure.ends_with("/content") {
            assert_eq!(messages.len(), 1);
            assert_eq!(fallback.path, "/open-apis/im/v1/messages/om_group_1/reply");
        } else {
            assert!(messages.is_empty());
            assert_eq!(fallback.path, "/open-apis/im/v1/messages");
        }
        server.abort();
    }
}

#[tokio::test]
async fn simultaneous_cards_share_one_topic_and_a_replaced_terminal_gets_its_own() {
    let (api, mut requests, server) = mock_feishu(None).await;
    let state = State::default();
    state.inner.lock().unwrap().config.enabled = true;
    let key = SessionKey { id:1, generation:1 };
    state.opened(key.id, key.generation);
    let progress = json!({"type":"card","data":{"card_id":"1"}});
    let completion = json!({"elements":[]});
    let (first, second) = tokio::join!(
        state.send_to_topic(0, &api, key, &progress, "progress"),
        state.send_to_topic(0, &api, key, &completion, "completion"),
    );
    assert!(first.unwrap() && second.unwrap());
    assert!(requests.recv().await.unwrap().path.ends_with("/tenant_access_token/internal"));
    assert_eq!(requests.recv().await.unwrap().path, "/open-apis/im/v1/messages");
    let reply = requests.recv().await.unwrap();
    assert_eq!(reply.path, "/open-apis/im/v1/messages/om_group_1/reply");
    assert_eq!(reply.body["reply_in_thread"], true);

    state.replaced(key.id, 2);
    state.opened(key.id, 2);
    assert!(!state.send_to_topic(0, &api, key, &progress, "stale").await.unwrap());
    let new_key = SessionKey { generation:2, ..key };
    assert!(state.send_to_topic(0, &api, new_key, &completion, "new").await.unwrap());
    assert_eq!(requests.recv().await.unwrap().path, "/open-apis/im/v1/messages");
    server.abort();
}
