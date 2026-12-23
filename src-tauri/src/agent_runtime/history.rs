use super::{claude_history::Transcript, codex::Client, hub::clipped, protocol::Item};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::hmac;
use serde::Serialize;
use serde_json::json;
use std::sync::{Arc, Weak};

pub(super) const PAGE_SIZE: usize = 60;

#[derive(Clone)]
pub(super) enum Source {
    Codex(Weak<Client>),
    Claude(Arc<Transcript>),
    Agy(Arc<super::antigravity::Client>),
    AgyTranscript(Arc<super::antigravity_transcript::Transcript>),
}

pub(super) struct Access {
    pub source: Source,
    pub key: uuid::Uuid,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page {
    pub items: Vec<Item>,
    pub next_cursor: Option<String>,
}

impl Access {
    pub async fn page(self, session: &str, before: Option<Item>, cursor: Option<&str>, limit: usize) -> Result<Page, String> {
        let signer = hmac::Key::new(hmac::HMAC_SHA256, self.key.as_bytes());
        let cursor = cursor.map(|cursor| decode_cursor(&signer, cursor)).transpose()?;
        let (mut items, next) = match self.source {
            Source::Codex(client) => {
                let client = client.upgrade().ok_or("Codex 本地后端已退出")?;
                client.history_page(session, before.as_ref().map(|item| item.id.as_str()), cursor.as_deref(), limit).await?
            }
            Source::Claude(transcript) => tokio::task::spawn_blocking(move || transcript.page(before.as_ref(), cursor.as_deref(), limit))
                .await.map_err(|_| "Claude 存档读取失败")??,
            Source::Agy(client) => client.history_page(session, before.as_ref().map(|item| item.id.as_str()), cursor.as_deref(), limit).await?,
            Source::AgyTranscript(transcript) => transcript.history_page(session, before.as_ref().map(|item| item.id.as_str()), cursor.as_deref(), limit).await?,
        };
        for item in &mut items {
            if item.text.len() > 64 * 1024 { item.text = clipped(&item.text, 64 * 1024); }
            if item.title.len() > 512 { item.title = clipped(&item.title, 512); }
            if serde_json::to_vec(&item.data).is_ok_and(|bytes| bytes.len() > 48 * 1024) {
                item.data = json!({
                    "type":item.data["type"], "truncated":true,
                    "path":item.data["path"], "savedPath":item.data["savedPath"],
                    "command":item.data["command"].as_str().map(|command|clipped(command, 8192)),
                    "exitCode":item.data["exitCode"]
                });
            }
        }
        Ok(Page { items, next_cursor: next.map(|cursor| encode_cursor(&signer, &cursor)) })
    }
}

fn encode_cursor(signer: &hmac::Key, cursor: &str) -> String {
    format!("{}.{}", URL_SAFE_NO_PAD.encode(cursor), URL_SAFE_NO_PAD.encode(hmac::sign(signer, cursor.as_bytes())))
}

fn decode_cursor(signer: &hmac::Key, token: &str) -> Result<String, String> {
    let error = "历史游标已过期，请重新加载会话";
    let (value, signature) = token.split_once('.').ok_or(error)?;
    let cursor = URL_SAFE_NO_PAD.decode(value).map_err(|_| error)?;
    let signature = URL_SAFE_NO_PAD.decode(signature).map_err(|_| error)?;
    hmac::verify(signer, &cursor, &signature).map_err(|_| error)?;
    String::from_utf8(cursor).map_err(|_| error.into())
}
