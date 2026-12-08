import argparse
import base64
import hashlib
import http.server
import json
import os
import re
from pathlib import Path
import shutil
import socket
import stat
import subprocess
import sys
import threading
import time
import urllib.request
import uuid

import paramiko
import psutil
import websocket
from test_agent_sessions import terminal_screen

sys.stdout.reconfigure(encoding="utf-8")
sys.stderr.reconfigure(encoding="utf-8")


REPO = Path(__file__).resolve().parent.parent
CREATE_NO_WINDOW = 0x08000000


def wait_until(predicate, seconds=45):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = predicate()
        if result:
            return result
        time.sleep(0.15)
    raise AssertionError("等待隔离集成结果超时")


class Chrome:
    def __init__(self, executable, root, address, environment):
        profile = root / "chrome"
        self.process = subprocess.Popen([str(executable), "--headless=new", "--remote-debugging-port=0", "--user-data-dir=" + str(profile),
            "--disk-cache-dir=" + str(root / "chrome-cache"), "--crash-dumps-dir=" + str(root / "chrome-crash"), "--disable-extensions",
            "--disable-background-networking", "--disable-component-update", "--disable-breakpad", "--no-first-run", "--no-default-browser-check", address],
            env=environment, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=CREATE_NO_WINDOW)
        ready = profile / "DevToolsActivePort"
        wait_until(ready.exists, 20)
        port = int(ready.read_text().splitlines()[0])
        targets = json.load(urllib.request.urlopen("http://127.0.0.1:" + str(port) + "/json/list"))
        self.socket = websocket.create_connection(next(target["webSocketDebuggerUrl"] for target in targets if target["type"] == "page"), suppress_origin=True, timeout=20)
        self.sequence = 0

    def call(self, method, params):
        self.sequence += 1
        self.socket.send(json.dumps({"id": self.sequence, "method": method, "params": params}))
        while True:
            value = json.loads(self.socket.recv())
            if value.get("id") == self.sequence:
                assert "error" not in value, value
                return value.get("result", {})

    def evaluate(self, expression):
        value = self.call("Runtime.evaluate", {"expression": expression, "awaitPromise": True, "returnByValue": True})
        assert "exceptionDetails" not in value, value
        return value.get("result", {}).get("value")

    def until(self, expression):
        try:
            return wait_until(lambda: self.evaluate(expression), 20)
        except AssertionError:
            print(self.evaluate("document.body.innerText"), file=sys.stderr)
            raise

    def close(self):
        self.socket.close()
        self.process.terminate()
        self.process.wait(timeout=10)


