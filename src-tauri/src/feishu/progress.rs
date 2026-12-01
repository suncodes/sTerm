//! 从本地 Agent 回合生成飞书流式进展卡片。
use super::{agent_name, completion_time, remote_link_hint, Api, ApiError, Completion, SessionKey, State};
use crate::agent_runtime::{
    hub::{Hub, SharedHub, TurnStart},
    protocol::{Item, Session},
};
use serde_json::{json, Value};
use std::{collections::VecDeque, sync::Arc, time::{Duration, SystemTime}};
use tauri::{AppHandle, Manager};
use tokio::{sync::{mpsc, OwnedSemaphorePermit, Semaphore}, task::JoinSet};
use uuid::Uuid;

const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(2);
const MAX_PREVIEW_BYTES: usize = 12_000;
const MAX_ACTIVE_CARDS: usize = 16;
const MAX_RECENT_TURNS: usize = 256;
const STATUS_ELEMENT: &str = "progress_status";
const BODY_ELEMENT: &str = "progress_body";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Running,
    Waiting,
    Retrying,
    Offline,
    Completed(Option<SystemTime>),
    Failed,
    Interrupted,
    Blocked,
    Closed,
    Stopped,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Self::Running => "运行中",
            Self::Waiting => "等待审批或输入",
            Self::Retrying => "正在重试",
            Self::Offline => "连接中断，等待恢复",
            Self::Completed(_) => "已完成",
            Self::Failed => "失败，请查看原会话",
            Self::Interrupted => "已中断",
            Self::Blocked => "已阻断，请查看原会话",
            Self::Closed => "会话已结束或切换",
            Self::Stopped => "进展同步中断，请查看原会话",
        }
    }

    fn is_final(self) -> bool {
        !matches!(self, Self::Running | Self::Waiting | Self::Retrying | Self::Offline)
    }

    fn capture(session: &Session, turn: &TurnStart) -> Option<Self> {
        if session.session_id != turn.session_id { return None; }
        let record = session.turns.iter().rev()
            .find(|entry| entry["id"] == turn.turn_id && entry["agentId"].as_str().unwrap_or_default().is_empty());
        let turn_state = record.and_then(|entry| entry["state"].as_str());
        let blocked = session.activity["kind"] == "blocked" && session.activity["turnId"] == turn.turn_id;
        let phase = match turn_state {
            Some("blocked") => Phase::Blocked,
            Some("completed" | "failed") if blocked => Phase::Blocked,
            Some("completed") => Phase::Completed(record
                .and_then(|entry| entry["completedAtMs"].as_u64())
                .and_then(|millis| SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(millis)))
                .filter(|at| *at <= SystemTime::now())),
            Some("failed") => Phase::Failed,
            Some("interrupted") => Phase::Interrupted,
            _ if !session.turn_id.is_empty() && session.turn_id != turn.turn_id => Phase::Closed,
            _ => match session.state.as_str() {
                "waiting" => Phase::Waiting,
                "retrying" => Phase::Retrying,
                "connecting" | "offline" => Phase::Offline,
                "failed" => Phase::Failed,
                "interrupted" => Phase::Interrupted,
                "blocked" => Phase::Blocked,
                "exited" => Phase::Closed,
                "idle" if session.turn_id.is_empty() => Phase::Closed,
                _ => Phase::Running,
            },
        };
        Some(phase)
    }
}

struct Frame {
    phase: Phase,
    text: String,
}

impl Frame {
    fn capture(session: &Session, turn: &TurnStart) -> Option<Self> {
        let phase = Phase::capture(session, turn)?;
        Some(Self { phase, text: preview(&session.items, &turn.turn_id) })
    }
}

fn preview(items: &[Item], turn: &str) -> String {
    let mut text = String::new();
    let suffix = "\n…正文过长，请查看原会话";
    let limit = MAX_PREVIEW_BYTES - suffix.len();
    for item in items.iter().filter(|item| {
        item.kind == "assistant" && item.agent_id.is_empty() && item.turn_id == turn && !item.text.trim().is_empty()
    }) {
        if !text.is_empty() && !append_preview(&mut text, "\n\n", limit) {
            text.push_str(suffix);
            break;
        }
        if !append_preview(&mut text, &item.text, limit) {
            text.push_str(suffix);
            break;
        }
    }
    text
}

