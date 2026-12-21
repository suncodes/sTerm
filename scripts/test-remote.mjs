import assert from "node:assert/strict";
import test from "node:test";
import { createRequire } from "node:module";
import { build } from "esbuild";

const require = createRequire(import.meta.url);
const { Terminal } = require("@xterm/headless");
const { SerializeAddon } = require("@xterm/addon-serialize");
const bundle = await build({
  stdin: { contents: 'export * from "./src/remote/types"; export * from "./src/remote/pending"; export * from "./src/remote/mirror"; export * from "./src/remote/permissions"; export * from "./src/remote/history"; export * from "./src/remote/keyrepeat"; export * from "./src/remote/login";', resolveDir: process.cwd() },
  bundle: true, write: false, format: "esm", platform: "node",
});
const { terminalInput, terminalKey, notificationSessionKey, REMOTE_KEYS, PendingTerminalSequence, TerminalMirror, resolveRemotePermission, readRemoteDefaults, InputHistory, INPUT_HISTORY_KEY, KeyRepeat, pairRemoteBrowser } = await import(
  "data:text/javascript;base64," + Buffer.from(bundle.outputFiles[0].contents).toString("base64")
);
const write = (terminal, text) => new Promise(resolve => terminal.write(text, resolve));
const screen = terminal => {
  const buffer = terminal.buffer.active;
  return Array.from({ length: terminal.rows }, (_, index) => buffer.getLine(buffer.baseY + index)?.translateToString(true) ?? "");
};

const historyStorage = () => {
  const values = new Map();
  return { getItem: key => values.get(key) ?? null, setItem: (key, value) => values.set(key, value) };
};

test("notification links identify the shared session across pairing", () => {
  const key = "e8ade91b-79fe-455e-9d39-8532d7fd1ff1";
  assert.equal(notificationSessionKey("#session=" + key), key);
  assert.equal(notificationSessionKey("#pair=ticket&session=" + key.toUpperCase()), key);
  assert.equal(notificationSessionKey("#pair=ticket"), null);
  assert.equal(notificationSessionKey("#session=1"), null);
});

test("notification pairing prioritizes existing login and passwords and explains expired tickets", async context => {
  let status = { authenticated: true, passwordEnabled: false, passwordAllowed: true };
  let paired = true;
  const requests = [];
  context.mock.method(globalThis, "fetch", async (path, options) => {
    requests.push([path, options]);
    return path === "/api/auth" ? { ok: true, json: async () => status } : { ok: paired };
  });
  await pairRemoteBrowser("used-ticket", true);
  assert.equal(requests.length, 1);
  status = { ...status, authenticated: false, passwordEnabled: true };
  await pairRemoteBrowser("old-ticket", true);
  assert.equal(requests.length, 2);
  status.passwordEnabled = false;
  await pairRemoteBrowser("fresh-ticket", true);
  assert.equal(requests.at(-1)[0], "/api/pair");
  assert.deepEqual(JSON.parse(requests.at(-1)[1].body), { token: "fresh-ticket" });
  status.passwordEnabled = true;
  await pairRemoteBrowser("qr-ticket", false);
  assert.equal(requests.at(-1)[0], "/api/pair");
  status.passwordEnabled = false;
  paired = false;
  await assert.rejects(pairRemoteBrowser("expired-ticket", true), /打开会话/);
});

test("input history preserves original Chinese and multiline drafts, deduplicates and searches across sessions", () => {
  const storage = historyStorage();
  const history = new InputHistory(() => storage);
  const text = "  中文命令\n第二行  ";
  history.record(text, "会话甲");
  history.record("Git Status", "Shell");
  history.record(text, "会话乙");
  for (const blank of ["", " ", "\r\n\t"]) history.record(blank, "空白");
  assert.equal(history.entries.length, 2);
  assert.equal(history.entries[0].text, text);
  assert.equal(history.entries[0].sessionTitle, "会话乙");
  assert.equal(history.search("第二行")[0].text, text);
  assert.equal(history.search("会话乙").length, 0);
  assert.equal(history.search("git status")[0].text, "Git Status");
  assert.equal(history.search("missing").length, 0);
  const restored = new InputHistory(() => storage);
  assert.deepEqual(restored.entries, history.entries);
  history.record("Git Status ", "Shell");
  assert.equal(history.entries.length, 3);
});

