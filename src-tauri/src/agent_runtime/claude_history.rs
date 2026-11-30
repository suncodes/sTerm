use super::{hub::clipped, protocol::Item};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, BufRead, BufReader},
    path::{Component, Path, PathBuf, Prefix},
    sync::{Arc, Mutex},
    time::SystemTime,
};

pub(super) struct Transcript {
    pub path: PathBuf,
    session: String,
    cache: Mutex<Option<TranscriptCache>>,
}

struct TranscriptCache {
    len: u64,
    modified: Option<SystemTime>,
    rows: Arc<Vec<ArchiveItem>>,
}

struct ArchiveItem {
    item: Item,
    timestamp: String,
    prompt_id: String,
}

impl Transcript {
    pub fn new(session: &str, path: String) -> Option<Self> {
        uuid::Uuid::parse_str(session).ok()?;
        let path = PathBuf::from(path);
        if !path.is_absolute() || !local_drive(&path)
            || path.file_stem()?.to_str()? != session
            || path.extension()? != "jsonl"
            || path.parent()?.parent()?.file_name()? != "projects"
            || path.components().any(|part| matches!(part, Component::ParentDir))
        {
            return None;
        }
        Some(Self { path, session: session.into(), cache: Mutex::new(None) })
    }

    fn read(&self) -> io::Result<Arc<Vec<ArchiveItem>>> {
        let mut cache = self.cache.lock().unwrap();
        let canonical = self.path.canonicalize()?;
        if !local_drive(&canonical) || canonical.file_name() != self.path.file_name()
            || canonical.parent().and_then(Path::parent).and_then(Path::file_name) != Some("projects".as_ref())
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let file = File::open(canonical)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let len = metadata.len();
        let modified = metadata.modified().ok();
        if let Some(cached) = &*cache {
            if cached.len == len && cached.modified == modified {
                return Ok(cached.rows.clone());
            }
        }
        use io::Read;
        let rows = Arc::new(read_archive(BufReader::new(file.take(len)), &self.session)?);
        *cache = Some(TranscriptCache { len, modified, rows: rows.clone() });
        Ok(rows)
    }

    pub fn page(&self, before: Option<&Item>, cursor: Option<&str>, limit: usize) -> Result<(Vec<Item>, Option<String>), String> {
        let rows = match self.read() {
            Ok(rows) => rows,
            Err(error) if error.kind() == io::ErrorKind::NotFound && cursor.is_none() => return Ok((Vec::new(), None)),
            Err(_) => return Err("Claude 存档暂时无法读取".into()),
        };
        let end = if let Some(cursor) = cursor {
            rows.iter().position(|row| row.item.id == cursor).ok_or("历史分支已变化，请重新加载")?
        } else {
            before.and_then(|item| archive_boundary(&rows, item)).unwrap_or(rows.len())
        };
        let start = end.saturating_sub(limit);
        let next = (start > 0).then(|| rows[start].item.id.clone());
        Ok((rows[start..end].iter().map(|row| row.item.clone()).collect(), next))
    }
}

fn local_drive(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
}

fn archive_boundary(rows: &[ArchiveItem], item: &Item) -> Option<usize> {
    let prompt = item.data["promptId"].as_str().filter(|id| !id.is_empty());
    if let Some(index) = rows.iter().position(|row| row.item.id == item.id || prompt == Some(row.prompt_id.as_str())) {
        return Some(index);
    }
    let time = item.data["observedAt"].as_str()?;
    let index = rows.iter().rposition(|row| !row.timestamp.is_empty() && row.timestamp.as_str() < time).map_or(0, |index| index + 1);
    if item.kind == "user" && item.data["promptId"].is_null()
        && index > 0 && rows[index - 1].item.kind == "user"
        && rows[index - 1].item.text == item.text
    {
        return Some(index - 1);
    }
    Some(index)
}

