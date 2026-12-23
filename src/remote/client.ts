import "@xterm/xterm/css/xterm.css";
import "./mobile.css";
import { Terminal } from "@xterm/xterm";
import { terminalKey, terminalInput, notificationSessionKey, type SharedSession, type TerminalModifiers } from "./types";
import { TerminalMirror } from "./mirror";
import { AGENT_STATUS_LABELS } from "../terminal/agentstate";
import { InputHistory, INPUT_HISTORY_KEY } from "./history";
import { HistoryPanel } from "./historypanel";
import { RemoteLogin, pairRemoteBrowser, type AuthStatus } from "./login";
import { KeyRepeat } from "./keyrepeat";

const element = <ElementType extends HTMLElement>(id: string): ElementType => document.getElementById(id) as ElementType;
const app = element("remote-app");
const connection = element("connection");
const draft = element<HTMLTextAreaElement>("draft");
const scroll = element("screen-scroll");
const backdrop = element("sheet-backdrop");
const terminal = new Terminal({
  cols: 80, rows: 24, fontSize: 13, fontFamily: '"Cascadia Mono", Consolas, "Microsoft YaHei UI", monospace',
  scrollback: 1000, disableStdin: true, cursorBlink: false,
  theme: {
    background: "#000000", foreground: "#CCCCCC", cursor: "#FFFFFF", cursorAccent: "#0C0C0C",
    selectionBackground: "#FFFFFF", selectionForeground: "#000000",
    black: "#0C0C0C", red: "#C50F1F", green: "#13A10E", yellow: "#C19C00",
    blue: "#0037DA", magenta: "#881798", cyan: "#3A96DD", white: "#CCCCCC",
    brightBlack: "#767676", brightRed: "#E74856", brightGreen: "#16C60C", brightYellow: "#F9F1A5",
    brightBlue: "#3B78FF", brightMagenta: "#B4009E", brightCyan: "#61D6D6", brightWhite: "#F2F2F2",
  },
});
terminal.open(element("screen"));
const mirror = new TerminalMirror(terminal, updateSize);
const drafts = new Map<string, string>();
const undoDrafts = new Map<string, string>();
const inputHistory = new InputHistory();
const historyPanel = new HistoryPanel(element("history-panel"), inputHistory, recallHistory);

let socket: WebSocket | undefined;
let retryTimer: number | undefined;
let heartbeat: number | undefined;
let resizeTimer: number | undefined;
let reconnectDelay = 1000;
let shared: SharedSession[] = [];
let current: SharedSession | undefined;
let attachedKey = "";
let linkedSessionKey = notificationSessionKey(location.hash);
let clientId = "";
let screenReady = false;
let lastSeq = 0;
let awaitingSnapshot = true;
let modifiers: TerminalModifiers = {};
const modifierNames = ["ctrl", "shift", "alt"] as const;
const keyRepeat = new KeyRepeat();
let heldKey: { button: HTMLButtonElement; pointerId: number } | undefined;
let wasControlling = false;
let revoked = false;
let sessionsKey = "";
let sheetFocus: HTMLElement | null = null;
let connectAttempt = 0;
const login = new RemoteLogin(element("login-panel"), () => { revoked = false; void connect(); });