test("input history bounds storage and persists deletion without touching unrelated settings", () => {
  const storage = historyStorage();
  storage.setItem("unrelated-setting", "keep");
  const history = new InputHistory(() => storage);
  for (let index = 0; index < 105; index++) history.record("command " + index, "Shell");
  assert.equal(history.entries.length, 100);
  assert.equal(history.entries[0].text, "command 104");
  assert.equal(history.entries.at(-1).text, "command 5");
  history.remove("command 104");
  assert.equal(new InputHistory(() => storage).entries.length, 99);
  assert.ok(new InputHistory(() => storage).entries.every(entry => entry.text !== "command 104"));
  history.clear();
  assert.deepEqual(new InputHistory(() => storage).entries, []);
  assert.equal(storage.getItem("unrelated-setting"), "keep");
});

test("input history rejects corrupt or excessive entries while retaining valid records", () => {
  const storage = historyStorage();
  for (const raw of ["broken", "null", "[]", '{"version":2,"entries":[]}', '{"version":1,"entries":{}}']) {
    storage.setItem(INPUT_HISTORY_KEY, raw);
    assert.deepEqual(new InputHistory(() => storage).entries, []);
  }
  const entry = { text: "valid", sessionTitle: "Shell", usedAt: 1 };
  const invalid = [null, false, 12, {}, { ...entry, text: " " }, { ...entry, text: "中".repeat(8192) },
    { ...entry, sessionTitle: null }, { ...entry, sessionTitle: "a".repeat(513) },
    { ...entry, usedAt: -1 }, { ...entry, usedAt: 8640000000000001 }];
  storage.setItem(INPUT_HISTORY_KEY, JSON.stringify({ version: 1, entries: [...invalid, entry,
    { ...entry, sessionTitle: "Latest", usedAt: 2 }] }));
  const history = new InputHistory(() => storage);
  assert.deepEqual(history.entries, [{ ...entry, sessionTitle: "Latest", usedAt: 2 }]);
  history.record("中".repeat(8192), "Shell");
  assert.equal(history.entries.length, 1);
});

test("blocked storage or quota errors keep input history usable in memory", () => {
  const denied = new InputHistory(() => { throw new Error("Storage denied"); });
  assert.equal(denied.persistent, false);
  assert.doesNotThrow(() => denied.record("命令", "会话"));
  denied.reload();
  assert.equal(denied.entries[0].text, "命令");
  const quota = new InputHistory(() => ({ getItem: () => null, setItem: () => { throw new Error("Quota exceeded"); } }));
  quota.record("test", "Shell");
  assert.equal(quota.persistent, false);
  assert.equal(quota.entries[0].text, "test");
  assert.doesNotThrow(() => quota.remove("test"));
  assert.deepEqual(quota.entries, []);
  denied.clear();
  assert.deepEqual(denied.entries, []);
});

test("mobile drafts preserve Chinese and require explicit submit", () => {
  assert.equal(terminalInput("中文测试\n第二行", false), "中文测试\r第二行");
  assert.equal(terminalInput("status", true), "status\r");
  assert.equal(terminalInput("中文\n多行", true, true), "\x1b[200~中文\r多行\x1b[201~\r");
  assert.equal(terminalKey("up", true), "\x1bOA");
  assert.equal(terminalKey("ctrlC", true), "\x03");
  assert.equal(REMOTE_KEYS.ctrlC, "\x03");
});

test("default permissions preserve explicit exceptions and reject malformed storage", () => {
  assert.deepEqual(readRemoteDefaults(null), { share: true, input: false });
  for (const value of ['{"share":true}', '{"share":"yes","input":true}', 'null', 'broken']) {
    assert.deepEqual(readRemoteDefaults(value), { share: true, input: false });
  }
  assert.deepEqual(readRemoteDefaults('{"share":false,"input":true}'), { share: false, input: true });
  for (const share of [false, true]) for (const input of [false, true]) {
    const defaults = { share, input };
    assert.deepEqual(resolveRemotePermission("inherit", defaults), { share, input: share && input });
    assert.deepEqual(resolveRemotePermission("off", defaults), { share: false, input: false });
    assert.deepEqual(resolveRemotePermission("readonly", defaults), { share: true, input: false });
    assert.deepEqual(resolveRemotePermission("control", defaults), { share: true, input: true });
  }
});

test("shortcut modifiers preserve application cursor mode and control sequences", () => {
  assert.equal(terminalKey("left", true), "\x1bOD");
  assert.equal(terminalKey("left", true, { ctrl: true }), "\x1b[1;5D");
  assert.equal(terminalKey("home", false, { ctrl: true }), "\x1b[1;5H");
  assert.equal(terminalKey("tab", false, { ctrl: true }), "\x1b[27;5;9~");
  assert.equal(terminalKey("shiftTab"), "\x1b[Z");
  assert.equal(terminalKey("ctrlD"), "\x04");
  assert.equal(terminalKey("ctrlL"), "\x0c");
  assert.equal(terminalKey("pageDown"), "\x1b[6~");
  assert.equal(terminalKey("backspace"), "\x7f");
  assert.equal(terminalKey("delete"), "\x1b[3~");
  assert.equal(terminalKey("enter"), "\r");
  assert.equal(terminalKey("unknown"), "");
});