fn append_preview(text: &mut String, addition: &str, limit: usize) -> bool {
    for character in addition.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')) {
        if text.len() + character.len_utf8() > limit { return false; }
        text.push(character);
    }
    true
}

fn status_text(agent: &str, key: SessionKey, phase: Phase) -> String {
    let status = format!("{} {} · 会话 #{}", agent_name(agent), phase.label(), key.id);
    match phase {
        Phase::Completed(at) => format!("{status}\n{}", completion_time(at.unwrap_or_else(SystemTime::now))),
        _ => status,
    }
}

fn text_element(id: Option<&str>, content: &str) -> Value {
    let mut text = json!({"tag":"plain_text", "content":content});
    if let Some(id) = id { text["element_id"] = json!(id); }
    json!({"tag":"div", "text":text})
}

fn progress_card(title: &str, agent: &str, key: SessionKey, frame: &Frame, link: Option<String>) -> Value {
    let mut elements = vec![
        text_element(Some(STATUS_ELEMENT), &status_text(agent, key, frame.phase)),
        text_element(Some(BODY_ELEMENT), &frame.text),
    ];
    if let Some(url) = link {
        elements.push(json!({
            "tag":"button", "type":"primary", "text":{"tag":"plain_text", "content":"打开原会话"},
            "behaviors":[{"type":"open_url", "default_url":url}],
        }));
        elements.push(text_element(None, remote_link_hint(&url)));
    }
    json!({
        "schema":"2.0",
        "config":{"update_multi":true, "streaming_mode":true,
            "streaming_config":{"print_frequency_ms":{"default":35}, "print_step":{"default":5}, "print_strategy":"fast"}},
        "header":{"template":"blue", "title":{"tag":"plain_text", "content":title}},
        "body":{"elements":elements},
    })
}

struct Card {
    id: String,
    sequence: u32,
    frame: Frame,
}

impl Card {
    fn new(id: String, frame: Frame) -> Self {
        Self { id, sequence: 0, frame }
    }

    async fn configure(&mut self, api: &Api, streaming: bool, summary: &str) -> Result<(), ApiError> {
        self.sequence += 1;
        api.set_streaming(&self.id, self.sequence, streaming, summary).await
    }

    async fn write(&mut self, api: &Api, element: &str, text: &str) -> Result<(), ApiError> {
        self.sequence += 1;
        match api.stream_text(&self.id, element, self.sequence, text).await {
            Err(error) if error.stream_closed() => {
                self.configure(api, true, "生成中…").await?;
                self.sequence += 1;
                api.stream_text(&self.id, element, self.sequence, text).await
            }
            result => result,
        }
    }

    async fn follow(&mut self, api: &Api, turn: &ProgressTurn<'_>) -> Result<(), ApiError> {
        loop {
            let next = turn.frame();
            let phase = next.as_ref().map_or(Phase::Closed, |frame| frame.phase);
            if let Some(next) = next {
                // 历史刷新可能暂时移除实时条目，保留已经成功投递的正文。
                if !next.text.is_empty() && next.text != self.frame.text {
                    self.write(api, BODY_ELEMENT, &next.text).await?;
                    self.frame.text = next.text;
                }
            }
            if phase != self.frame.phase {
                self.write(api, STATUS_ELEMENT, &status_text(&turn.agent, turn.key, phase)).await?;
                self.frame.phase = phase;
            }
            if phase.is_final() { return self.configure(api, false, phase.label()).await; }
            tokio::time::sleep(SNAPSHOT_INTERVAL).await;
        }
    }
}

struct ProgressTurn<'a> {
    hub: &'a Hub,
    start: TurnStart,
    key: SessionKey,
    agent: String,
}

