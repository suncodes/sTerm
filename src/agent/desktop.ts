import { invoke } from "@tauri-apps/api/core";
import type { TabManager } from "../terminal/tabmanager";
import type { RemoteController } from "../remote/controller";
import type { AgentRoster } from "./types";

/** 接入状态使用缓存随标签同步切换，后台同步不占用终端空间。 */
export function setupAgentAccess(tabs: TabManager, remote: RemoteController): () => void {
  const status = document.getElementById("status-remote") as HTMLButtonElement;
  status.onclick = () => window.dispatchEvent(new CustomEvent("sterm-open-settings", { detail: { page: "remote" } }));
  function render(): void {
    status.hidden = !remote.status;
    if (!remote.status) { status.title = ""; status.removeAttribute("aria-label"); return; }
    const session = tabs.active;
    const row = session && remote.agents.find(row => row.tabId === session.id && row.generation === session.remoteInfo().generation);
    const lines = ["远程访问已开启"];
    if (session) {
      lines.push("当前会话：" + session.title);
      lines.push("终端分享：" + (!session.isRemoteShared ? "未分享" : session.isRemoteSyncing ? "正在重新同步画面" : session.isRemoteControllable ? "允许接管后输入" : "网页只读"));
      lines.push("Agent 接入：" + (!row ? "未接入" : row.state === "exited" ? "已结束" : row.state === "offline" ? "连接已断开" : "已接入"));
      if (row && row.state !== "exited") lines.push("Agent 分享：" + (!row.shared ? "未分享" : row.allowControl ? "网页允许操作" : "网页只读"));
    } else lines.push("当前没有终端会话");
    lines.push("点击打开远程访问设置");
    status.title = lines.join("\n");
    status.setAttribute("aria-label", lines.join("，"));
  }
  remote.subscribe(render);
  let updating = false;
  async function refresh(): Promise<void> {
    if (updating) return;
    updating = true;
    try {
      const result = await invoke<AgentRoster>("agent_runtime_list");
      await remote.updateAgents(result.sessions);
    } catch (error) { console.warn("同步 Agent 接入状态失败", error); }
    finally { updating = false; }
  }
  render();
  window.setInterval(() => void refresh(), 1000);
  void refresh();
  return render;
}
