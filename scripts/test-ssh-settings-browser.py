"""使用独立 Google Chrome 和模拟 IPC 验证 SSH 设置、认证进度及手动回退，不启动 sTerm。"""
import argparse
import functools
import http.server
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
import urllib.request

import websocket

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[1]


class CDP:
    def __init__(self, url):
        self.ws = websocket.create_connection(url, suppress_origin=True, timeout=15)
        self.sequence = 0

    def call(self, method, params=None):
        self.sequence += 1
        self.ws.send(json.dumps({"id": self.sequence, "method": method, "params": params or {}}))
        while True:
            response = json.loads(self.ws.recv())
            if response.get("id") == self.sequence:
                if "error" in response:
                    raise RuntimeError(str(response["error"]))
                return response.get("result", {})

    def evaluate(self, expression):
        result = self.call("Runtime.evaluate", {"expression": expression, "awaitPromise": True, "returnByValue": True})
        if result.get("exceptionDetails"):
            raise RuntimeError(str(result["exceptionDetails"]))
        return result.get("result", {}).get("value")

    def until(self, expression):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            if self.evaluate(expression):
                return
            time.sleep(0.05)
        raise AssertionError(expression + " :: " + str(self.evaluate("document.body.innerText")))


class Handler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--node", required=True)
    parser.add_argument("--chrome", required=True)
    parser.add_argument("--temp-dir", required=True)
    args = parser.parse_args()
    destination = Path(args.temp_dir).resolve()
    if not destination.is_relative_to(ROOT / ".tmp"):
        raise RuntimeError("测试目录必须位于项目 .tmp 内")
    parent = destination
    while not parent.exists():
        parent = parent.parent
    if os.name == "nt" and parent.stat().st_dev == Path("C:/").stat().st_dev:
        raise RuntimeError("测试目录不得位于 C 盘")
    if "chrome" not in Path(args.chrome).name.lower() or not Path(args.chrome).is_file():
        raise RuntimeError("必须显式指定 Google Chrome")
    destination.mkdir()
    (destination / "temp").mkdir()
    environment = {**os.environ, "TEMP": str(destination / "temp"), "TMP": str(destination / "temp")}
    adapter = destination / "tauri.js"
    adapter.write_text("""
export const invoke = (command, args) => window.sshTest.invoke(command, args);
export class Channel { constructor(onmessage) { this.onmessage = onmessage; } }
export const getVersion = async () => 'test';
export const listen = async () => () => {};
""", encoding="utf-8")
    entry = """
import { openSettings } from './src/ui/settings';
import { renderSshPrompt, renderSshProgress } from './src/ssh/forms';
import { SshConnection } from './src/ssh/connection';
window.sshTest = {
  responses: [], calls: [], failGet: false, failSave: false, deferGet: false,
  invoke(command, args) {
    this.calls.push(command);
    const settings = () => ({autoOtp: localStorage.getItem('ssh-fixture-auto-otp') === 'true'});
    if (command === 'ssh_settings_get') {
      if (this.failGet) return Promise.reject('synthetic read failure');
      if (this.deferGet) return new Promise(resolve => { this.resolveGet = resolve; });
      return Promise.resolve(settings());
    }
    if (command === 'ssh_settings_set_auto_otp') {
      if (this.failSave) return Promise.reject('synthetic save failure');
      localStorage.setItem('ssh-fixture-auto-otp', String(args.enabled));
      return Promise.resolve(settings());
    }
    if (command === 'ssh_connect') { this.channel = args.onEvent; return Promise.resolve(); }
    if (command === 'ssh_close') { this.cancelled = true; return Promise.resolve(); }
    throw new Error('Unexpected IPC: ' + command);
  },
  settings() { openSettings({page: 'ssh', shellId: 'fixture', onTermFont() {}, remote: {}}); },
  mount(prompt, request) {
    document.body.replaceChildren();
    const container = document.createElement('div'); document.body.append(container);
    this.controller = new AbortController(); this.responses = [];
    renderSshPrompt(container, 'fixture@127.0.0.1', prompt,
      async answers => { this.responses.push(answers); },
      () => this.controller.abort(), this.controller.signal, request);
  },
  choice() { this.mount({type:'choice', instructions:'MFA', choices:[{value:'7',label:'OTP'},{value:'2',label:'OTP_RADIUS'}]}); },
  otp() { this.mount({type:'otp', instructions:'Please Enter MFA Code.', canImport:true, hasTotp:true},
    async () => ({value:'123456', expiresAt:Date.now()+60000})); },
  deferredOtp() { this.mount({type:'otp', instructions:'MFA', canImport:true, hasTotp:true},
    () => new Promise(resolve => { this.resolveCode = resolve; })); },
  connect() {
    document.body.replaceChildren();
    const container = document.createElement('div'); document.body.append(container);
    const connection = new SshConnection({host:'127.0.0.1',port:2222,username:'fixture'}, 'fixture');
    const cancel = () => { void connection.close(1, 2); };
    this.ready = false;
    void connection.start(1, 2, {cols:80,rows:24}, {
      prompt() {}, output() {}, closed() {}, notice() {},
      progress: message => renderSshProgress(container, message, cancel),
    }).then(() => { this.ready = true; });
  },
};
window.testReady = true;
"""
    build = """
const {build} = require('esbuild');
const path = require('node:path');
const destination = process.argv[1], adapter = process.argv[2], entry = process.argv[3];
build({stdin:{contents:entry,resolveDir:process.cwd()},bundle:true,format:'iife',
  outfile:path.join(destination,'test.js'),alias:{
    '@tauri-apps/api/core':adapter,'@tauri-apps/api/app':adapter,'@tauri-apps/api/event':adapter,
  }}).catch(error=>{console.error(error);process.exitCode=1;});
"""
    subprocess.run([args.node, "-e", build, str(destination), str(adapter), entry], cwd=ROOT, env=environment, check=True)
    (destination / "style.css").write_text((ROOT / "src/style.css").read_text(encoding="utf-8"), encoding="utf-8")
    (destination / "index.html").write_text('<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="style.css"><script defer src="test.js"></script>', encoding="utf-8")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Handler, directory=str(destination)))
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    chrome = None
    browser = None
    try:
        with (destination / "chrome.log").open("wb") as log:
            chrome = subprocess.Popen([
                args.chrome, "--headless=new", "--disable-extensions", "--remote-debugging-port=0",
                "--user-data-dir=" + str(destination / "profile"), "--disk-cache-dir=" + str(destination / "cache"),
                "--crash-dumps-dir=" + str(destination / "crash"), "--disable-background-networking",
                "--disable-component-update", "--disable-breakpad", "--no-first-run", "--no-default-browser-check",
                f"http://127.0.0.1:{server.server_port}/",
            ], env=environment, stdout=log, stderr=log, creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
            port_file = destination / "profile/DevToolsActivePort"
            deadline = time.monotonic() + 15
            while not port_file.exists() and time.monotonic() < deadline:
                time.sleep(0.1)
            port = int(port_file.read_text(encoding="utf-8").splitlines()[0])
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=10) as response:
                target = next(page for page in json.load(response) if page["type"] == "page")
            browser = CDP(target["webSocketDebuggerUrl"])
            browser.until("window.testReady")
            browser.evaluate("sshTest.settings()")
            switch = 'document.querySelector("[aria-label=\\"自动完成 OTP 验证\\"]")'
            browser.until(f"{switch} && !{switch}.disabled")
            assert browser.evaluate(f"!{switch}.checked")
            browser.evaluate(f"{switch}.click()")
            browser.until(f"{switch}.checked && !{switch}.disabled")
            browser.evaluate('document.querySelector(".settings-close").click();sshTest.settings()')
            browser.until(f"{switch}.checked && !{switch}.disabled")
            print("PASS Chrome SSH settings default off, explicit enable and reopen persistence", flush=True)

            browser.evaluate(f"sshTest.failSave=true;{switch}.click()")
            browser.until(f"{switch}.checked && !{switch}.disabled && document.querySelector('.settings-error').textContent.includes('synthetic save failure')")
            browser.evaluate(f"sshTest.failSave=false;{switch}.click()")
            browser.until(f"!{switch}.checked && !{switch}.disabled")
            browser.evaluate('document.querySelector(".settings-close").click();sshTest.failGet=true;sshTest.settings()')
            browser.until(f"{switch}.disabled && document.querySelector('.settings-error').textContent.includes('synthetic read failure')")
            browser.evaluate('document.querySelector(".settings-close").click();sshTest.failGet=false;sshTest.deferGet=true;sshTest.settings();window.oldSwitch=document.querySelector("[role=switch]");Array.from(document.querySelectorAll(".settings-nav-item")).find(item=>item.textContent==="关于").click();sshTest.resolveGet({autoOtp:true})')
            browser.until("!oldSwitch.isConnected && oldSwitch.disabled && !oldSwitch.checked")
            print("PASS Chrome save rollback, disable persistence, read failure and disposed-page response", flush=True)

            browser.evaluate("sshTest.choice()")
            assert browser.evaluate("sshTest.responses.length===0")
            browser.evaluate('document.querySelector("select").value="7";document.querySelector("form").requestSubmit()')
            browser.until("sshTest.responses.length===1")
            assert browser.evaluate("sshTest.responses[0][0]==='7'")
            browser.evaluate("sshTest.otp()")
            browser.until('document.querySelector("input.dialog-input").value==="123456"')
            assert browser.evaluate("sshTest.responses.length===0")
            browser.evaluate('document.querySelector("form").requestSubmit()')
            browser.until("sshTest.responses.length===1")
            assert browser.evaluate("sshTest.responses[0][0]==='123456'")
            print("PASS Chrome manual MFA choice and TOTP fill still require explicit submission", flush=True)

            browser.evaluate("sshTest.deferredOtp()")
            browser.evaluate('document.querySelector("input.dialog-input").value="654321";document.querySelector("input.dialog-input").dispatchEvent(new Event("input"));sshTest.resolveCode({value:"123456",expiresAt:Date.now()+60000})')
            browser.until('document.querySelector("input.dialog-input").value==="654321"')
            assert browser.evaluate("sshTest.responses.length===0")
            browser.evaluate("sshTest.deferredOtp();sshTest.controller.abort();sshTest.resolveCode({value:'123456',expiresAt:Date.now()+60000})")
            browser.until('document.querySelector("input.dialog-input").value===""')
            assert browser.evaluate("sshTest.responses.length===0")
            print("PASS Chrome manual editing and cancellation reject late TOTP fills", flush=True)

            browser.evaluate("sshTest.connect();sshTest.channel.onmessage({type:'progress',message:'正在自动验证…'})")
            browser.until('document.querySelector("[role=status]").textContent==="正在自动验证…"')
            assert browser.evaluate('!document.querySelector("input,select")')
            browser.evaluate('document.querySelector("button").click()')
            browser.until("sshTest.cancelled")
            browser.evaluate("sshTest.channel.onmessage({type:'connected'})")
            browser.until("sshTest.ready")
            print("PASS Chrome automatic progress routing and cancel action without credential forms", flush=True)
    finally:
        if browser:
            try:
                browser.call("Browser.close")
            except Exception:
                pass
            browser.ws.close()
        if chrome:
            try:
                chrome.wait(timeout=10)
            except subprocess.TimeoutExpired:
                chrome.terminate()
                chrome.wait(timeout=5)
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


if __name__ == "__main__":
    main()