fn read_archive(mut reader: impl BufRead, session: &str) -> io::Result<Vec<ArchiveItem>> {
    let mut nodes = HashMap::new();
    let mut head = String::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 { break; }
        let Ok(mut record) = serde_json::from_slice::<Value>(&line) else { continue };
        let kind = record["type"].as_str().unwrap_or_default();
        if record["sessionId"] != session || record["isSidechain"] == true
            || !matches!(kind, "user" | "assistant" | "system" | "attachment" | "progress")
        {
            continue;
        }
        let Some(id) = record["uuid"].as_str() else { continue };
        if matches!(kind, "user" | "assistant" | "system") { head = id.into(); }
        let id = id.to_owned();
        if let Some(fields) = record.as_object_mut() {
            fields.retain(|name, _| matches!(name.as_str(), "type" | "subtype" | "uuid" | "parentUuid"
                | "logicalParentUuid" | "message" | "timestamp" | "promptId" | "isMeta" | "isCompactSummary"
                | "isVisibleInTranscriptOnly" | "isApiErrorMessage"));
        }
        nodes.insert(id, record);
    }

    let mut branch = Vec::new();
    let mut seen = HashSet::new();
    while seen.insert(head.clone()) {
        let Some(record) = nodes.remove(&head) else { break };
        head = record["parentUuid"].as_str()
            .or_else(|| record["logicalParentUuid"].as_str()).unwrap_or_default().to_owned();
        branch.push(record);
    }

    let mut rows: Vec<ArchiveItem> = Vec::new();
    let mut tools = HashMap::<String, usize>::new();
    let mut turn = String::new();
    for record in branch.into_iter().rev() {
        let id = record["uuid"].as_str().unwrap_or_default();
        let kind = record["type"].as_str().unwrap_or_default();
        if kind == "system" && record["subtype"] == "compact_boundary" {
            rows.push(archived(&record, Item {
                id: format!("archive:{id}"), kind: "activity".into(), title: "上下文已压缩".into(),
                status: "completed".into(), data: json!({"type":"contextCompaction"}), ..Item::default()
            }));
            continue;
        }
        if !matches!(kind, "user" | "assistant") || record["isMeta"] == true
            || record["isCompactSummary"] == true || record["isVisibleInTranscriptOnly"] == true
            || record["isApiErrorMessage"] == true
        {
            continue;
        }
        let normalized = record["message"]["content"].as_str().map(|text| vec![json!({"type":"text","text":text})]);
        let content = normalized.as_deref().or_else(|| record["message"]["content"].as_array().map(Vec::as_slice)).unwrap_or_default();
        if kind == "user" && content.iter().any(|block| block["type"] == "text" && visible_text(&block["text"], true).is_some()) {
            turn = format!("archive:{id}");
        }
        for (index, block) in content.iter().enumerate() {
            let mut item = Item { id: format!("archive:{id}:{index}"), status: "completed".into(), turn_id: turn.clone(), ..Item::default() };
            match block["type"].as_str().unwrap_or_default() {
                "text" => {
                    let Some(text) = visible_text(&block["text"], kind == "user") else { continue };
                    item.kind = kind.into();
                    item.text = clipped(text, 64 * 1024);
                }
                "thinking" => {
                    let Some(text) = block["thinking"].as_str().filter(|text| !text.trim().is_empty()) else { continue };
                    item.kind = "thinking".into();
                    item.text = clipped(text, 64 * 1024);
                }
                "tool_use" | "server_tool_use" => {
                    let Some(tool_id) = block["id"].as_str() else { continue };
                    if tools.contains_key(tool_id) { continue; }
                    tools.insert(tool_id.into(), rows.len());
                    item.id = tool_id.into();
                    item.kind = "tool".into();
                    item.title = clipped(block["name"].as_str().unwrap_or("工具"), 512);
                    item.data = json!({"type":"claudeTool","input":bounded_input(&block["input"])});
                }
                "tool_result" => {
                    if let Some(index) = block["tool_use_id"].as_str().and_then(|id| tools.get(id)) {
                        let call = &mut rows[*index].item;
                        call.text = clipped(&result_text(&block["content"]), 64 * 1024);
                        call.status = if block["is_error"] == true { "error" } else { "completed" }.into();
                    }
                    continue;
                }
                "image" | "document" | "audio" => {
                    item.kind = "image".into();
                    item.title = if block["type"] == "image" { "图片附件" } else { "媒体附件" }.into();
                    item.data = json!({"type":block["type"]});
                }
                _ => continue,
            }
            rows.push(archived(&record, item));
        }
    }
    Ok(rows)
}

