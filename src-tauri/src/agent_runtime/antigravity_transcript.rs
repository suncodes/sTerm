//! Linux AGY 未提供独立后端发现文件时使用原生存档。
use super::{hub::clipped, protocol::Item, transport::Connection};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Weak;

pub(super) struct Transcript {
    connection: Weak<Connection>,
    runtime: String,
    pid: u32,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page {
    rows: Vec<Row>,
    anchor: Option<Row>,
    pub(super) has_more: bool,
}

#[derive(Deserialize)]
struct Row {
    step_index: u32,
    #[serde(default)] source: String,
    #[serde(default, rename = "type")] kind: String,
    #[serde(default)] status: String,
    #[serde(default)] created_at: String,
    #[serde(default)] content: String,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Turn {
    pub(super) id: String,
    pub(super) started_at: Option<u64>,
    pub(super) last_at: Option<u64>,
}

impl Transcript {
    pub(super) fn new(connection: Weak<Connection>, runtime: &str, pid: u32) -> Self {
        Self { connection, runtime: runtime.into(), pid }
    }

    pub(super) async fn page(&self, conversation: &str, before: Option<u32>, limit: usize) -> Result<Page, String> {
        let connection = self.connection.upgrade().ok_or("WSL 会话已断开")?;
        let value = connection.call("agy_transcript", json!({"runtimeId":self.runtime,"pid":self.pid,
            "conversationId":conversation,"before":before,"limit":limit})).await?;
        serde_json::from_value(value).map_err(|_| "无法解析 Antigravity 存档".into())
    }

    pub(super) async fn history_page(&self, conversation: &str, before: Option<&str>, cursor: Option<&str>, limit: usize) -> Result<(Vec<Item>, Option<String>), String> {
        let before = cursor.or(before).map(|id| {
            id.strip_prefix(conversation).and_then(|id|id.strip_prefix(':')).and_then(|index|index.parse::<u32>().ok())
                .ok_or("Antigravity 历史游标已变化")
        }).transpose()?;
        let page = self.page(conversation, before, limit).await?;
        let next = page.has_more.then(||page.rows.first().map(|row|format!("{conversation}:{}",row.step_index))).flatten();
        Ok((page.project(conversation).0, next))
    }
}

impl Row {
    fn user(&self) -> bool { self.kind == "USER_INPUT" && self.source == "USER_EXPLICIT" }

    fn timestamp(&self) -> Option<u64> {
        let time = time::OffsetDateTime::parse(&self.created_at, &time::format_description::well_known::Rfc3339).ok()?;
        u64::try_from(time.unix_timestamp_nanos() / 1_000_000).ok()
    }

    fn turn(&self, conversation: &str) -> Turn {
        Turn { id:format!("{conversation}:{}:{}",self.step_index,self.created_at), started_at:self.timestamp(), last_at:self.timestamp() }
    }

    fn item(&self, conversation: &str, turn: &Turn) -> Option<Item> {
        let (kind, title, data) = match self.kind.as_str() {
            "USER_INPUT" if self.user() => ("user", "", Value::Null),
            "PLANNER_RESPONSE" => ("assistant", "", Value::Null),
            "THINKING" => ("thinking", "思考", json!({"type":"reasoning"})),
            "RUN_COMMAND" => ("tool", "执行命令", json!({"type":"commandExecution"})),
            "ASK_QUESTION" => ("tool", "提问", json!({"type":"askQuestion"})),
            "GENERIC" => ("tool", "工具", json!({"type":"toolCall"})),
            "ERROR" => ("activity", "Agent 错误", Value::Null),
            _ => return None,
        };
        if self.content.trim().is_empty() { return None; }
        let status = match self.status.as_str() {
            "DONE" => "completed", "RUNNING" | "GENERATING" => "running", "WAITING" => "waiting",
            "CANCELED" | "INTERRUPTED" => "interrupted", "ERROR" | "INVALID" => "failed", _ => "unknown",
        };
        Some(Item { id:format!("{conversation}:{}",self.step_index), kind:kind.into(), title:title.into(),
            text:clipped(&self.content,64*1024), status:status.into(), turn_id:turn.id.clone(), data, ..Default::default() })
    }
}

impl Page {
    pub(super) fn project(&self, conversation: &str) -> (Vec<Item>, Turn) {
        let mut turn = self.anchor.as_ref().filter(|row|row.user()).map(|row|row.turn(conversation)).unwrap_or_default();
        let mut items = Vec::new();
        for row in &self.rows {
            if row.user() { turn = row.turn(conversation); }
            if let Some(at) = row.timestamp() { turn.last_at = Some(at); }
            if let Some(item) = row.item(conversation, &turn) { items.push(item); }
        }
        (items, turn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_turn_identity_survives_pagination_and_new_user_input() {
        let page: Page = serde_json::from_value(json!({"hasMore":true,
            "anchor":{"step_index":4,"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-23T06:00:00Z"},
            "rows":[{"step_index":5,"type":"PLANNER_RESPONSE","content":"old reply"},
                {"step_index":6,"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-23T06:00:01Z","content":"new question"},
                {"step_index":7,"type":"PLANNER_RESPONSE","content":"new reply"}]})).unwrap();
        let (items,turn) = page.project("native");
        assert_ne!(items[0].turn_id,turn.id);
        assert_eq!(items[1].turn_id,turn.id);
        assert_eq!(items[2].turn_id,turn.id);
        assert_eq!(items[2].id,"native:7");
        assert_eq!(turn.started_at,Some(1798005601000));
    }
}
