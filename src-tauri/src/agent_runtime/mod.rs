//! Agent 模式运行时入口；与远程网页的启停解耦。
pub mod protocol;
mod interactions;
mod presentation;
pub(crate) mod hub;
mod bridge;
mod compatibility;
mod antigravity;
mod antigravity_mapping;
mod antigravity_transcript;
mod claude_history;
mod history;
pub(crate) mod linux;
mod transport;
pub(crate) mod shell;
mod codex;
mod codex_proxy;
mod codex_mapping;
mod codex_block;
mod codex_events;
pub(crate) mod launcher;
pub mod web;
#[cfg(debug_assertions)]
pub mod dev;

use hub::SharedHub;

#[derive(Default)]
pub struct State {
    pub hub: SharedHub,
    pub shell: shell::ShellState,
    pub linux: linux::LinuxState,
    agy: antigravity::AgyState,
    bridge: tokio::sync::Mutex<Option<bridge::Bridge>>,
    codex: tokio::sync::Mutex<Option<launcher::CodexServer>>,
}

impl State {
    pub(crate) fn agy_terminal_event(&self, tab:u32, generation:u32, event:crate::agent_turn::AgentEvent) {
        if let Some(runtime) = self.hub.remote_agy_runtime(tab,generation) { self.agy.terminal_event(&runtime,event); }
    }

    async fn bridge(&self, claude: bool) -> Result<String, String> {
        let mut current = self.bridge.lock().await;
        if current.is_none() {
            *current = Some(bridge::Bridge::start(self.hub.clone(), self.agy.clone()).await?);
        }
        let bridge = current.as_mut().unwrap();
        if claude && !bridge.claude_expiry_started {
            bridge.claude_expiry_started = true;
            let weak = std::sync::Arc::downgrade(&self.hub);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    let Some(hub) = weak.upgrade() else { break };
                    hub.expire_connections();
                }
            });
        }
        Ok(bridge.address.clone())
    }

    pub fn retire(&self, tab: u32, generation: u32) {
        self.shell.retire(tab,generation);
        self.linux.retire(tab,generation);
        self.hub.retire(tab, generation);
    }

    pub fn stop(&self) {
        self.shell.stop();
        self.linux.stop();
        if let Ok(mut server) = self.codex.try_lock() { *server = None; }
    }
}

pub(crate) fn agy_title_callback() { antigravity::title_callback(); }

#[tauri::command]
pub fn agent_runtime_list(window: tauri::WebviewWindow, state: tauri::State<State>) -> Result<serde_json::Value, String> {
    if window.label() != "main" { return Err("仅主窗口可管理 Agent".into()); }
    Ok(state.hub.list(false))
}

#[tauri::command]
pub fn agent_runtime_share(window: tauri::WebviewWindow, state: tauri::State<State>, runtime_id: String, generation: u32, shared: bool, allow_control: bool) -> Result<(), String> {
    if window.label() != "main" { return Err("仅主窗口可修改分享".into()); }
    state.hub.share(&runtime_id, generation, shared, allow_control)
}