test("Shift, Alt and Ctrl navigation combinations preserve every modifier in both cursor modes", () => {
  const combinations = [
    [{ shift: true }, 2], [{ alt: true }, 3], [{ shift: true, alt: true }, 4],
    [{ ctrl: true }, 5], [{ ctrl: true, shift: true }, 6], [{ ctrl: true, alt: true }, 7],
    [{ ctrl: true, shift: true, alt: true }, 8],
  ];
  for (const [modifiers, parameter] of combinations) for (const application of [false, true]) {
    for (const [key, suffix] of [["up", "A"], ["down", "B"], ["left", "D"], ["right", "C"], ["home", "H"], ["end", "F"]]) {
      assert.equal(terminalKey(key, application, modifiers), `\x1b[1;${parameter}${suffix}`);
    }
    for (const [key, code] of [["delete", 3], ["pageUp", 5], ["pageDown", 6]]) {
      assert.equal(terminalKey(key, application, modifiers), `\x1b[${code};${parameter}~`);
    }
  }
  assert.equal(terminalKey("left", true, { ctrl: false, alt: false, shift: false }), "\x1bOD");
});

test("modified Tab, Backspace and Enter preserve terminal encodings without changing text drafts", () => {
  assert.equal(terminalKey("tab", false, { shift: true }), "\x1b[Z");
  assert.equal(terminalKey("tab", false, { alt: true }), "\x1b[27;3;9~");
  assert.equal(terminalKey("tab", false, { ctrl: true, shift: true }), "\x1b[27;6;9~");
  assert.equal(terminalKey("shiftTab", false, { ctrl: true }), "\x1b[27;6;9~");
  assert.equal(terminalKey("backspace", false, { ctrl: true }), "\x08");
  assert.equal(terminalKey("backspace", false, { alt: true }), "\x1b\x7f");
  assert.equal(terminalKey("backspace", false, { ctrl: true, alt: true }), "\x1b\x08");
  assert.equal(terminalKey("backspace", false, { shift: true }), "\x7f");
  assert.equal(terminalKey("enter", false, { alt: true }), "\x1b\r");
  assert.equal(terminalKey("enter", false, { ctrl: true, shift: true }), "\r");
  assert.equal(terminalKey("escape", false, { alt: true }), "\x1b\x1b");
  assert.equal(terminalKey("ctrlC", false, { shift: true, alt: true }), "\x03");
  assert.equal(terminalKey("A", false, { ctrl: true }), "");
  assert.equal(terminalKey("1", false, { alt: true }), "");
  assert.equal(terminalKey("@", false, { ctrl: true }), "");
  assert.equal(terminalInput("保留中文\nAa1!", false), "保留中文\rAa1!");
});

test("held keys send once immediately, repeat after a delay, and stop without an extra release key", context => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const repeat = new KeyRepeat();
  let presses = 0;
  const press = () => { presses++; return true; };
  repeat.start(press);
  assert.equal(presses, 1);
  context.mock.timers.tick(399);
  assert.equal(presses, 1);
  repeat.stop();
  context.mock.timers.tick(1000);
  assert.equal(presses, 1);
  repeat.start(press);
  context.mock.timers.tick(400);
  assert.equal(presses, 3);
  context.mock.timers.tick(75);
  assert.equal(presses, 4);
  repeat.stop();
  context.mock.timers.tick(1000);
  assert.equal(presses, 4);
});

test("changing held keys, failed sends and control cancellation leave no queued repeats", context => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const repeat = new KeyRepeat();
  const presses = [];
  repeat.start(() => { presses.push("old"); return true; });
  repeat.start(() => { presses.push("new"); return presses.length < 3; });
  context.mock.timers.tick(400);
  context.mock.timers.tick(1000);
  assert.deepEqual(presses, ["old", "new", "new"]);
  repeat.start(() => { presses.push("denied"); return false; });
  context.mock.timers.tick(1000);
  assert.equal(presses.filter(key => key === "denied").length, 1);
  repeat.start(() => { presses.push("cancelled"); repeat.stop(); return true; });
  context.mock.timers.tick(1000);
  assert.equal(presses.filter(key => key === "cancelled").length, 1);
});