const sessionKey = (session: SharedSession): string => session.id + "/" + session.generation;
const connected = (): boolean => socket?.readyState === WebSocket.OPEN;
function showNotice(text = ""): void {
  element("notice").textContent = text;
  element("notice").hidden = !text;
}
function connectionState(text: string, state: string): void {
  connection.textContent = text;
  connection.dataset.state = state;
}
function send(message: unknown): boolean {
  if (!socket || socket.readyState !== WebSocket.OPEN || socket.bufferedAmount > 32 * 1024) return false;
  socket.send(JSON.stringify(message));
  return true;
}
function ownsControl(): boolean {
  return screenReady && connected() && Boolean(current?.allowControl && current.controller === clientId && current.epoch);
}
function setModifiers(next: TerminalModifiers): void {
  modifiers = next;
  for (const name of modifierNames) element(`${name}-key`).setAttribute("aria-pressed", String(Boolean(next[name])));
}
function resetKeyState(): void {
  stopKeyRepeat();
  setModifiers({});
}
function updateStatusDot(dot: HTMLElement, status: SharedSession["agentStatus"]): string {
  const label = status ? AGENT_STATUS_LABELS[status] ?? "" : "";
  dot.dataset.status = status ?? "none";
  dot.hidden = !label;
  dot.title = label;
  dot.setAttribute("aria-hidden", "true");
  return label;
}
function syncControls(): void {
  const controls = ownsControl();
  const available = screenReady && connected() && Boolean(current);
  app.dataset.controlling = String(controls);
  element("claim").hidden = controls || !current?.allowControl;
  element<HTMLButtonElement>("claim").disabled = !available || Boolean(current?.controller);
  element("release").hidden = !controls;
  element<HTMLButtonElement>("release").disabled = !controls;
  element<HTMLButtonElement>("resize").disabled = !controls;
  element<HTMLInputElement>("fit-width").disabled = !controls;
  element("input-tools").hidden = !controls;
  element("readonly-hint").hidden = controls;
  element("control-state").textContent = controls ? "控制中" : current?.controller ? "其他设备控制中" : "只读";
  element("readonly-description").textContent = !connected() ? "连接恢复后，需重新接管才能输入"
    : !current ? "在电脑端开启会话分享后，即可查看终端"
    : !screenReady ? "正在同步终端画面…"
    : current.controller ? "其他设备正在控制，请等待归还"
    : current.allowControl ? "点击右上方「接管」后即可输入" : "电脑端尚未允许此会话输入";
  element<HTMLButtonElement>("send").disabled = !controls || !draft.value;
  draft.disabled = !controls;
  element<HTMLButtonElement>("open-history").disabled = !controls;
  element("draft-undo").hidden = !current || !undoDrafts.has(sessionKey(current));
  element<HTMLButtonElement>("undo-history").disabled = !controls;
  historyPanel.setCanRecall(controls);
  element<HTMLInputElement>("append-enter").disabled = !controls;
  document.querySelectorAll<HTMLButtonElement>("#keys button, #extra-keys button").forEach(button => { button.disabled = !controls; });
  element("empty-screen").hidden = Boolean(current);
  element("current-title").textContent = current?.title ?? "等待分享会话";
  element("current-title").title = current?.title ?? "";
  const statusLabel = updateStatusDot(element("current-dot"), current?.agentStatus);
  element("current-status").textContent = statusLabel;
  element("current-status").hidden = !statusLabel;
  element("session-path").textContent = current?.cwd ?? "";
  element("session-path").title = current?.cwd ?? "";
  if (!controls) resetKeyState();
  if (controls && !wasControlling) scheduleFit();
  wasControlling = controls;
}
function rememberDraft(): void {
  if (current) drafts.set(sessionKey(current), draft.value);
}
function renderSessions(): void {
  const key = JSON.stringify([shared, current && sessionKey(current)]);
  if (key === sessionsKey) return;
  sessionsKey = key;
  const focused = document.activeElement as HTMLElement | null;
  const focusedKey = focused?.dataset.sessionKey;
  const focusInTabs = Boolean(focused && element("session-tabs").contains(focused));
  const tabList = element("session-tabs");
  const list = element("session-list");
  tabList.replaceChildren();
  list.replaceChildren();
  if (!shared.length) {
    const empty = document.createElement("div");
    empty.className = "sheet-empty";
    empty.textContent = "暂无分享会话";
    list.append(empty);
  }
  for (const session of shared) {
    const selected = Boolean(current && sessionKey(session) === sessionKey(current));
    const tab = document.createElement("button");
    tab.className = "client-tab";
    tab.setAttribute("role", "tab");
    tab.setAttribute("aria-selected", String(selected));
    tab.tabIndex = selected || (!current && session === shared[0]) ? 0 : -1;
    tab.dataset.sessionKey = sessionKey(session);
    const dot = document.createElement("span");
    dot.className = "status-dot";
    const statusLabel = updateStatusDot(dot, session.agentStatus);
    const agentName = session.agent === "agy" ? "Antigravity" : session.agent;
    tab.title = [session.title, agentName, statusLabel].filter(Boolean).join(" · ");
    const label = document.createElement("span");
    label.className = "tab-label"; label.textContent = session.title;
    const badge = document.createElement("span");
    badge.className = "agent-status";
    badge.textContent = statusLabel;
    badge.hidden = !statusLabel;
    tab.append(dot, label, badge);
    tab.onclick = () => selectSession(session);
    tabList.append(tab);
    const row = document.createElement("button");
    row.className = "sheet-session";
    row.dataset.sessionKey = sessionKey(session);
    row.setAttribute("aria-current", String(selected));
    const description = document.createElement("span");
    const title = document.createElement("strong");
    title.textContent = session.title;
    const detail = document.createElement("small");
    detail.textContent = [agentName, statusLabel, session.controller ? "控制中" : session.allowControl ? "可接管" : "只读", session.cwd].filter(Boolean).join(" · ");
    row.title = session.title + " · " + detail.textContent;
    description.append(title, detail);
    const mark = document.createElement("span");
    mark.className = "selected-mark"; mark.textContent = selected ? "✓" : "";
    row.append(dot.cloneNode(true), description, mark);
    row.onclick = () => { closeSheet(); if (!selected) selectSession(session); };
    list.append(row);
  }
  if (focusedKey && !backdrop.hidden && backdrop.dataset.sheet === "sessions") {
    [...list.querySelectorAll<HTMLButtonElement>("button")].find(button => button.dataset.sessionKey === focusedKey)?.focus();
  } else if (focusedKey && focusInTabs) {
    [...tabList.querySelectorAll<HTMLButtonElement>("button")].find(button => button.dataset.sessionKey === focusedKey)?.focus();
  }
}
function updateSize(cols: number, rows: number): void {
  if (terminal.cols !== cols || terminal.rows !== rows) terminal.resize(cols, rows);
  element("dimensions").textContent = cols + " × " + rows;
  const rect = terminal.element?.querySelector(".xterm-screen")?.getBoundingClientRect();
  const font = terminal.options.fontSize!;
  element("screen").style.width = Math.ceil((rect?.width || cols * font * .63) + 24) + "px";
  element("screen").style.minHeight = Math.ceil((rect?.height || rows * font * 1.2) + 16) + "px";
}
function attach(session: SharedSession): void {
  resetKeyState();
  rememberDraft();
  current = session;
  draft.value = drafts.get(sessionKey(session)) ?? "";
  screenReady = false;
  awaitingSnapshot = true;
  mirror.invalidate(true);
  lastSeq = 0;
  showNotice();
  syncControls();
  renderSessions();
  connectionState("正在同步…", "connecting");
  attachedKey = send({ type: "attach", id: session.id, generation: session.generation }) ? sessionKey(session) : "";
}
function selectSession(session: SharedSession): void {
  if (linkedSessionKey) {
    linkedSessionKey = null;
    history.replaceState(null, "", location.pathname + location.search);
  }
  attach(session);
}
function roster(list: SharedSession[]): void {
  shared = list;
  const currentKey = current && sessionKey(current);
  const selected = linkedSessionKey
    ? shared.find(session => session.linkKey === linkedSessionKey)
    : shared.find(session => sessionKey(session) === currentKey);
  const linkUnavailable = Boolean(linkedSessionKey && !selected);
  for (const key of drafts.keys()) if (!shared.some(session => sessionKey(session) === key)) drafts.delete(key);
  for (const key of undoDrafts.keys()) if (!shared.some(session => sessionKey(session) === key)) undoDrafts.delete(key);
  if (!shared.length || linkUnavailable) {
    current = undefined; draft.value = "";
    attachedKey = "";
    screenReady = false; awaitingSnapshot = true;
    mirror.invalidate(true);
    connectionState("已连接", "connected");
    syncControls(); renderSessions();
  } else if (selected && attachedKey === sessionKey(selected)) {
    current = selected;
    syncControls(); renderSessions();
  } else {
    attach(selected ?? shared[0]);
  }
  if (linkUnavailable) showNotice("原会话已关闭、重启或取消分享。请从会话列表选择其他终端。");
}
function disconnected(): void {
  rememberDraft();
  screenReady = false; awaitingSnapshot = true; attachedKey = "";
  mirror.invalidate();
  if (current) current = { ...current, controller: null, epoch: null };
  element("offline-banner").hidden = false;
  element("offline-message").textContent = revoked ? "设备授权已失效，请重新登录或扫码" : "连接已断开 · 终端画面与草稿已保留";
  connectionState(revoked ? "需要登录" : "等待重连", "offline");
  syncControls(); renderSessions();
}
function requireLogin(message = ""): void {
  connectAttempt++;
  revoked = true;
  window.clearTimeout(retryTimer);
  window.clearInterval(heartbeat);
  const previous = socket;
  socket = undefined;
  previous?.close();
  closeSheet();
  disconnected();
  app.dataset.auth = "login";
  void login.check(message);
}

