//! 只读查询 AGY 原生会话摘要，复用 Windows 自带的 SQLite，避免启动额外 CLI 进程。
use std::{ffi::{c_char, c_int, c_void, CString}, path::{Path, PathBuf}};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_OPEN_READONLY: c_int = 1;

#[link(name = "winsqlite3")]
extern "C" {
    fn sqlite3_open_v2(filename: *const c_char, database: *mut *mut c_void, flags: c_int, vfs: *const c_char) -> c_int;
    fn sqlite3_close_v2(database: *mut c_void) -> c_int;
    fn sqlite3_busy_timeout(database: *mut c_void, milliseconds: c_int) -> c_int;
    fn sqlite3_prepare_v2(database: *mut c_void, sql: *const c_char, length: c_int, statement: *mut *mut c_void, tail: *mut *const c_char) -> c_int;
    fn sqlite3_finalize(statement: *mut c_void) -> c_int;
    fn sqlite3_step(statement: *mut c_void) -> c_int;
    fn sqlite3_column_text(statement: *mut c_void, column: c_int) -> *const u8;
    fn sqlite3_column_bytes(statement: *mut c_void, column: c_int) -> c_int;
    fn sqlite3_column_int64(statement: *mut c_void, column: c_int) -> i64;
}

struct Database(*mut c_void);
impl Drop for Database {
    fn drop(&mut self) { unsafe { sqlite3_close_v2(self.0); } }
}

impl Database {
    fn open(path: &Path, flags: c_int) -> Option<Self> {
        let name = CString::new(path.to_str()?).ok()?;
        let mut handle = std::ptr::null_mut();
        let result = unsafe { sqlite3_open_v2(name.as_ptr(), &mut handle, flags, std::ptr::null()) };
        if handle.is_null() { return None; }
        let database = Self(handle);
        if result != SQLITE_OK { return None; }
        unsafe { sqlite3_busy_timeout(database.0, 100); }
        Some(database)
    }

    fn prepare(&self, sql: &str) -> Option<Statement<'_>> {
        let sql = CString::new(sql).ok()?;
        let mut handle = std::ptr::null_mut();
        // SQLite 在 prepare 返回前完成 SQL 文本解析；语句存续期间保持数据库句柄有效。
        let result = unsafe { sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut handle, std::ptr::null_mut()) };
        if handle.is_null() { return None; }
        let statement = Statement { handle, _database: self };
        (result == SQLITE_OK).then_some(statement)
    }
}

struct Statement<'a> { handle: *mut c_void, _database: &'a Database }
impl Drop for Statement<'_> {
    fn drop(&mut self) { unsafe { sqlite3_finalize(self.handle); } }
}

impl Statement<'_> {
    fn step(&self) -> c_int { unsafe { sqlite3_step(self.handle) } }

    fn text(&self, column: c_int, limit: usize) -> Option<String> {
        // SQLite 返回的文本仅在下一次 step/finalize 前有效，立即复制有界内容。
        let pointer = unsafe { sqlite3_column_text(self.handle,column) };
        if pointer.is_null() { return None; }
        let length = usize::try_from(unsafe { sqlite3_column_bytes(self.handle,column) }).ok()?;
        if length > limit { return None; }
        let bytes = unsafe { std::slice::from_raw_parts(pointer,length) };
        String::from_utf8(bytes.to_vec()).ok()
    }

    fn integer(&self, column: c_int) -> i64 { unsafe { sqlite3_column_int64(self.handle,column) } }
}

pub(crate) struct Summary {
    pub id: String,
    pub title: Option<String>,
    pub last_used: u64,
    pub paths: Vec<PathBuf>,
}

pub(crate) fn read(path: &Path) -> Option<Vec<Summary>> {
    let database = Database::open(path, SQLITE_OPEN_READONLY)?;
    let statement = database.prepare("SELECT conversation_id, substr(coalesce(nullif(title,''),preview,''),1,512),
        cast((julianday(last_modified_time)-2440587.5)*86400000 as integer), workspace_uris
        FROM conversation_summaries WHERE parent_conversation_id='' AND step_count>0
        AND app_data_dir IN ('','antigravity-cli')")?;
    let mut result = Vec::new();
    loop {
        match statement.step() {
            SQLITE_DONE => return Some(result),
            SQLITE_ROW => {},
            _ => return None,
        }
        let Some(id)=statement.text(0,128).filter(|id|uuid::Uuid::parse_str(id).is_ok()) else { continue };
        let Some(workspace)=statement.text(3,1024*1024) else { continue };
        let Ok(uris)=serde_json::from_str::<Vec<String>>(&workspace) else { continue };
        let paths=uris.iter().filter_map(|uri|url::Url::parse(uri).ok()?.to_file_path().ok()).collect::<Vec<_>>();
        if paths.is_empty() { continue; }
        result.push(Summary { id, title:statement.text(1,4096).filter(|value|!value.trim().is_empty()),
            last_used:statement.integer(2).max(0) as u64, paths });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn reads_only_saved_cli_root_conversations_and_decodes_workspace_uris() {
        let dir=TempDir::new();
        let path=dir.path().join("conversation_summaries.db");
        let database=Database::open(&path,2|4).unwrap(); // 隔离测试中创建原生摘要结构。
        let schema="CREATE TABLE conversation_summaries(conversation_id text,title text,preview text,last_modified_time text,workspace_uris text,parent_conversation_id text,step_count integer,app_data_dir text)";
        assert_eq!(database.prepare(schema).unwrap().step(),SQLITE_DONE);
        let id=uuid::Uuid::new_v4().to_string();
        let insert=format!("INSERT INTO conversation_summaries VALUES ('{id}','Native title','','2026-12-23 03:00:58.500+00:00','[\"file:///D:/work%20project\"]','',2,'antigravity-cli'),
        ('{}','Child','','2026-12-23 03:00:58+00:00','[\"file:///D:/work\"]','{id}',2,'antigravity-cli'),
        ('{}','App','','2026-12-23 03:00:58+00:00','[\"file:///D:/work\"]','',2,'antigravity')",uuid::Uuid::new_v4(),uuid::Uuid::new_v4());
        assert_eq!(database.prepare(&insert).unwrap().step(),SQLITE_DONE);
        drop(database);
        let rows=read(&path).unwrap();
        assert_eq!(rows.len(),1);
        assert_eq!(rows[0].id,id);
        assert_eq!(rows[0].title.as_deref(),Some("Native title"));
        assert_eq!(crate::paths::key(&rows[0].paths[0].to_string_lossy()),crate::paths::key(r"D:\work project"));
        assert!(rows[0].last_used>0);
    }
}