const controllerBundle = await build({
  stdin:{contents:'export * from "./src/remote/controller"; export { TerminalSession } from "./src/terminal/session"; export { setupAgentAccess } from "./src/agent/desktop";',resolveDir:process.cwd()}, bundle: true, write: false, format: "esm", platform: "node",
  plugins: [{ name: "tauri-fixture", setup(plugin) {
    plugin.onResolve({ filter: /^@tauri-apps\// }, args => ({ path: args.path, namespace: "fixture" }));
    plugin.onResolve({filter:/^@xterm\//},args=>({path:args.path,namespace:"xterm-fixture"}));
    plugin.onLoad({filter:/.*/,namespace:"xterm-fixture"},()=>({contents:"export class Terminal{} export class FitAddon{} export class SearchAddon{} export class SerializeAddon{} export class WebLinksAddon{}",loader:"js"}));
    plugin.onLoad({ filter: /.*/, namespace: "fixture" }, () => ({ contents: 'export class Channel {} export const invoke = (...args) => globalThis.remoteFixture.invoke(...args); export const listen = async () => () => {}; export const readText=async()=>""; export const writeText=async()=>{};', loader: "js" }));
  } }],
});
const { RemoteController,TerminalSession,setupAgentAccess } = await import("data:text/javascript;base64," + Buffer.from(controllerBundle.outputFiles[0].contents).toString("base64"));

test("remote status follows the selected tab immediately while sharing synchronization is pending",async context=>{
  const previousDocument=globalThis.document,previousWindow=globalThis.window;
  context.after(()=>{globalThis.document=previousDocument;globalThis.window=previousWindow;});
  const attributes=new Map(),button={hidden:true,title:"",setAttribute:(key,value)=>attributes.set(key,value),removeAttribute:key=>attributes.delete(key)};
  globalThis.document={getElementById:id=>{assert.equal(id,"status-remote");return button;}};
  globalThis.window={setInterval:()=>1,dispatchEvent:()=>{}};
  globalThis.localStorage={getItem:()=>null,setItem:()=>{}};
  let completeSharing;
  globalThis.remoteFixture={invoke:async command=>{
    if(command==="agent_runtime_list")return new Promise(()=>{});
    if(command==="agent_runtime_share")await new Promise(resolve=>{completeSharing=resolve;});
  }};
  const session=(id,title)=>({id,title,generation:1,isRunning:true,isRemoteShared:true,isRemoteControllable:false,isRemoteSyncing:false,
    remoteInfo(){return{id:this.id,generation:this.generation,title:this.title};},setAgentRuntime(value){this.isAgentMode=Boolean(value);},
    async setRemoteShared(value,input){this.isRemoteShared=value;this.isRemoteControllable=value&&input;}});
  const agent=session(1,"Agent workspace"),shell=session(2,"普通终端");
  const tabs={sessions:[agent,shell],active:agent,byId:id=>tabs.sessions.find(row=>row.id===id)};
  const remote=new RemoteController(tabs),render=setupAgentAccess(tabs,remote);
  assert.equal(button.hidden,true);
  remote.status={enabled:true,port:18765,origins:[],sessions:[],clients:0};
  const pending=remote.updateAgents([{runtimeId:"agent",tabId:1,generation:1,state:"idle",shared:false,allowControl:false}]);
  assert.equal(button.hidden,false);
  assert.ok(button.title.includes("Agent 接入：已接入")&&button.title.includes("当前会话：Agent workspace"));
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(typeof completeSharing,"function");
  tabs.active=shell;render();
  assert.ok(button.title.includes("当前会话：普通终端")&&button.title.includes("Agent 接入：未接入"));
  assert.ok(!button.title.includes("Agent workspace"));
  tabs.active=agent;agent.generation++;render();
  assert.ok(button.title.includes("Agent 接入：未接入"),"old generation must not appear attached");
  agent.generation--;tabs.active=undefined;render();
  assert.ok(button.title.includes("当前没有终端会话"));
  tabs.active=shell;completeSharing();await pending;
  remote.status=null;render();
  assert.equal(button.hidden,true);assert.equal(button.title,"");assert.equal(attributes.has("aria-label"),false);
});
test("an attached Agent terminal can share, accept remote control and release it without losing its binding",async()=>{
  const calls=[],visibility=[];
  globalThis.remoteFixture={invoke:async(...args)=>{calls.push(args);}};
  const session=Object.assign(Object.create(TerminalSession.prototype),{
    id:7,generation:2,title:"Codex terminal",cwd:"D:/workspace",alive:true,disposed:false,starting:false,
    agentState:{agent:"codex",status:"idle"},term:{cols:100,rows:30,textarea:{readOnly:false}},
    remoteShared:false,remoteAllowControl:false,remoteSeq:0,remoteControlled:false,
    permissionQueue:Promise.resolve(),remoteFrames:[],remoteRequests:[],
    remoteBanner:{classList:{toggle:(name,value)=>visibility.push([name,value])}},cancelResize:()=>{},refit:()=>{},
  });
  session.setAgentRuntime("runtime");
  await session.setRemoteShared(true,true);
  assert.ok(session.isAgentMode&&session.isRemoteShared&&session.isRemoteControllable);
  assert.equal(calls[0][0],"remote_share");assert.equal(calls[0][1].session.agent,"codex");
  session.applyRemoteControl({...session.remoteInfo(),generation:1,controller:"stale"});
  assert.equal(session.term.textarea.readOnly,false);
  session.applyRemoteControl({...session.remoteInfo(),controller:"phone"});
  assert.equal(session.term.textarea.readOnly,true);
  assert.ok(session.isAgentMode&&session.isRemoteShared);
  assert.deepEqual(visibility.at(-1),["hidden",false]);
  session.applyRemoteControl({...session.remoteInfo(),controller:null});
  assert.equal(session.term.textarea.readOnly,false);
  assert.deepEqual(visibility.at(-1),["hidden",true]);
  session.setAgentRuntime(null);
  assert.ok(!session.isAgentMode&&session.isRemoteShared);
  await session.setRemoteShared(false,false);
  assert.ok(!session.isRemoteShared&&!session.isRemoteControllable);
});
test("SSH terminal sharing routes protocol replies and controlled resize to its SSH backend",async()=>{
  const calls=[],sshCalls=[];
  globalThis.remoteFixture={invoke:async(...args)=>{calls.push(args);}};
  const session=Object.assign(Object.create(TerminalSession.prototype),{
    id:8,generation:2,title:"SSH",cwd:null,alive:true,disposed:false,starting:false,
    ssh:{write:async(...args)=>sshCalls.push(["write",...args]),resize:async(...args)=>sshCalls.push(["resize",...args])},
    agentState:{agent:null,status:"none"},term:{cols:80,rows:24,textarea:{readOnly:false},resize:()=>{}},
    remoteShared:false,remoteAllowControl:false,remoteSeq:0,remoteControlled:false,
    permissionQueue:Promise.resolve(),remoteFrames:[],remoteRequests:[],
    remoteBanner:{classList:{toggle:()=>{}}},cancelResize:()=>{},refit:()=>{},
  });
  await session.setRemoteShared(true,true);
  assert.ok(session.isRemoteShared);assert.equal(calls[0][0],"remote_share");
  session.applyRemoteControl({...session.remoteInfo(),controller:"phone"});
  await session.applyRemoteSize(2,112,33);
  await session.sendInput("status reply",true);
  assert.deepEqual(sshCalls,[["resize",8,2,{cols:112,rows:33}],["write",8,2,"status reply",true]]);
  assert.ok(!calls.some(([command])=>command==="pty_resize"||command==="pty_write"));
  await session.applyRemoteSize(1,80,24);
  assert.equal(sshCalls.length,2);
  assert.equal(await session.allowsAgentInput(2),false);
});

function sharedTerminal(context, invoke) {
  const previousFixture = globalThis.remoteFixture;
  globalThis.remoteFixture = { invoke };
  const term = new Terminal({ cols: 80, rows: 24, allowProposedApi: true });
  const serializeAddon = new SerializeAddon();
  term.loadAddon(serializeAddon);
  context.after(() => { term.dispose(); globalThis.remoteFixture = previousFixture; });
  return Object.assign(Object.create(TerminalSession.prototype), {
    id: 7, generation: 2, title: "Recovery fixture", term, serializeAddon, alive: true,
    queuedOutputGeneration: 2, outputGeneration: 2, flushTimer: null, outQueue: [],
    pendingSequence: new PendingTerminalSequence(), agentState: {}, permissionQueue: Promise.resolve(),
    remoteShared: true, remoteAllowControl: true, remoteSeq: 0, remoteFrames: [], remotePendingUnits: 0, remoteRequests: [],
  });
}

test("output backlog resynchronizes an idle terminal and keeps increments ordered around the snapshot", async context => {
  const calls = [];
  let releasePublish, releaseSnapshot;
  const session = sharedTerminal(context, async (command, args) => {
    calls.push({ command, ...args });
    if (command === "remote_publish" && args.seq === 1) await new Promise(resolve => { releasePublish = resolve; });
    if (command === "remote_snapshot" && args.request === undefined) await new Promise(resolve => { releaseSnapshot = resolve; });
  });
  session.writeOutput("first\r\n");
  await write(session.term, "");
  assert.equal(typeof releasePublish, "function");
  session.writeOutput(("scroll output " + "x".repeat(62) + "\r\n").repeat(14000) + "last before recovery\r\n");
  await write(session.term, "");
  assert.equal(session.isRemoteShared, true);
  assert.equal(session.isRemoteSyncing, true);
  assert.equal(session.remotePendingUnits, 0);
  assert.deepEqual(calls.map(call => call.command), ["remote_publish"]);

  releasePublish();
  await new Promise(resolve => setImmediate(resolve));
  await write(session.term, "");
  assert.equal(typeof releaseSnapshot, "function");
  assert.equal(calls[1].cause, "outputBacklog");
  assert.ok(calls[1].pendingUnits > 1024 * 1024);
  assert.match(calls[2].data, /last before recovery/);
  assert.equal(calls[2].seq, 2);
  assert.equal(session.isRemoteSyncing, true);

  session.writeOutput("after snapshot\r\n");
  await write(session.term, "");
  assert.equal(calls.length, 3);
  releaseSnapshot();
  await session.remoteWork;
  assert.equal(session.isRemoteSyncing, false);
  assert.equal(session.isRemoteControllable, true);
  assert.equal(calls[3].seq, 3);
  assert.equal(calls[3].data, "after snapshot\r\n");
  assert.ok(calls.every(call => call.command !== "remote_share"));
});

test("a rejected publish retries a fresh snapshot and disabling sharing cancels a queued retry", async context => {
  const calls = [];
  const previousWindow = globalThis.window, previousPerformance = globalThis.performance;
  let clock = 0, timer, timerId = 0;
  globalThis.performance = { now: () => clock };
  globalThis.window = {
    setTimeout(callback, delay) { timer = { callback, delay, id: ++timerId }; return timerId; },
    clearTimeout(id) { if (timer?.id === id) timer = undefined; },
  };
  context.after(() => { globalThis.window = previousWindow; globalThis.performance = previousPerformance; });
  let failPublish = true, failures = 2;
  const session = sharedTerminal(context, async (command, args) => {
    calls.push({ command, ...args });
    if (command === "remote_publish" && failPublish) throw new Error("mock IPC error");
    if (command === "remote_snapshot" && failures-- > 0) throw new Error("mock snapshot error");
  });
  async function runRetry(delay) {
    assert.equal(timer?.delay, delay);
    const { callback } = timer;
    timer = undefined;
    clock += delay;
    callback();
    await session.remoteWork;
  }
  session.writeOutput("latest local screen\r\n");
  await write(session.term, "");
  await session.remoteWork;
  assert.equal(calls[1].cause, "publishFailed");
  assert.ok(session.isRemoteSyncing && session.isRemoteShared);
  await runRetry(1000);
  assert.ok(session.isRemoteSyncing && session.isRemoteShared);
  await runRetry(2000);
  assert.equal(calls.at(-1).retries, 2);
  assert.match(calls.at(-1).data, /latest local screen/);
  assert.ok(!session.isRemoteSyncing && session.isRemoteShared);

  failures = 1;
  session.writeOutput("another failure\r\n");
  await write(session.term, "");
  await session.remoteWork;
  assert.equal(timer.delay, 1000);
  await session.setRemoteShared(false, false);
  assert.equal(timer, undefined);
  assert.ok(!session.isRemoteSyncing && !session.isRemoteShared);
  assert.equal(calls.at(-1).command, "remote_share");
  failPublish = false;
  await session.setRemoteShared(true, false);
  session.writeOutput("new share\r\n");
  await write(session.term, "");
  await session.remoteWork;
  assert.equal(calls.at(-1).seq, 1);
  assert.equal(calls.at(-1).data, "new share\r\n");
});

test("controller applies inherited permissions to new and restarted sessions and preserves exceptions", async () => {
  const storage = new Map();
  globalThis.localStorage = { getItem: key => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, value) };
  let enabled = false;
  globalThis.remoteFixture = { invoke: async command => {
    if (command === "remote_start") enabled = true;
    if (command === "remote_stop") enabled = false;
    return enabled ? { enabled: true, port: 18765, origins: [], sessions: [], clients: 0 } : null;
  } };
  const session = id => ({
    id, generation: 1, isRunning: true, isRemoteShared: false, isRemoteControllable: false, isRemoteSyncing: false,
    remoteInfo() { return { id: this.id, generation: this.generation, title: "会话 " + this.id }; },
    remoteDisabled() { this.isRemoteShared = false; this.isRemoteControllable = false; },
    async setRemoteShared(share, input) { this.isRemoteShared = share; this.isRemoteControllable = input; },
  });
  const inherited = session(1), exception = session(2);
  const ssh = { ...session(4), isSsh: true };
  const tabs = { sessions: [inherited, exception, ssh] };
  const controller = new RemoteController(tabs);
  await controller.start(18765, false);
  assert.equal(inherited.isRemoteShared, true);
  assert.equal(inherited.isRemoteControllable, false);
  assert.ok(controller.sessions.includes(ssh));
  await Promise.all([controller.sync(), controller.setDefaults({ share: false, input: false })]);
  assert.equal(inherited.isRemoteShared, false);
  await controller.setDefaults({ share: true, input: false });
  await controller.setPolicy(exception, "readonly");
  await controller.setDefaults({ share: true, input: true });
  assert.equal(inherited.isRemoteControllable, true);
  assert.equal(exception.isRemoteControllable, false);
  const created = session(3);
  tabs.sessions.push(created);
  await controller.sync();
  assert.equal(created.isRemoteControllable, true);
  created.generation++; created.remoteDisabled();
  await controller.sync();
  assert.equal(created.isRemoteShared, true);
  await controller.setDefaults({ share: false, input: true });
  assert.equal(inherited.isRemoteShared, false);
  assert.equal(created.isRemoteShared, false);
  assert.equal(exception.isRemoteShared, true);
  await controller.setPolicy(created, "control");
  assert.equal(created.isRemoteControllable, true);
  created.isRemoteSyncing = true;
  await controller.sync();
  assert.equal(created.isRemoteShared, true);
  await controller.setPolicy(created, "off");
  assert.equal(created.isRemoteShared, false);
  await controller.setPolicy(created, "control");
  await Promise.all([controller.setDefaults({ share: true, input: false }), controller.setDefaults({ share: true, input: true })]);
  assert.equal(inherited.isRemoteControllable, true);
  assert.equal(ssh.isRemoteShared, true);
  assert.equal(ssh.isRemoteControllable, true);
  await controller.stop();
  assert.ok(tabs.sessions.every(item => !item.isRemoteShared));
  assert.deepEqual(new RemoteController(tabs).defaults, { share: true, input: true });
  let finishRefresh;
  globalThis.remoteFixture.invoke = command => {
    if (command === "remote_status") return new Promise(resolve => { finishRefresh = resolve; });
    return Promise.resolve();
  };
  const staleRefresh = controller.refresh();
  await controller.stop();
  finishRefresh({ enabled: true, port: 18765, origins: [], sessions: [], clients: 0 });
  await staleRefresh;
  assert.equal(controller.status, null);
});

test("Agent and terminal share the same tabs and permission rules without excluding either view", async () => {
  const storage=new Map(),calls=[];
  globalThis.localStorage={getItem:key=>storage.get(key)??null,setItem:(key,value)=>storage.set(key,value)};
  globalThis.remoteFixture={invoke:async(command,args)=>{calls.push([command,args]);return null;}};
  const session=id=>({
    id,generation:1,isRunning:true,isRemoteShared:true,isRemoteControllable:false,isRemoteSyncing:false,isAgentMode:false,
    remoteInfo(){return {id:this.id,generation:this.generation,title:"Session "+this.id};},
    setAgentRuntime(value){this.isAgentMode=Boolean(value);},
    remoteDisabled(){this.isRemoteShared=false;},
    async setRemoteShared(value,input){this.isRemoteShared=value;this.isRemoteControllable=value&&input;},
  });
  const one=session(1),two=session(2),tabs={sessions:[one,two],byId:id=>tabs.sessions.find(row=>row.id===id)};
  const controller=new RemoteController(tabs);
  controller.status={enabled:true,port:18765,origins:[],sessions:[],clients:0};
  await controller.updateAgents([{runtimeId:"a",tabId:1,generation:1,state:"idle",shared:false,allowControl:false},{runtimeId:"b",tabId:2,generation:1,state:"idle",shared:false,allowControl:false}]);
  assert.ok(one.isAgentMode&&two.isAgentMode);
  assert.ok(one.isRemoteShared&&two.isRemoteShared);
  assert.equal(controller.sharedCount,2,"one shared tab must not be counted twice across views");
  assert.ok(controller.agents.every(row=>row.shared&&!row.allowControl));
  controller.agents[0].readOnly=true;
  await controller.setDefaults({share:true,input:true});
  assert.equal(controller.agents[0].allowControl,false);
  assert.ok(one.isRemoteControllable);
  controller.agents[0].readOnly=false;
  await controller.setPolicy(two,"readonly");
  await controller.setDefaults({share:true,input:true});
  assert.equal(controller.agents[0].allowControl,true);
  assert.equal(controller.agents[1].allowControl,false);
  assert.ok(one.isRemoteShared&&one.isRemoteControllable);
  assert.ok(two.isRemoteShared&&!two.isRemoteControllable);
  await controller.setDefaults({share:false,input:false});
  assert.equal(controller.agents[0].shared,false);
  assert.equal(controller.agents[1].shared,true);
  assert.ok(!one.isRemoteShared&&two.isRemoteShared);
  assert.equal(controller.sharedCount,1);
  await controller.setPolicy(one,"control");
  assert.equal(controller.agents[0].allowControl,true);
  assert.ok(one.isRemoteShared&&one.isRemoteControllable);
  assert.equal(controller.sharedCount,2);
  await controller.updateAgents([{...controller.agents[0],state:"exited"},{...controller.agents[1]}]);
  assert.equal(one.isAgentMode,false,"an ended Agent must not keep the shell in Agent mode");
  assert.ok(one.isRemoteShared&&one.isRemoteControllable&&two.isAgentMode);
  assert.equal(controller.sharedCount,2);
  one.generation++;
  await controller.updateAgents([{runtimeId:"old",tabId:1,generation:1,state:"idle",shared:false,allowControl:false}]);
  assert.equal(one.isAgentMode,false);
  assert.ok(!calls.some(([command,args])=>command==="agent_runtime_share"&&args.runtimeId==="old"));
});
test("late joining restores alternate screen and incremental output", async () => {
  const source = new Terminal({ cols: 80, rows: 24, allowProposedApi: true });
  const viewer = new Terminal({ cols: 80, rows: 24, allowProposedApi: true, disableStdin: true });
  const serialize = new SerializeAddon();
  const pending = new PendingTerminalSequence();
  source.loadAddon(serialize);
  const initial = "history\r\n\x1b[?1049h\x1b[2J\x1b[3;4HAgent 正在运行\x1b[6;2H> ";
  await write(source, initial);
  pending.feed(initial);
  await write(viewer, serialize.serialize({ scrollback: 300 }) + pending.snapshot());
  assert.equal(viewer.buffer.active.type, "alternate");
  assert.deepEqual(screen(viewer), screen(source));
  await Promise.all([write(source, "继续处理"), write(viewer, "继续处理")]);
  assert.deepEqual(screen(viewer), screen(source));
  source.dispose(); viewer.dispose();
});

test("snapshots preserve a control sequence split across output frames", async () => {
  for (const [prefix, suffix] of [["\x1b[31", "mred"], ["\x1b]0;partial", " title\x07text"], ["\x1b(", "Bplain"]]) {
    const source = new Terminal({ cols: 80, rows: 24, allowProposedApi: true });
    const viewer = new Terminal({ cols: 80, rows: 24, allowProposedApi: true, disableStdin: true });
    const serialize = new SerializeAddon(); source.loadAddon(serialize);
    const pending = new PendingTerminalSequence();
    await write(source, "before" + prefix); pending.feed("before" + prefix);
    await write(viewer, serialize.serialize() + pending.snapshot());
    await Promise.all([write(source, suffix), write(viewer, suffix)]);
    assert.deepEqual(screen(viewer), screen(source));
    pending.feed(suffix); assert.equal(pending.snapshot(), "");
    source.dispose(); viewer.dispose();
  }
});

test("mirror terminals never send device-query responses back to the PTY", async () => {
  const source = new Terminal({ cols: 80, rows: 24 });
  const viewer = new Terminal({ cols: 80, rows: 24, disableStdin: true });
  const sourceReplies = [];
  const viewerReplies = [];
  source.onData(data => sourceReplies.push(data)); viewer.onData(data => viewerReplies.push(data));
  const queries = "\x1b[6n\x1b[c";
  await Promise.all([write(source, queries), write(viewer, queries)]);
  assert.ok(sourceReplies.length > 0);
  assert.equal(viewerReplies.length, 0);
  source.dispose(); viewer.dispose();
});

test("switching sessions discards queued old output and waits before resetting", async () => {
  const callbacks = [];
  let content = "";
  let acknowledgements = 0;
  const mirror = new TerminalMirror({
    reset() { content = ""; },
    write(data, callback) { callbacks.push(() => { content += data; callback(); }); },
  }, () => {});
  const frame = (data, snapshot = false) => ({ data, snapshot, cols: 80, rows: 24 });
  mirror.write(frame("old snapshot", true), () => { acknowledgements++; });
  await Promise.resolve();
  mirror.write(frame("stale output"), () => { acknowledgements++; });
  mirror.invalidate();
  mirror.write(frame("new snapshot", true), () => { acknowledgements++; });
  mirror.write(frame(" + delta"), () => { acknowledgements++; });
  callbacks.shift()();
  for (let index = 0; index < 12; index++) await Promise.resolve();
  callbacks.shift()();
  for (let index = 0; index < 12; index++) await Promise.resolve();
  callbacks.shift()();
  await mirror.flush();
  assert.equal(content, "new snapshot + delta");
  assert.equal(acknowledgements, 2);
});
