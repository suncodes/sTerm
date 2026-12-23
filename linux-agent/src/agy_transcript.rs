//! AGY 独立模式未公开后端凭据时，读取原生 title 回调对应的存档。
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::SystemTime,
};

const BLOCK_SIZE: usize = 64 * 1024;
const MAX_LINE: usize = 4 * 1024 * 1024;
const PAGE_BYTES: usize = 1024 * 1024;

fn path(directory: &Path, conversation: &str) -> Result<PathBuf, String> {
    if conversation.len() != 36 || !conversation.bytes().enumerate().all(|(index, byte)| {
        if [8, 13, 18, 23].contains(&index) { byte == b'-' } else { byte.is_ascii_hexdigit() }
    }) {
        return Err("无效 Antigravity 会话身份".into());
    }
    Ok(directory.join("brain").join(conversation).join(".system_generated/logs/transcript.jsonl"))
}

pub fn revision(directory: &Path, conversation: &str, reported: &str) -> Option<String> {
    let expected = path(directory, conversation).ok()?;
    if expected != Path::new(reported) { return None; }
    let metadata = fs::metadata(expected).ok()?;
    if !metadata.is_file() { return None; }
    let modified = metadata.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    Some(format!("{}:{}", metadata.len(), modified.as_nanos()))
}

pub fn page(directory: &Path, conversation: &str, before: Option<u32>, limit: usize) -> Result<Value, String> {
    let empty = || json!({"rows":[],"hasMore":false,"anchor":null});
    let directory = directory.canonicalize().map_err(|_| "Antigravity 用户目录不可用")?;
    let expected = path(&directory, conversation)?;
    match expected.canonicalize() {
        Ok(canonical) if canonical == expected => {},
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(empty()),
        _ => return Err("Antigravity 存档路径不匹配".into()),
    }
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(expected).map_err(|_| "Antigravity 存档暂时无法读取")?;
    if !file.metadata().map_err(|_| "Antigravity 存档不可用")?.is_file() {
        return Err("无效 Antigravity 存档".into());
    }
    read_page(file, before, limit).map_err(|_| "Antigravity 存档读取失败".into())
}

fn is_user(row: &Value) -> bool {
    row["type"] == "USER_INPUT" && row["source"] == "USER_EXPLICIT"
}

fn bounded_row(mut row: Value) -> Value {
    if let Some(object) = row.as_object_mut() {
        object.retain(|key, _| matches!(key.as_str(), "step_index" | "source" | "type" | "status" | "created_at" | "content"));
    }
    let content = row["content"].as_str().unwrap_or_default();
    let content = if is_user(&row) {
        content.strip_prefix("<USER_REQUEST>\n").and_then(|body|body.rsplit_once("\n</USER_REQUEST>")).map_or(content, |(body, _)|body)
    } else { content };
    row["content"] = if content.len() > 64 * 1024 {
        let mut end = 64 * 1024 - 32;
        while !content.is_char_boundary(end) { end -= 1; }
        json!(format!("{}\n…内容已截断", &content[..end]))
    } else { json!(content) };
    row
}

fn read_page(mut file: impl Read + Seek, before: Option<u32>, limit: usize) -> std::io::Result<Value> {
    let mut position = file.seek(SeekFrom::End(0))?;
    let mut partial = Vec::new();
    let mut skip_tail = false;
    let mut rows: Vec<Value> = Vec::new();
    let mut anchor = None;
    let mut has_more = false;
    let mut used = 0;

    // 从末尾读取连续的完整 JSON 行，实时更新通常只涉及最后一个块。
    'blocks: while position > 0 {
        let size = position.min(BLOCK_SIZE as u64) as usize;
        position -= size as u64;
        let mut chunk = vec![0; size];
        file.seek(SeekFrom::Start(position))?;
        file.read_exact(&mut chunk)?;
        let first = chunk.iter().position(|byte| *byte == b'\n');
        if position > 0 && first.is_none() {
            if !skip_tail && size + partial.len() <= MAX_LINE {
                chunk.append(&mut partial);
                partial = chunk;
            } else { partial.clear(); skip_tail = true; }
            continue;
        }
        let begin = if position == 0 { 0 } else { first.unwrap() + 1 };
        let end = if skip_tail {
            skip_tail = false;
            chunk.iter().rposition(|byte| *byte == b'\n').map_or(0, |index| index + 1)
        } else {
            chunk.append(&mut partial);
            chunk.len()
        };
        if begin <= end {
            for line in chunk[begin..end].rsplit(|byte| *byte == b'\n') {
                if line.is_empty() || line.len() > MAX_LINE { continue; }
                let Ok(row) = serde_json::from_slice::<Value>(line) else { continue; };
                let Some(index) = row["step_index"].as_u64().and_then(|index| u32::try_from(index).ok()) else { continue; };
                if before.is_some_and(|before| index >= before) { continue; }
                let row = bounded_row(row);
                let bytes = serde_json::to_vec(&row).map_or(PAGE_BYTES, |bytes| bytes.len());
                if !has_more && (rows.is_empty() || rows.len() < limit && used + bytes <= PAGE_BYTES) {
                    used += bytes;
                    rows.push(row);
                    continue;
                }
                has_more = true;
                if rows.last().is_some_and(is_user) { break 'blocks; }
                if is_user(&row) { anchor = Some(row); break 'blocks; }
            }
        }
        partial = if position > 0 { chunk[..begin - 1].to_vec() } else { Vec::new() };
    }
    rows.reverse();
    Ok(json!({"rows":rows,"hasMore":has_more,"anchor":anchor}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn transcript_pages_keep_the_prompt_and_native_step_boundary() {
        let mut data = Vec::new();
        for index in 0..5 {
            let row = if index == 0 { json!({"step_index":0,"type":"USER_INPUT","source":"USER_EXPLICIT",
                "content":"<USER_REQUEST>\nfirst\n\nsecond\n</USER_REQUEST>\n<ADDITIONAL_METADATA>private metadata</ADDITIONAL_METADATA>"}) }
                else { json!({"step_index":index,"type":"PLANNER_RESPONSE","content":"字".repeat(BLOCK_SIZE)}) };
            serde_json::to_writer(&mut data,&row).unwrap();
            data.push(b'\n');
        }
        data.extend_from_slice(b"{\"step_index\":5");
        let last = read_page(Cursor::new(&data),None,2).unwrap();
        assert_eq!(last["rows"][0]["step_index"],3);
        assert_eq!(last["rows"][1]["step_index"],4);
        assert_eq!(last["anchor"]["content"],"first\n\nsecond");
        assert_eq!(last["hasMore"],true);
        let older = read_page(Cursor::new(&data),Some(3),3).unwrap();
        assert_eq!(older["rows"][0]["content"],"first\n\nsecond");
        assert_eq!(older["rows"][2]["step_index"],2);
        assert_eq!(older["hasMore"],false);
    }
}