async function connect(): Promise<void> {
  const attempt = ++connectAttempt;
  window.clearTimeout(retryTimer);
  window.clearInterval(heartbeat);
  const previous = socket;
  socket = undefined;
  previous?.close();
  disconnected();
  connectionState("正在连接…", "connecting");
  element("offline-banner").hidden = !current;
  try {
    const response = await fetch("/api/auth", { credentials: "same-origin", cache: "no-store" });
    if (!response.ok) throw new Error("无法检查访问授权");
    const status: AuthStatus = await response.json();
    if (attempt !== connectAttempt) return;
    if (!status.authenticated) { requireLogin(); return; }
  } catch {
    if (attempt !== connectAttempt) return;
    if (!current) { requireLogin(); return; }
    showNotice("暂时无法连接电脑，正在重试。");
    retryTimer = window.setTimeout(() => void connect(), reconnectDelay);
    reconnectDelay = Math.min(15000, reconnectDelay * 2);
    return;
  }
  revoked = false;
  login.hide();
  app.dataset.auth = "terminal";
  const next = new WebSocket((location.protocol === "https:" ? "wss:" : "ws:") + "//" + location.host + "/api/ws");
  socket = next;
  next.onmessage = event => {
    if (socket !== next) return;
    const message = JSON.parse(String(event.data));
    if (message.type === "hello") {
      clientId = message.clientId;
      revoked = false; reconnectDelay = 1000;
      element("offline-banner").hidden = true;
      showNotice();
      roster(message.sessions);
      heartbeat = window.setInterval(() => send({ type: "ping" }), 15000);
    } else if (message.type === "sessions") {
      roster(message.sessions);
    } else if ((message.type === "resync" || message.type === "snapshot" || message.type === "output")
      && current && current.id === message.id && current.generation === message.generation) {
      if (message.type === "resync") {
        resetKeyState();
        mirror.invalidate();
        current = { ...current, controller: null, epoch: null };
        screenReady = false;
        awaitingSnapshot = true;
        connectionState("正在重新同步…", "connecting");
        syncControls();
        return;
      }
      if (message.type === "snapshot") {
        awaitingSnapshot = false;
        lastSeq = message.seq;
      } else {
        if (awaitingSnapshot || message.seq <= lastSeq) return;
        if (message.seq !== lastSeq + 1) { attach(current); return; }
        lastSeq = message.seq;
      }
      mirror.write({ ...message, snapshot: message.type === "snapshot" }, () => {
        if (socket !== next) return;
        const acknowledged = send({ type: "ack", seq: message.seq });
        if (message.type === "snapshot") {
          if (!acknowledged) { next.close(); return; }
          screenReady = true;
          connectionState("已连接", "connected");
          syncControls();
        }
        updateJump();
      });
    } else if (message.type === "error") {
      showNotice(message.message);
    } else if (message.type === "revoked" || message.type === "authExpired") {
      requireLogin(message.type === "revoked" ? "电脑端已撤销设备授权，请重新登录或扫码。" : "访问授权已过期，请重新登录或扫码。");
    } else if (message.type === "stopped") {
      requireLogin("电脑端已关闭远程访问，请开启后重新登录。");
    }
  };
  next.onclose = () => {
    if (socket !== next) return;
    window.clearInterval(heartbeat);
    disconnected();
    if (!revoked) {
      retryTimer = window.setTimeout(() => void connect(), reconnectDelay);
      reconnectDelay = Math.min(15000, reconnectDelay * 2);
    }
  };
  next.onerror = () => {
    if (socket === next) showNotice("连接失败，正在重试。若设备授权已过期，请重新登录或扫码。");
  };
}
function input(data: string): boolean {
  if (!data || !ownsControl() || !current) return false;
  if (new TextEncoder().encode(data).length > 8192) { showNotice("每次输入不能超过 8 KB，请分段发送。"); return false; }
  if (!send({ type: "input", id: current.id, generation: current.generation, epoch: current.epoch, data })) {
    showNotice("发送失败，请确认连接后重试；草稿未自动重发。");
    return false;
  }
  showNotice();
  return true;
}
function submit(): void {
  if (!draft.value || !current) return;
  const text = draft.value;
  if (input(terminalInput(text, element<HTMLInputElement>("append-enter").checked, terminal.modes.bracketedPasteMode))) {
    resetKeyState();
    inputHistory.record(text, current.title);
    undoDrafts.delete(sessionKey(current));
    draft.value = "";
    rememberDraft();
    syncControls();
  }
}
function recallHistory(text: string): void {
  if (!current || !ownsControl()) return;
  const key = sessionKey(current);
  if (draft.value !== text) {
    if (!undoDrafts.has(key)) undoDrafts.set(key, draft.value);
    draft.value = text;
    rememberDraft();
  }
  closeSheet();
  syncControls();
  draft.focus();
  draft.setSelectionRange(draft.value.length, draft.value.length);
}
function openSheet(name: "sessions" | "keys" | "display" | "history"): void {
  stopKeyRepeat();
  if (name !== "keys") setModifiers({});
  if (backdrop.hidden) sheetFocus = document.activeElement as HTMLElement | null;
  backdrop.dataset.sheet = name;
  element("sheet-title").textContent = name === "sessions" ? "所有会话 · " + shared.length : name === "keys" ? "更多快捷键" : name === "history" ? "历史命令" : "显示与连接";
  element("session-list").hidden = name !== "sessions";
  element("extra-keys").hidden = name !== "keys";
  element("display-options").hidden = name !== "display";
  element("history-panel").hidden = name !== "history";
  if (name === "history") historyPanel.render();
  backdrop.hidden = false;
  element("all-sessions").setAttribute("aria-expanded", String(name === "sessions"));
  element("open-history").setAttribute("aria-expanded", String(name === "history"));
  for (const child of app.children) if (child instanceof HTMLElement && child !== backdrop) child.inert = true;
  const selected = name === "sessions" ? element("session-list").querySelector<HTMLButtonElement>('[aria-current="true"]') : null;
  (selected ?? element("close-sheet")).focus();
}
function closeSheet(): void {
  backdrop.hidden = true;
  element("all-sessions").setAttribute("aria-expanded", "false");
  element("open-history").setAttribute("aria-expanded", "false");
  for (const child of app.children) if (child instanceof HTMLElement) child.inert = false;
  if (sheetFocus?.getClientRects().length && !sheetFocus.closest("[hidden]")) sheetFocus.focus();
  else scroll.focus();
}
function fitTerminal(): void {
  if (!current || !ownsControl()) return;
  const rect = terminal.element?.querySelector(".xterm-screen")?.getBoundingClientRect();
  const cellWidth = rect?.width ? rect.width / terminal.cols : terminal.options.fontSize! * .63;
  const cellHeight = rect?.height ? rect.height / terminal.rows : terminal.options.fontSize! * 1.2;
  const cols = Math.max(20, Math.min(400, Math.floor((scroll.clientWidth - 24) / cellWidth)));
  const rows = Math.max(5, Math.min(200, Math.floor((scroll.clientHeight - 16) / cellHeight)));
  if (cols === terminal.cols && rows === terminal.rows) return;
  send({ type: "resize", id: current.id, generation: current.generation, epoch: current.epoch, cols, rows });
}
function scheduleFit(): void {
  window.clearTimeout(resizeTimer);
  if (element<HTMLInputElement>("fit-width").checked && ownsControl()) resizeTimer = window.setTimeout(fitTerminal, 180);
}
function updateJump(): void {
  const buffer = terminal.buffer.active;
  element("terminal-jump").hidden = !current || buffer.viewportY >= buffer.baseY;
}