fn archived(record: &Value, item: Item) -> ArchiveItem {
    ArchiveItem {
        item,
        timestamp: record["timestamp"].as_str().unwrap_or_default().into(),
        prompt_id: record["promptId"].as_str().unwrap_or_default().into(),
    }
}

fn visible_text(value: &Value, user: bool) -> Option<&str> {
    let mut text = value.as_str()?;
    if user {
        while let Some(remainder) = text.trim_start().strip_prefix("<system-reminder>") {
            let (_, tail) = remainder.split_once("</system-reminder>")?;
            text = tail.trim_start();
        }
        if [
            "<local-command-caveat>", "<local-command-stdout>", "<local-command-stderr>",
            "<command-name>", "<task-notification>",
        ].iter().any(|prefix| text.trim_start().starts_with(prefix)) {
            return None;
        }
    }
    (!text.trim().is_empty()).then_some(text)
}

fn bounded_input(value: &Value) -> Value {
    if serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= 24 * 1024) {
        return value.clone();
    }
    json!({
        "truncated":true,
        "command":value["command"].as_str().map(|text|clipped(text, 8192)),
        "description":value["description"].as_str().map(|text|clipped(text, 1024))
    })
}

fn result_text(content: &Value) -> String {
    if let Some(text) = content.as_str() { return text.into(); }
    content.as_array().into_iter().flatten().filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_follows_the_current_branch_across_compaction_and_pairs_tool_results() {
        let mut log = Vec::new();
        for (id, parent, kind, fields) in [
            ("old", Value::Null, "user", json!({"message":{"content":"real first prompt"}})),
            ("call", json!("old"), "assistant", json!({"message":{"content":[{"type":"tool_use","id":"tool-1","name":"Bash","input":{"command":"echo sample"}}]}})),
            ("result", json!("call"), "user", json!({"message":{"content":[{"type":"tool_result","tool_use_id":"tool-1","content":[{"type":"text","text":"sample"}]}]}})),
            ("abandoned", json!("old"), "assistant", json!({"message":{"content":"rewound branch"}})),
            ("after-compact", Value::Null, "system", json!({"subtype":"compact_boundary","logicalParentUuid":"result"})),
            ("summary", json!("after-compact"), "user", json!({"isCompactSummary":true,"message":{"content":"system compact summary"}})),
            ("new", json!("summary"), "user", json!({"message":{"content":[{"type":"text","text":"<system-reminder>hidden</system-reminder>\nreal newest prompt"}]}})),
            ("network", json!("new"), "api-request", json!({"message":{"content":"raw request"}})),
        ] {
            let mut row = json!({"sessionId":"session","uuid":id,"parentUuid":parent,"type":kind});
            row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
            serde_json::to_writer(&mut log, &row).unwrap();
            log.push(b'\n');
        }
        let items = read_archive(log.as_slice(), "session").unwrap().into_iter().map(|row|row.item).collect::<Vec<_>>();
        assert_eq!(items.iter().map(|item|item.text.as_str()).collect::<Vec<_>>(), ["real first prompt", "sample", "", "real newest prompt"]);
        assert_eq!(items[1].id, "tool-1");
        assert_eq!(items[1].data["input"]["command"], "echo sample");
        assert_eq!(items[2].data["type"], "contextCompaction");
    }
}