class SshFixture(paramiko.ServerInterface):
    def __init__(self):
        self.requests = []

    def check_auth_password(self, username, password):
        return paramiko.AUTH_SUCCESSFUL if (username, password) == ("probe", "sterm-fixture") else paramiko.AUTH_FAILED

    def get_allowed_auths(self, username):
        return "password"

    def check_channel_request(self, kind, channel):
        self.requests.append(kind)
        return paramiko.OPEN_SUCCEEDED if kind == "session" else paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

    def check_channel_pty_request(self, channel, term, width, height, pixelwidth, pixelheight, modes):
        self.requests.append("pty")
        return True

    def check_channel_window_change_request(self, channel, width, height, pixelwidth, pixelheight):
        return True

    def check_channel_exec_request(self, channel, command):
        self.requests.append("exec")
        return False

    def check_channel_shell_request(self, channel):
        self.requests.append("shell")

        def incoming():
            try:
                channel.sendall(b"STERM_SSH_READY> ")
                while True:
                    data = channel.recv(32768)
                    if not data:
                        break
                    channel.sendall(data)
            except (OSError, EOFError):
                pass
            finally:
                channel.close()

        threading.Thread(target=incoming, daemon=True).start()
        return True


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--distribution", default="Ubuntu-24.04")
    arguments = parser.parse_args()
    volume = subprocess.run(["node", "--input-type=module", "-e", 'import fs from "node:fs"; process.exit(fs.statSync(process.cwd()).dev===fs.statSync("C:/").dev?1:0);'], cwd=REPO)
    assert volume.returncode == 0, "验证需要非 C 盘工作区"
    root = REPO / ".tmp" / ("linux-agent-mode-" + uuid.uuid4().hex)
    root.mkdir()
    linux_root = subprocess.check_output(["wsl.exe", "--distribution", arguments.distribution, "--exec", "wslpath", "-a", "-u", str(root)], text=True).strip()
    environment = {key: value for key, value in os.environ.items() if not any(part in key.upper() for part in ("API_KEY", "TOKEN", "SECRET", "PASSWORD", "AUTH", "PROXY", "CODEX", "CLAUDE", "ANTHROPIC"))}
    for name in ("temp", "appdata", "appdata/data", "localappdata", "webview", "claude", "codex", "workspace", "cache", "linux"):
        (root / name).mkdir()
    environment.update({"TEMP": str(root / "temp"), "TMP": str(root / "temp"), "PYTHONDONTWRITEBYTECODE": "1", "PYTHONUTF8": "1", "NODE_DISABLE_COMPILE_CACHE": "1"})
    transports = []
    ssh_fixtures = []
    chrome = None
    app = None
    mock = None
    feishu = None
    ssh_listener = None
    endpoint = None

    def drive(command):
        result = subprocess.run([sys.executable, "-B", str(REPO / "scripts/agent-mode-drive.py"), str(root), json.dumps(command)], env=environment, capture_output=True, text=True, encoding="utf-8", timeout=50, creationflags=CREATE_NO_WINDOW)
        if result.returncode:
            raise AssertionError(result.stdout + result.stderr)
        return json.loads(result.stdout)["result"]

    def native(tab, data):
        return drive({"action": "ssh_write" if tab in (902, 903) else "write", "tab": tab, "data": data})

    def terminal_text(tab):
        file = root / "appdata" / ("probe-terminal-" + str(tab) + ".ansi")
        return file.read_bytes().decode(errors="replace") if file.exists() else ""

    def snapshot(runtime):
        return drive({"action": "snapshot", "runtimeId": runtime})

    def mock_action(route):
        code = "import urllib.request;urllib.request.urlopen(" + repr(endpoint + route) + ").close()"
        subprocess.run(["wsl.exe", "--distribution", arguments.distribution, "--exec", "python3", "-B", "-c", code], check=True, creationflags=CREATE_NO_WINDOW)

    def web_request(path, body=None):
        return chrome.evaluate("(async()=>{const r=await fetch(" + json.dumps(path) + ",{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(" + json.dumps(body) + ")});return {status:r.status,body:await r.json()}})()")

    def web_command(runtime, action, **arguments):
        current = snapshot(runtime)
        command = {"id": uuid.uuid4().hex, "runtimeId": runtime, "sessionId": current["sessionId"],
            "generation": current["generation"], "settingsRevision": current["settingsRevision"], "action": action, **arguments}
        result = web_request("/api/agents/command", command)
        assert result["status"] == 200, result
        def confirmed():
            receipt = web_request("/api/agents/" + runtime + "/commands/" + command["id"])["body"]
            assert receipt["status"] not in ("rejected", "failed"), receipt
            return receipt["status"] == "accepted"
        wait_until(confirmed)
        return command

    def select(runtime):
        chrome.until("Boolean(document.querySelector('[data-runtime=" + json.dumps(runtime) + "]'))")
        chrome.evaluate("document.querySelector('[data-runtime=" + json.dumps(runtime) + "]').click()")
        chrome.until("!document.querySelector('#agent-draft').disabled")

    def prompt(text):
        chrome.until("!document.querySelector('#agent-draft').disabled")
        chrome.evaluate("document.querySelector('#agent-draft').value=" + json.dumps(text) + ";document.querySelector('#agent-draft').dispatchEvent(new Event('input'));document.querySelector('#agent-composer').requestSubmit();true")
        chrome.until("document.querySelector('#agent-draft').value===''")

    def settled(runtime):
        return wait_until(lambda: snapshot(runtime)["state"] in ("idle", "interrupted", "failed") and not snapshot(runtime)["interactions"])

    cards = []
    feishu_fault = {"create": False}
    try:
        linux_repo = linux_root.rsplit("/.tmp/", 1)[0]
        mock = subprocess.Popen(["wsl.exe", "--distribution", arguments.distribution, "--exec", "python3", "-B", linux_repo + "/scripts/mock-agent-model.py", linux_root],
                                env=environment, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=CREATE_NO_WINDOW)
        wait_until(lambda: (root / "mock-endpoint.json").exists(), 15)
        endpoint = json.loads((root / "mock-endpoint.json").read_text())["endpoint"]
        (root / "claude/settings.json").write_text(json.dumps({"permissions":{"defaultMode":"default"},"model": "haiku", "theme": "dark", "autoUpdates": False, "quietStartup": True}), encoding="utf-8")
        (root / "claude/.claude.json").write_text(json.dumps({"hasCompletedOnboarding": True, "hasTrustDialogAccepted": True,
            "customApiKeyResponses": {"approved": ["isolated-placeholder"], "rejected": []}, "hasSeenAutoDefaultNudge":True,"hasResetAutoModeOptInForDefaultOffer":True,
            "projects": {linux_root + "/workspace": {"hasTrustDialogAccepted": True}},
            "officialMarketplaceAutoInstallAttempted": True, "officialMarketplaceAutoInstalled": False,
            "officialMarketplaceAutoInstallRetryCount": 100, "officialMarketplaceAutoInstallNextRetryTime": 4102444800000}), encoding="utf-8")
        (root / "codex/config.toml").write_text('model_provider="sterm_probe"\nmodel="probe"\napproval_policy="on-request"\nsandbox_mode="read-only"\ncheck_for_update_on_startup=false\n'
            '[model_providers.sterm_probe]\nname="sTerm isolated"\nbase_url="' + endpoint + '/v1"\nwire_api="responses"\nrequires_openai_auth=false\n'
            '[analytics]\nenabled=false\n[feedback]\nenabled=false\n[projects."' + linux_root + '/workspace"]\ntrust_level="trusted"\n[tui]\nscreen_reader_detection_done=true\n', encoding="utf-8")
        linux_environment = {"TMPDIR": linux_root + "/temp", "XDG_CACHE_HOME": linux_root + "/cache", "CODEX_HOME": linux_root + "/codex",
            "CLAUDE_CONFIG_DIR": linux_root + "/claude", "CLAUDE_CODE_TMPDIR": linux_root + "/temp", "ANTHROPIC_BASE_URL": endpoint,
            "ANTHROPIC_API_KEY": "sk-ant-sterm-isolated-placeholder", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "DISABLE_TELEMETRY": "1",
            "DISABLE_ERROR_REPORTING": "1", "DISABLE_AUTOUPDATER": "1", "NO_PROXY": "127.0.0.1,localhost", "PS1": "STERM_LINUX_READY> "}
        linux_environment["PATH"] = subprocess.check_output(["wsl.exe", "--distribution", arguments.distribution, "--exec", "sh", "-c", 'printf "%s/.local/bin:%s" "$HOME" "$PATH"'], text=True).strip()
        environment.update({"STERM_DEV_DATA_DIR": str(root / "appdata"), "STERM_DEV_PROBE": "1", "STERM_DEV_CAPTURE_TERMINAL": "1",
            "STERM_DEV_LINUX_DIR": linux_root + "/linux", "STERM_DEV_LINUX_ENV": json.dumps(linux_environment),
            "WEBVIEW2_USER_DATA_FOLDER": str(root / "webview"), "APPDATA": str(root / "appdata"), "LOCALAPPDATA": str(root / "localappdata")})
        config = {"productName": "sTerm Linux Dev", "mainBinaryName": "sTerm-Linux-Dev", "identifier": "io.github.suncodes.sterm.linux-dev",
            "bundle": {"active": False}, "app": {"appDirectoriesOverride": str(root / "appdata"), "windows": [{"label": "main", "title": "sTerm Linux Dev", "visible": False,
            "width": 1150, "height": 760, "decorations": False, "dragDropEnabled": False}]}}
        build_environment = {**environment, "TAURI_CONFIG": json.dumps(config)}
        subprocess.run(["cargo", "build", "--manifest-path", "src-tauri/Cargo.toml", "--profile", "agent-test"], cwd=REPO, env=build_environment, check=True)
        binary = root / "sTerm-Linux-Dev.exe"
        shutil.copy2(REPO / "src-tauri/target/agent-test/sterm.exe", binary)
        for filename in ("conpty.dll", "OpenConsole.exe"):
            shutil.copy2(REPO / "src-tauri/resources/conpty" / filename, root / filename)
        shutil.copytree(REPO / "src-tauri/resources/linux-agent", root / "linux-agent")
        app = subprocess.Popen([str(binary)], cwd=REPO, env=environment, creationflags=CREATE_NO_WINDOW)
        wait_until(lambda: (root / "appdata/probe-ready").exists() or app.poll() is not None, 30)
        assert app.poll() is None, ("隔离应用启动失败", app.returncode)

        class Feishu(http.server.BaseHTTPRequestHandler):
            def log_message(self, *items):
                pass

            def handle_api(self):
                length = int(self.headers.get("content-length", "0"))
                body = json.loads(self.rfile.read(length)) if length else {}
                cards.append({"path": self.path, "body": body})
                result = {"code": 0}
                if "tenant_access_token" in self.path:
                    result.update({"tenant_access_token": "fixture-token", "expire": 7200})
                elif self.path == "/open-apis/cardkit/v1/cards":
                    if feishu_fault["create"]:
                        feishu_fault["create"] = False
                        result["code"] = 99990001
                    else:
                        result["data"] = {"card_id": str(10000 + len(cards))}
                elif "/im/v1/messages" in self.path:
                    result["data"] = {"message_id": "om_fixture_" + str(len(cards)), "thread_id": "omt_fixture"}
                elif "callback/ws/endpoint" in self.path:
                    result["code"] = 1
                raw = json.dumps(result).encode()
                self.send_response(200)
                self.send_header("content-length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            do_POST = handle_api
            do_PUT = handle_api
            do_PATCH = handle_api

        feishu = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Feishu)
        threading.Thread(target=feishu.serve_forever, daemon=True).start()
        drive({"action": "feishu", "port": feishu.server_port})
        remote = drive({"action": "remote"})["origins"][0]
        pair = drive({"action": "pair", "origin": remote})["url"].replace("/#pair=", "/agent.html#pair=")
        chrome_path = Path(os.environ["LOCALAPPDATA"]) / "Google/Chrome/Application/chrome.exe"
        assert chrome_path.is_file(), "需要 Google Chrome"
        chrome = Chrome(chrome_path, root, pair, environment)

        host_key = paramiko.RSAKey.generate(2048)
        fingerprint = "SHA256:" + base64.b64encode(hashlib.sha256(host_key.asbytes()).digest()).decode().rstrip("=")
        ssh_listener = socket.socket()
        ssh_listener.bind(("127.0.0.1", 0))
        ssh_listener.listen(4)
        ssh_port = ssh_listener.getsockname()[1]

        def accept_ssh():
            while True:
                try:
                    stream, peer = ssh_listener.accept()
                except OSError:
                    return
                transport = paramiko.Transport(stream)
                transports.append(transport)
                transport.add_server_key(host_key)
                fixture = SshFixture()
                ssh_fixtures.append(fixture)
                transport.start_server(server=fixture)

        threading.Thread(target=accept_ssh, daemon=True).start()
        for tab in (902, 903):
            drive({"action": "ssh", "tab": tab, "port": ssh_port, "fingerprint": fingerprint})
            wait_until(lambda: "STERM_SSH_READY> " in terminal_text(tab))
            marker = "SSH_TERMINAL_ONLY_" + str(tab)
            native(tab, marker + "\r")
            wait_until(lambda: marker in terminal_text(tab))
            assert ssh_fixtures[-1].requests == ["session", "pty", "shell"], ssh_fixtures[-1].requests
            assert not any(row["tabId"] == tab for row in drive({"action": "list"})["sessions"])
        print("PASS SSH 仅请求原生终端并可输入，不启动辅助 exec 通道或注册 Agent。", flush=True)
        sessions = []
        for tab, agent, kind in ((900, "claude", "WSL"), (901, "codex", "WSL")):
            drive({"action": "shell", "tab": tab, "cwd": str(root / "workspace")})
            time.sleep(1.5)
            native(tab, "wsl --distribution " + arguments.distribution + " --cd '" + linux_root + "/workspace'\r")
            wait_until(lambda: "STERM_LINUX_READY> " in terminal_text(tab))
            native(tab, agent + "\r")
            row = wait_until(lambda: next((row for row in drive({"action": "list"})["sessions"] if row["tabId"] == tab), None))
            runtime = row["runtimeId"]
            sessions.append(row)
            drive({"action": "share", "runtimeId": runtime, "shared": True, "control": False})
            if agent == "codex":
                def codex_ready():
                    screen = terminal_screen(root, tab)
                    if "Update available" in screen or "Release notes:" in screen:
                        native(tab, "\x1b")
                        return False
                    if "Trust this folder?" in screen:
                        native(tab, "\r")
                        return False
                    return "probe" in screen
                wait_until(codex_ready)
            else:
                wait_until(lambda: "haiku" in terminal_text(tab).lower())
            if agent == "codex":
                assert snapshot(runtime)["title"] != "sTerm Agent"
                assert not list((root / "codex/sessions").rglob("*.jsonl")), "空会话不应为接入而触发持久化"
            mock_action("/hold/reset")
            card_offset = len(cards)
            native(tab, "LONG_" + kind + "_" + agent.upper())
            time.sleep(0.3)
            native(tab, "\r")
            marker = "STERM_" + agent.upper() + "_A"
            wait_until(lambda: marker in json.dumps(snapshot(runtime)))
            assert "STERM_" + agent.upper() + "_B" not in json.dumps(snapshot(runtime))
            chrome.until("Boolean(document.querySelector('[data-runtime=" + json.dumps(runtime) + "]'))")
            chrome.evaluate("document.querySelector('[data-runtime=" + json.dumps(runtime) + "]').click()")
            chrome.until("document.querySelector('#agent-messages').innerText.includes(" + json.dumps(marker) + ")")
            assert snapshot(runtime)["capabilities"]["send"]
            assert not snapshot(runtime)["readOnly"]
            assert chrome.evaluate("document.querySelector('#agent-draft').disabled")
            denied = chrome.evaluate("(async()=>{const response=await fetch('/api/agents/command',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(" + json.dumps({"id": "readonly-" + str(tab), "runtimeId": runtime, "generation": 2, "sessionId": row["sessionId"], "action": "sendText", "text": "must not run"}) + ")});return response.status})()")
            assert denied == 409
            before = len(cards)
            wait_until(lambda: marker in json.dumps(cards[card_offset:]))
            mock_action("/hold/release")
            wait_until(lambda: snapshot(runtime)["state"] == "idle")
            wait_until(lambda: any(entry["path"].endswith("/settings") and '"streaming_mode":false' in entry["body"].get("settings", "").replace(" ", "") for entry in cards[before:]))
            chrome.call("Page.reload", {})
            chrome.until("document.querySelector('#agent-messages').innerText.includes('STERM_" + agent.upper() + "_B')")
            print("PASS " + kind + " " + agent + "：原生终端 → AgentHub → Chrome 流式与刷新 → 飞书卡片完成。", flush=True)
        assert len({row["runtimeId"] for row in sessions}) == 2
        for row in sessions:
            current = snapshot(row["runtimeId"])
            assert current["sessionId"] == row["sessionId"]
            assert current["capabilities"]["send"]
        assert sum(entry["path"] == "/open-apis/cardkit/v1/cards" for entry in cards) == 2
        for row in sessions:
            tab, runtime, agent = row["tabId"], row["runtimeId"], row["agent"]
            original = snapshot(runtime)["sessionId"]
            name = "LINUX_SOURCE_" + str(tab)
            if agent == "codex":
                native(tab, "/rename " + name)
                time.sleep(0.3)
                native(tab, "\r")
                time.sleep(0.5)
                wait_until(lambda: snapshot(runtime)["title"] == name)
            native(tab, "/new" if agent == "codex" else "/clear")
            time.sleep(0.3)
            native(tab, "\r")
            wait_until(lambda: snapshot(runtime)["sessionId"] != original and snapshot(runtime)["state"] == "idle")
            if agent == "codex":
                assert snapshot(runtime)["title"] != "sTerm Agent"
                drive({"action":"share","runtimeId":runtime,"shared":True,"control":True})
                select(runtime)
                prompt("APPROVAL_FIRST_WSL_CODEX")
                chrome.until("Boolean(document.querySelector('[data-interaction-decision]'))")
                chrome.evaluate("Array.from(document.querySelectorAll('[data-interaction-decision]')).find(b=>b.textContent.includes('批准一次')).click()")
                settled(runtime)
                drive({"action":"share","runtimeId":runtime,"shared":True,"control":False})
                print("PASS WSL Codex /new 后首轮网页审批，不通过固定名称持久化。",flush=True)
            marker = "LINUX_NEW_" + str(tab)
            native(tab, marker)
            time.sleep(0.3)
            native(tab, "\r")
            wait_until(lambda: snapshot(runtime)["state"] == "idle" and any(marker == item.get("text") for item in snapshot(runtime)["items"]))
            if agent == "codex":
                native(tab, "/resume")
                time.sleep(0.3)
                native(tab, "\r")
                wait_until(lambda: "Resume a previous session" in terminal_screen(root, tab))
                native(tab, name)
                time.sleep(0.7)
                native(tab, "\r")
            else:
                native(tab, "/resume " + original)
                time.sleep(0.3)
                native(tab, "\r")
            wait_until(lambda: snapshot(runtime)["sessionId"] == original and snapshot(runtime)["state"] == "idle")
            assert not any(marker == item.get("text") for item in snapshot(runtime)["items"])
            assert any("LONG_" in item.get("text", "") for item in snapshot(runtime)["items"])
            print("PASS 原生 " + agent + " 会话切换与历史恢复，tab=" + str(tab), flush=True)
        for row in sessions:
            runtime, tab, agent = row["runtimeId"], row["tabId"], row["agent"]
            drive({"action": "share", "runtimeId": runtime, "shared": True, "control": True})
            select(runtime)
            prompt("WEB_WSL_" + agent.upper())
            settled(runtime)
            assert any(item.get("text") == "WEB_WSL_" + agent.upper() for item in snapshot(runtime)["items"])
            mock_action("/hold/reset")
            prompt("LONG_WSL_STOP_" + agent.upper())
            wait_until(lambda: snapshot(runtime)["state"] == "running")
            chrome.until("!document.querySelector('#agent-stop').disabled")
            chrome.evaluate("document.querySelector('#agent-stop').click()")
            settled(runtime)
            mock_action("/hold/release")
            print("PASS WSL " + agent + " 网页发送与停止原生回合。", flush=True)

            prompt("APPROVAL_WSL_" + agent.upper())
            interaction = wait_until(lambda: next(iter(snapshot(runtime)["interactions"]), None))
            assert interaction["kind"] == "approval", interaction
            chrome.until("Boolean(document.querySelector('[data-interaction-decision]'))")
            # 跨过一次 24 秒长轮询；审批等待不能阻止宿主和其他会话同步。
            deadline = time.monotonic() + 31
            while time.monotonic() < deadline:
                assert any(item["id"] == interaction["id"] for item in snapshot(runtime)["interactions"])
                time.sleep(0.5)
            chrome.call("Page.reload", {})
            chrome.until("Boolean(document.querySelector('[data-interaction-decision]'))")
            chrome.evaluate("Array.from(document.querySelectorAll('[data-interaction-decision]')).find(b=>b.textContent.includes('批准一次')).click()")
            settled(runtime)
            if agent == "claude":
                assert (root / "workspace" / "APPROVAL_WSL_CLAUDE.txt").exists()
            else:
                assert any("STERM_APPROVAL" in item.get("text", "") for item in snapshot(runtime)["items"])
            stale = web_request("/api/agents/command", {"id":uuid.uuid4().hex,"runtimeId":runtime,"sessionId":snapshot(runtime)["sessionId"],
                "generation":row["generation"],"action":"respondInteraction","requestId":interaction["id"],"response":{"decision":"accept"}})
            assert stale["status"] == 409, stale
            print("PASS WSL " + agent + " 审批等待超过 30 秒、原生执行及迟到回复拒绝。", flush=True)

            prompt("APPROVAL_NATIVE_WSL_" + agent.upper())
            wait_until(lambda: bool(snapshot(runtime)["interactions"]))
            time.sleep(1)
            native(tab, "\r" if agent == "claude" else "y")
            settled(runtime)
            print("PASS WSL " + agent + " 终端审批后网页同步关闭。", flush=True)

            prompt("APPROVAL_RACE_WSL_" + agent.upper())
            race = wait_until(lambda: next(iter(snapshot(runtime)["interactions"]), None))
            current = snapshot(runtime)
            commands = [{"id":uuid.uuid4().hex,"runtimeId":runtime,"sessionId":current["sessionId"],"generation":row["generation"],
                "action":"respondInteraction","requestId":race["id"],"response":{"decision":decision}}
                for decision in (("allow","deny") if agent == "claude" else ("accept","cancel"))]
            statuses = chrome.evaluate("Promise.all(" + json.dumps(commands) + ".map(c=>fetch('/api/agents/command',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(c)}).then(r=>r.status)))")
            assert statuses[0] == 200 and statuses[1] in (200,409), statuses
            settled(runtime)
            receipts = [web_request("/api/agents/" + runtime + "/commands/" + command["id"])["body"] for command, status in zip(commands,statuses) if status == 200]
            wait_until(lambda: all(web_request("/api/agents/" + runtime + "/commands/" + receipt["id"])["body"]["status"] in ("accepted","rejected") for receipt in receipts))
            assert sum(web_request("/api/agents/" + runtime + "/commands/" + receipt["id"])["body"]["status"] == "accepted" for receipt in receipts) == 1
            print("PASS WSL " + agent + " 并发审批只确认一个回答。", flush=True)

            if agent == "codex":
                drive({"action":"codex_mode","runtimeId":runtime,"mode":"plan"})
            prompt("QUESTION_WSL_" + agent.upper())
            question = wait_until(lambda: next(iter(snapshot(runtime)["interactions"]), None))
            assert question["kind"] == "question", question
            chrome.until("Boolean(document.querySelector('#interaction-form'))")
            if agent == "claude":
                chrome.evaluate("document.querySelectorAll('input[name=q0]')[1].click();document.querySelectorAll('input[name=q1]')[0].click();document.querySelectorAll('input[name=q1]')[1].click();document.querySelector('[data-question-nav=\"1\"]').click();document.querySelector('#interaction-form').requestSubmit();true")
            else:
                chrome.evaluate("document.querySelectorAll('input[name=q0]')[1].click();document.querySelector('#interaction-form').requestSubmit();true")
            settled(runtime)
            if agent == "codex":
                drive({"action":"codex_mode","runtimeId":runtime,"mode":"default"})
            print("PASS WSL " + agent + " 网页结构化问答。", flush=True)

            prompt("APPROVAL_CANCEL_WSL_" + agent.upper())
            wait_until(lambda: bool(snapshot(runtime)["interactions"]))
            web_command(runtime, "stopTurn", turnId=snapshot(runtime)["turnId"])
            settled(runtime)
            drive({"action":"share","runtimeId":runtime,"shared":True,"control":False})
            chrome.until("document.querySelector('#agent-draft').disabled")
            denied = web_request("/api/agents/command", {"id":uuid.uuid4().hex,"runtimeId":runtime,"sessionId":snapshot(runtime)["sessionId"],
                "generation":row["generation"],"action":"sendText","text":"must not run"})
            assert denied["status"] == 409, denied
            drive({"action":"share","runtimeId":runtime,"shared":True,"control":True})
            select(runtime)
            chrome.call("Page.reload", {})
            chrome.until("!document.querySelector('#agent-draft').disabled")
            print("PASS WSL " + agent + " 等待期间停止、撤权拒绝和刷新恢复。", flush=True)

            if agent == "claude":
                current = snapshot(runtime)
                other_model = next(model for model in current["models"] if model == "sonnet")
                web_command(runtime,"setModel",model=other_model)
                assert other_model in snapshot(runtime)["model"], snapshot(runtime)["model"]
                prompt("WEB_MODEL_WSL_CLAUDE")
                settled(runtime)
                requests = json.loads((root / "mock-requests.json").read_text(encoding="utf-8"))
                assert any("messages" in request and "sonnet" in request.get("model", "") for request in requests)
                # session.model 返回解析后的完整模型名；config.set 接受原生目录中的别名。
                web_command(runtime,"setModel",model="haiku")
                print("PASS WSL Claude 原生模型切换。", flush=True)

        codex_runtime = sessions[1]["runtimeId"]
        select(codex_runtime)
        web_command(codex_runtime,"setModel",model="gpt-6.2-sol")
        assert snapshot(codex_runtime)["model"] == "gpt-6.2-sol"
        options = snapshot(codex_runtime)["permissions"]["options"]
        workspace = next(option for option in options if option["profile"] == ":workspace" and option["approvalPolicy"] == "on-request" and option["reviewer"] == "user" and option["allowed"])
        web_command(codex_runtime,"setPermissions",profile=workspace["profile"],approvalPolicy=workspace["approvalPolicy"],reviewer=workspace["reviewer"])
        web_command(codex_runtime,"setPolicy",sandbox="read-only",approvalPolicy="on-request")
        web_command(codex_runtime,"queue",operation="add",text="WEB_WSL_QUEUE")
        queued = wait_until(lambda: snapshot(codex_runtime)["queuedInputs"])
        web_command(codex_runtime,"queue",operation="update",queueId=queued[0]["id"],text="WEB_WSL_QUEUE_CHANGED")
        assert snapshot(codex_runtime)["queuedInputs"][0]["text"] == "WEB_WSL_QUEUE_CHANGED"
        web_command(codex_runtime,"queue",operation="delete",queueId=queued[0]["id"])
        assert not snapshot(codex_runtime)["queuedInputs"]
        print("PASS WSL Codex 模型、原生权限与队列增改删。", flush=True)

        current = sessions[-1]
        card_offset = len(cards)
        feishu_fault["create"] = True
        native(current["tabId"], "LINUX_COMPLETION_FALLBACK")
        time.sleep(0.3)
        native(current["tabId"], "\r")
        wait_until(lambda: any("已完成" in json.dumps(entry, ensure_ascii=False) and "/im/v1/messages" in entry["path"] for entry in cards[card_offset:]))
        print("PASS WSL 进展卡片失败后的完成通知兜底。", flush=True)
        drive({"action": "shell", "tab": 904, "shell": "cmd", "cwd": str(root / "workspace")})
        time.sleep(1.5)
        native(904, "wsl --distribution " + arguments.distribution + " --cd " + linux_root + "/workspace\r")
        wait_until(lambda: "STERM_LINUX_READY> " in terminal_text(904))
        native(904, "claude CMD_WSL_BODY\r")
        cmd_row = wait_until(lambda: next((row for row in drive({"action": "list"})["sessions"] if row["tabId"] == 904), None))
        wait_until(lambda: "STERM_CLAUDE_B" in json.dumps(snapshot(cmd_row["runtimeId"])))
        drive({"action": "close", "tab": 904})
        print("PASS CMD 的 WSL 启动包装和 Linux 正文接入。", flush=True)
        previous = sessions[0]["runtimeId"]
        native(900,"/exit")
        time.sleep(0.3)
        native(900,"\r")
        wait_until(lambda:snapshot(previous)["state"] == "exited")
        native(900,"claude LINUX_RESTART_BODY\r")
        restarted = wait_until(lambda:next((row for row in drive({"action":"list"})["sessions"] if row["tabId"] == 900 and row["runtimeId"] != previous),None))
        wait_until(lambda:"STERM_CLAUDE_B" in json.dumps(snapshot(restarted["runtimeId"])))
        assert not any(row["runtimeId"] == previous for row in drive({"action":"list"})["sessions"])
        print("PASS Linux 同标签退出后重新启动替换旧 runtime。",flush=True)
        for row in (restarted, sessions[1]):
            runtime, tab = row["runtimeId"], row["tabId"]
            drive({"action":"share","runtimeId":runtime,"shared":True,"control":True})
            wait_until(lambda: snapshot(runtime)["capabilities"]["end"])
            select(runtime)
            mock_action("/hold/reset")
            prompt("LONG_END_WSL_" + row["agent"].upper())
            wait_until(lambda: snapshot(runtime)["state"] == "running")
            current = snapshot(runtime)
            stale_end = web_request("/api/agents/" + runtime + "/end", {"generation":current["generation"],"sessionId":"stale-session"})
            assert stale_end["status"] == 409 and snapshot(runtime)["state"] != "exited", stale_end
            ended = web_request("/api/agents/" + runtime + "/end", {"generation":current["generation"],"sessionId":current["sessionId"]})
            assert ended["status"] == 200, ended
            wait_until(lambda: snapshot(runtime)["state"] == "exited")
            mock_action("/hold/release")
            native(tab, "printf 'STERM_%s_SHELL_ALIVE\\n' WSL\r")
            wait_until(lambda: "STERM_WSL_SHELL_ALIVE" in terminal_text(tab))
            print("PASS WSL " + row["agent"] + " 网页结束 Agent 后保留 Shell。", flush=True)
        for tab in (902, 903):
            drive({"action": "ssh_close", "tab": tab})
        for tab in (900, 901):
            drive({"action": "close", "tab": tab})
        wait_until(lambda: len(drive({"action": "list"})["sessions"]) == 0)
        wait_until(lambda: not any((root / "linux").iterdir()), 15)
        process_probe = """
import os,json
from pathlib import Path
prefix=%s.encode()
remaining=[]
for item in os.scandir('/proc'):
 if not item.name.isdigit() or int(item.name)==os.getpid():continue
 try:
  fields=Path(item.path,'environ').read_bytes().split(b'\\0')
  if any(field.startswith((b'CODEX_HOME='+prefix,b'CLAUDE_CONFIG_DIR='+prefix,b'TMPDIR='+prefix)) for field in fields):
   remaining.append(int(item.name))
 except OSError:pass
print(json.dumps(remaining))
""" % repr(linux_root + "/")
        def no_linux_processes():
            result = subprocess.check_output(["wsl.exe", "--distribution", arguments.distribution, "--exec", "python3", "-B", "-c", process_probe], text=True, creationflags=CREATE_NO_WINDOW)
            return not json.loads(result)
        wait_until(no_linux_processes,15)
        print("PASS WSL 会话隔离、关闭失效与 Linux 辅助资源清理。", flush=True)
    finally:
        if sys.exc_info()[0]:
            for tab in (900, 901, 902, 903, 904):
                text = terminal_text(tab)
                if text:
                    clean = re.sub(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|.)", "", text)
                    print("TERMINAL " + str(tab) + " " + clean[-1500:], file=sys.stderr)
        if chrome:
            chrome.close()
        if app and app.poll() is None:
            try:
                drive({"action": "stop"})
                app.wait(timeout=10)
            except Exception:
                app.terminate()
                app.wait(timeout=10)
        time.sleep(1)
        for transport in transports:
            transport.close()
        if ssh_listener:
            ssh_listener.close()
        if endpoint:
            try:
                mock_action("/shutdown")
            except Exception:
                pass
        if mock:
            try:
                mock.wait(timeout=5)
            except subprocess.TimeoutExpired:
                mock.terminate()
                mock.wait(timeout=5)
        if feishu:
            feishu.shutdown()
            feishu.server_close()
        # wsl.exe 退出后，Windows 的会话宿主仍可能持有启动 cwd；仅回收本次目录中的孤儿宿主。
        expected_cwd = os.path.normcase(str((root / "workspace").resolve()))
        for process in psutil.process_iter(["pid", "name", "ppid"]):
            try:
                if process.info["name"].lower() != "wslhost.exe" or psutil.pid_exists(process.info["ppid"]):
                    continue
                if os.path.normcase(process.cwd()) == expected_cwd:
                    process.terminate()
                    process.wait(timeout=10)
            except (psutil.NoSuchProcess, psutil.AccessDenied):
                pass
        def remove_readonly(function, file, error):
            resolved = Path(file).resolve()
            resolved.relative_to(root.resolve())
            os.chmod(file, stat.S_IWRITE)
            function(file)
        for attempt in range(10):
            try:
                shutil.rmtree(root, onerror=remove_readonly)
                break
            except PermissionError:
                time.sleep(0.5)
        assert not root.exists(), "临时目录未清理：" + str(root)


if __name__ == "__main__":
    main()