impl ProgressTurn<'_> {
    fn frame(&self) -> Option<Frame> {
        self.hub.read_session(&self.start.runtime_id, |session| Frame::capture(session, &self.start)).flatten()
    }

    async fn wait_for_completion(&self) -> Option<SystemTime> {
        loop {
            let changed = self.hub.changed.notified();
            let phase = self.hub.read_session(&self.start.runtime_id, |session| Phase::capture(session, &self.start)).flatten()?;
            match phase {
                Phase::Completed(at) => return Some(at.unwrap_or_else(SystemTime::now)),
                phase if phase.is_final() => return None,
                _ => changed.await,
            }
        }
    }

    async fn send_card(&self, state: &State, revision: u64, api: &Api, frame: Frame, title: &str, link: Option<String>) -> Result<(), ApiError> {
        let card_id = api.create_card(&progress_card(title, &self.agent, self.key, &frame, link)).await?;
        if !self.hub.read_session(&self.start.runtime_id, |session| session.session_id == self.start.session_id).unwrap_or(false) {
            return Ok(());
        }
        let content = json!({"type":"card", "data":{"card_id":card_id}});
        if !state.send_to_topic(revision, api, self.key, &content, &Uuid::new_v4().to_string()).await? { return Ok(()); }
        let mut card = Card::new(card_id, frame);
        let result = card.follow(api, self).await;
        if result.is_err() {
            let _ = card.configure(api, false, Phase::Stopped.label()).await;
        }
        result
    }
}

async fn run_turn(state: &State, app: &AppHandle, revision: u64, api: &Api, hub: &Hub, turn: TurnStart, permit: Option<OwnedSemaphorePermit>) {
    let Some((key, agent, agent_title, frame)) = hub.read_session(&turn.runtime_id, |session| {
        let frame = Frame::capture(session, &turn)?;
        let key = SessionKey { id: session.tab_id, generation: session.generation };
        Some((key, session.agent.clone(), session.title.clone(), frame))
    }).flatten() else { return };
    let send_title = {
        let inner = state.inner.lock().unwrap();
        if inner.revision != revision || !inner.config.enabled || !inner.config.stream_progress { return; }
        inner.config.send_title
    };
    let title = {
        let sessions = state.sessions.lock().unwrap();
        let Some(open) = sessions.opened.get(&key) else { return };
        let title = if open.title.is_empty() { &agent_title } else { &open.title };
        let title: String = title.chars().filter(|c| !c.is_control()).take(100).collect();
        if send_title && !title.trim().is_empty() { title } else { "终端会话".into() }
    };
    let turn = ProgressTurn { hub, start: turn, key, agent };
    let error = if let Some(permit) = permit {
        let link = app.state::<crate::remote::RemoteState>().current().and_then(|remote| remote.shared_link(key.id, key.generation));
        let result = turn.send_card(state, revision, api, frame, &title, link).await;
        drop(permit);
        match result {
            Ok(()) => {
                state.set_progress(app, revision, None);
                return;
            }
            Err(error) => error.to_string(),
        }
    } else {
        "飞书实时进展已达并发上限".into()
    };
    state.set_progress(app, revision, Some(error));
    if let Some(at) = turn.wait_for_completion().await {
        state.deliver_completion(app, revision, api, Completion {
            key, title, agent: turn.agent, at, uuid: Uuid::new_v4().to_string(),
        }).await;
    }
}

pub(super) async fn deliver(
    state: State, app: AppHandle, revision: u64, api: Arc<Api>, hub: SharedHub,
    mut starts: mpsc::UnboundedReceiver<TurnStart>,
) {
    let mut active = JoinSet::new();
    let mut recent = VecDeque::new();
    let slots = Arc::new(Semaphore::new(MAX_ACTIVE_CARDS));
    loop {
        tokio::select! {
            result = starts.recv() => match result {
                Some(turn) if !recent.contains(&turn) => {
                    if recent.len() >= MAX_RECENT_TURNS { recent.pop_front(); }
                    recent.push_back(turn.clone());
                    let permit = slots.clone().try_acquire_owned().ok();
                    let (state, app, api, hub) = (state.clone(), app.clone(), api.clone(), hub.clone());
                    active.spawn(async move { run_turn(&state, &app, revision, &api, &hub, turn, permit).await });
                }
                Some(_) => {}
                None => break,
            },
            result = active.join_next(), if !active.is_empty() => {
                if let Some(Err(_)) = result {
                    state.set_progress(&app, revision, Some("飞书实时进展任务异常结束".into()));
                }
            },
        }
    }
}

#[cfg(test)]
mod tests;