element("all-sessions").onclick = () => openSheet("sessions");
element("display-menu").onclick = () => openSheet("display");
element("more-keys").onclick = () => openSheet("keys");
element("close-sheet").onclick = closeSheet;
element("menu-sessions").onclick = () => openSheet("sessions");
element("open-history").onclick = () => openSheet("history");
element("menu-history").onclick = () => openSheet("history");
element("undo-history").onclick = () => {
  if (!current || !ownsControl()) return;
  const key = sessionKey(current);
  const previous = undoDrafts.get(key);
  if (previous === undefined) return;
  draft.value = previous;
  undoDrafts.delete(key);
  rememberDraft();
  syncControls();
  draft.focus();
  draft.setSelectionRange(draft.value.length, draft.value.length);
};
element("menu-reconnect").onclick = () => { closeSheet(); connect(); };
element("reconnect").onclick = connect;
backdrop.onclick = event => { if (event.target === backdrop) closeSheet(); };
backdrop.onkeydown = event => {
  if (event.key === "Escape") { event.preventDefault(); closeSheet(); }
  if (event.key !== "Tab") return;
  const focusable = [...backdrop.querySelectorAll<HTMLElement>("button:not(:disabled), input:not(:disabled)")].filter(node => node.getClientRects().length > 0);
  const first = focusable[0], last = focusable[focusable.length - 1];
  if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last?.focus(); }
  else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first?.focus(); }
};
element("session-tabs").onkeydown = event => {
  if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
  const tabs = [...element("session-tabs").querySelectorAll<HTMLButtonElement>("button")];
  if (!tabs.length) return;
  const index = tabs.indexOf(document.activeElement as HTMLButtonElement);
  const next = event.key === "Home" ? 0 : event.key === "End" ? tabs.length - 1 : (index + (event.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length;
  event.preventDefault();
  selectSession(shared[next]);
  element("session-tabs").querySelectorAll<HTMLButtonElement>("button")[next]?.focus();
};
element("claim").onclick = () => { if (current && screenReady) send({ type: "claim", id: current.id, generation: current.generation }); };
element("release").onclick = () => { resetKeyState(); if (current) send({ type: "release", id: current.id, generation: current.generation }); };
element("send").onclick = submit;
draft.oninput = () => {
  if (current) undoDrafts.delete(sessionKey(current));
  rememberDraft();
  syncControls();
};
draft.onkeydown = event => {
  if (event.key === "Enter" && event.ctrlKey && !event.isComposing && event.keyCode !== 229) { event.preventDefault(); submit(); }
};
function stopKeyRepeat(): void {
  keyRepeat.stop();
  const previous = heldKey;
  heldKey = undefined;
  if (!previous) return;
  previous.button.removeAttribute("data-held");
  if (previous.button.hasPointerCapture(previous.pointerId)) previous.button.releasePointerCapture(previous.pointerId);
}
function pressKey(button: HTMLButtonElement, data: string): boolean {
  if (!input(data)) return false;
  setModifiers({});
  if (button.closest("#extra-keys")) closeSheet();
  return true;
}
const repeatableKeys = new Set(["backspace", "delete", "up", "down", "left", "right"]);
for (const name of modifierNames) {
  const button = element<HTMLButtonElement>(`${name}-key`);
  button.onpointerdown = event => { if (event.button === 0) event.preventDefault(); };
  button.onclick = () => {
    if (!ownsControl()) return;
    stopKeyRepeat();
    setModifiers({ ...modifiers, [name]: !modifiers[name] });
  };
}
document.querySelectorAll<HTMLButtonElement>("[data-key]").forEach(button => {
  const key = button.dataset.key!;
  let pointerHandled = false;
  button.onpointerdown = event => {
    if (event.button !== 0 || !event.isPrimary || button.disabled) return;
    event.preventDefault();
    stopKeyRepeat();
    pointerHandled = false;
    if (!repeatableKeys.has(key) || !current || !ownsControl()) return;
    pointerHandled = true;
    const target = sessionKey(current), epoch = current.epoch;
    const data = terminalKey(key, terminal.modes.applicationCursorKeysMode, modifiers);
    heldKey = { button, pointerId: event.pointerId };
    button.setAttribute("data-held", "true");
    button.setPointerCapture(event.pointerId);
    keyRepeat.start(() => {
      if (!heldKey || heldKey.button !== button || button.disabled || !current
        || sessionKey(current) !== target || current.epoch !== epoch || !ownsControl() || document.hidden
        || !pressKey(button, data)) { stopKeyRepeat(); return false; }
      return true;
    });
  };
  button.onpointermove = event => {
    if (heldKey?.button !== button || heldKey.pointerId !== event.pointerId) return;
    const rect = button.getBoundingClientRect();
    if (event.clientX < rect.left || event.clientX > rect.right || event.clientY < rect.top || event.clientY > rect.bottom) stopKeyRepeat();
  };
  button.onlostpointercapture = event => { if (heldKey?.button === button && heldKey.pointerId === event.pointerId) stopKeyRepeat(); };
  button.oncontextmenu = event => { if (repeatableKeys.has(key)) event.preventDefault(); };
  button.onclick = event => {
    // 指针按下时已发送，抑制松手后的 click；键盘和辅助技术仍使用 click。
    if (pointerHandled && (event.detail !== 0 || event instanceof PointerEvent && event.pointerType)) { pointerHandled = false; return; }
    stopKeyRepeat();
    pressKey(button, terminalKey(key, terminal.modes.applicationCursorKeysMode, modifiers));
  };
});
for (const name of ["pointerup", "pointercancel"] as const) {
  document.addEventListener(name, event => { if (heldKey?.pointerId === event.pointerId) stopKeyRepeat(); }, true);
}
document.addEventListener("pointerdown", event => {
  if (heldKey && (event.pointerId !== heldKey.pointerId || !heldKey.button.contains(event.target as Node))) stopKeyRepeat();
}, true);
window.addEventListener("blur", resetKeyState);
window.addEventListener("pagehide", resetKeyState);
for (const [id, delta] of [["font-smaller", -1], ["font-larger", 1]] as const) {
  element(id).onclick = () => {
    terminal.options.fontSize = Math.max(8, Math.min(24, terminal.options.fontSize! + delta));
    element("font-value").textContent = terminal.options.fontSize + " px";
    element<HTMLButtonElement>("font-smaller").disabled = terminal.options.fontSize === 8;
    element<HTMLButtonElement>("font-larger").disabled = terminal.options.fontSize === 24;
    requestAnimationFrame(() => { updateSize(terminal.cols, terminal.rows); scheduleFit(); });
  };
}
element("resize").onclick = fitTerminal;
element<HTMLInputElement>("fit-width").onchange = scheduleFit;
element("scroll-bottom").onclick = () => { terminal.scrollToBottom(); scroll.scrollTop = scroll.scrollHeight; updateJump(); };
terminal.onScroll(updateJump);
new ResizeObserver(scheduleFit).observe(scroll);
function viewport(): void {
  document.documentElement.style.setProperty("--viewport-height", (window.visualViewport?.height ?? window.innerHeight) + "px");
}
viewport();
window.visualViewport?.addEventListener("resize", viewport);
window.addEventListener("resize", viewport);
document.addEventListener("visibilitychange", () => {
  if (document.hidden) resetKeyState();
  if (document.visibilityState === "visible" && !connected() && !revoked) connect();
});
window.addEventListener("storage", event => {
  if (event.key !== INPUT_HISTORY_KEY && event.key !== null) return;
  inputHistory.reload();
  if (!backdrop.hidden && backdrop.dataset.sheet === "history") historyPanel.render();
});

async function start(): Promise<void> {
  const token = new URLSearchParams(location.hash.slice(1)).get("pair");
  if (token) {
    const fragment = linkedSessionKey ? "#session=" + linkedSessionKey : "";
    history.replaceState(null, "", location.pathname + location.search + fragment);
    await pairRemoteBrowser(token, Boolean(linkedSessionKey));
  }
  await connect();
}
function pairingFailed(error: unknown): void {
  requireLogin(error instanceof Error ? error.message : String(error));
}
window.addEventListener("hashchange", () => {
  const previous = linkedSessionKey;
  linkedSessionKey = notificationSessionKey(location.hash);
  if (new URLSearchParams(location.hash.slice(1)).has("pair")) {
    void start().catch(pairingFailed);
  } else if (linkedSessionKey !== previous && connected()) {
    void connect();
  }
});
updateSize(80, 24);
syncControls();
void start().catch(pairingFailed);
