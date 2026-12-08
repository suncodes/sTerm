import argparse
import base64
import fcntl
import http.server
import json
import os
from pathlib import Path
import pty
import select
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.request


REPO = Path(__file__).resolve().parent.parent


class WebSocket:
    def __init__(self, port, token):
        self.stream = socket.create_connection(("127.0.0.1", port), timeout=10)
        nonce = base64.b64encode(os.urandom(16)).decode()
        self.stream.sendall(("GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                             "Sec-WebSocket-Key: " + nonce + "\r\nSec-WebSocket-Version: 13\r\nAuthorization: Bearer " + token + "\r\n\r\n").encode())
        headers = bytearray()
        while not headers.endswith(b"\r\n\r\n"):
            headers.extend(self.stream.recv(1))
        assert b"101 Switching Protocols" in headers, headers
        self.sequence = 0
        self.events = []

    def read_bytes(self, count):
        result = bytearray()
        while len(result) < count:
            data = self.stream.recv(count - len(result))
            if not data:
                raise EOFError("WebSocket 已关闭")
            result.extend(data)
        return bytes(result)

    def send(self, value, opcode=1):
        payload = json.dumps(value).encode() if opcode == 1 else value
        header = bytes([0x80 | opcode])
        size = len(payload)
        header += bytes([0x80 | size]) if size < 126 else bytes([0x80 | 126]) + struct.pack("!H", size)
        mask = os.urandom(4)
        self.stream.sendall(header + mask + bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload)))

    def receive(self):
        first, second = self.read_bytes(2)
        size = second & 127
        if size == 126:
            size = struct.unpack("!H", self.read_bytes(2))[0]
        elif size == 127:
            size = struct.unpack("!Q", self.read_bytes(8))[0]
        assert size < 4 * 1024 * 1024
        payload = self.read_bytes(size)
        if first & 15 == 9:
            self.send(payload, 10)
            return self.receive()
        if first & 15 == 8:
            raise EOFError("WebSocket 已关闭")
        return json.loads(payload)

    def call(self, method, params):
        self.sequence += 1
        self.send({"id": self.sequence, "method": method, "params": params})
        while True:
            value = self.receive()
            if value.get("id") == self.sequence and "method" not in value:
                assert "error" not in value, value
                return value["result"]
            self.events.append(value)


class NativeTerminal:
    def __init__(self, command, environment, cwd):
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, 0x5414, struct.pack("HHHH", 35, 120, 0, 0))

        def configure():
            os.setsid()
            fcntl.ioctl(slave, 0x540E, 0)

        self.process = subprocess.Popen(command, cwd=cwd, env=environment, stdin=slave, stdout=slave, stderr=slave, preexec_fn=configure)
        os.close(slave)
        self.output = bytearray()
        self.done = threading.Event()

        def read():
            while not self.done.is_set():
                if not select.select([self.master], [], [], 0.1)[0]:
                    continue
                try:
                    data = os.read(self.master, 65536)
                    self.output.extend(data)
                    if b"\x1b[6n" in data:
                        os.write(self.master, b"\x1b[1;1R")
                    if b"\x1b]7501;?" in data:
                        os.write(self.master, b"\x1b]7501;?\x1b\\")
                    if b"\x1b[c" in data:
                        os.write(self.master, b"\x1b[?1;2c")
                except OSError:
                    return

        threading.Thread(target=read, daemon=True).start()

    def close(self):
        self.done.set()
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        os.close(self.master)


def wait_until(predicate, terminal, seconds=40):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if predicate():
            return
        if terminal and terminal.process.poll() is not None:
            break
        time.sleep(0.1)
    if terminal:
        print(bytes(terminal.output[-3500:]).decode(errors="replace"), file=sys.stderr)
    raise AssertionError("等待原生 Agent 正文超时")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory")
    arguments = parser.parse_args()
    root = Path(arguments.directory).resolve()
    root.relative_to(REPO / ".tmp")
    root.mkdir(parents=True, exist_ok=False)
    environment = {key: value for key, value in os.environ.items() if not any(part in key.upper() for part in ("API_KEY", "TOKEN", "SECRET", "PASSWORD", "AUTH", "PROXY", "CODEX", "CLAUDE", "ANTHROPIC"))}
    for name in ("temp", "claude", "codex", "workspace", "cache"):
        (root / name).mkdir()
    environment.update({"TMPDIR": str(root / "temp"), "XDG_CACHE_HOME": str(root / "cache"), "CLAUDE_CONFIG_DIR": str(root / "claude"),
                        "CODEX_HOME": str(root / "codex"), "CLAUDE_CODE_TMPDIR": str(root / "temp"), "PYTHONDONTWRITEBYTECODE": "1",
                        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "DISABLE_TELEMETRY": "1", "DISABLE_ERROR_REPORTING": "1", "DISABLE_AUTOUPDATER": "1",
                        "TERM": "xterm-256color", "NO_PROXY": "127.0.0.1,localhost"})
    mock = subprocess.Popen([sys.executable, "-B", str(REPO / "scripts/mock-agent-model.py"), str(root)], env=environment, stdout=subprocess.DEVNULL)
    terminals = []
    backend = None
    server = None
    try:
        wait_until(lambda: (root / "mock-endpoint.json").exists(), None, 10)
        endpoint = json.loads((root / "mock-endpoint.json").read_text())["endpoint"]
        environment.update({"ANTHROPIC_BASE_URL": endpoint, "ANTHROPIC_API_KEY": "sk-ant-sterm-isolated-placeholder"})
        (root / "claude/settings.json").write_text(json.dumps({"model": "haiku", "theme": "dark", "autoUpdates": False, "quietStartup": True}), encoding="utf-8")
        (root / "claude/.claude.json").write_text(json.dumps({"hasCompletedOnboarding": True, "hasTrustDialogAccepted": True,
            "customApiKeyResponses": {"approved": ["isolated-placeholder"], "rejected": []},
            "projects": {str(root / "workspace"): {"hasTrustDialogAccepted": True}},
            "officialMarketplaceAutoInstallAttempted": True, "officialMarketplaceAutoInstalled": False,
            "officialMarketplaceAutoInstallRetryCount": 100, "officialMarketplaceAutoInstallNextRetryTime": 4102444800000}), encoding="utf-8")
        batches = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *items):
                pass

            def do_GET(self):
                value = {"sessionId": ""} if self.path.endswith("/identity") else {"commands": []}
                self.respond(value)

            def do_POST(self):
                value = json.loads(self.rfile.read(int(self.headers["content-length"])))
                batches.append(value)
                self.respond({})

            def respond(self, value):
                raw = json.dumps(value).encode()
                self.send_response(200)
                self.send_header("content-length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        plugin = root / "plugin"
        (plugin / ".claude-plugin").mkdir(parents=True)
        (plugin / "hooks").mkdir()
        (plugin / ".claude-plugin/plugin.json").write_text('{"name":"sterm-agent","version":"0.1.0"}')
        (plugin / "hooks/hooks.json").write_text('{"modules":["./register.js"]}')
        config = {"url": "http://127.0.0.1:" + str(server.server_port) + "/bridge/probe", "readOnly": True, "remoteHistory": True}
        source = (REPO / "integrations/claude-mod/hooks/register.js").read_text(encoding="utf-8").replace("__STERM_TOKEN_ENV__", "STERM_TEST_AUTH")
        (plugin / "hooks/register.js").write_text("const CONFIG = " + json.dumps(config) + ";\n" + source, encoding="utf-8")
        environment["STERM_TEST_AUTH"] = "isolated-test"
        claude = str(Path.home() / ".local/bin/claude")
        terminal = NativeTerminal([claude, "--plugin-dir", str(plugin), "LONG_LINUX_CLAUDE"], environment, root / "workspace")
        terminals.append(terminal)
        wait_until(lambda: "STERM_CLAUDE_A" in json.dumps(batches), terminal)
        assert "STERM_CLAUDE_B" not in json.dumps(batches), "首个正文未在结束前送达"
        urllib.request.urlopen(endpoint + "/hold/release").close()
        wait_until(lambda: "STERM_CLAUDE_B" in json.dumps(batches), terminal)
        sessions = {batch["sessionId"] for batch in batches}
        assert len(sessions) == 1 and next(iter(sessions))
        print("PASS Linux Claude 2.1.322：原生交互终端、同 sessionId、结束前正文与最终正文。", flush=True)
        terminal.close()
        terminals.remove(terminal)
        urllib.request.urlopen(endpoint + "/hold/reset").close()
        (root / "codex/config.toml").write_text('model_provider="sterm_probe"\nmodel="probe"\napproval_policy="on-request"\nsandbox_mode="read-only"\ncheck_for_update_on_startup=false\n'
            '[model_providers.sterm_probe]\nname="sTerm isolated"\nbase_url="' + endpoint + '/v1"\nwire_api="responses"\nrequires_openai_auth=false\n'
            '[analytics]\nenabled=false\n[feedback]\nenabled=false\n[projects."' + str(root / "workspace") + '"]\ntrust_level="trusted"\n'
            '[tui]\nscreen_reader_detection_done=true\n', encoding="utf-8")
        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
        listener.close()
        import hashlib
        digest = hashlib.sha256(environment["STERM_TEST_AUTH"].encode()).hexdigest()
        codex = str(Path.home() / ".local/bin/codex")
        backend = subprocess.Popen([codex, "app-server", "--listen", "ws://127.0.0.1:" + str(port), "--ws-auth", "capability-token", "--ws-token-sha256", digest],
                                   cwd=root / "workspace", env=environment, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(1)
        client = WebSocket(port, environment["STERM_TEST_AUTH"])
        client.call("initialize", {"clientInfo": {"name": "sterm-linux-probe", "version": "1"}, "capabilities": {"experimentalApi": True}})
        client.send({"method": "initialized"})
        thread = client.call("thread/start", {"cwd": str(root / "workspace")})["thread"]["id"]
        client.call("thread/name/set", {"threadId": thread, "name": "sTerm Linux isolated probe"})
        terminal = NativeTerminal([codex, "resume", thread, "--remote", "ws://127.0.0.1:" + str(port), "--remote-auth-token-env", "STERM_TEST_AUTH", "-C", str(root / "workspace"), "--no-alt-screen"], environment, root / "workspace")
        terminals.append(terminal)
        wait_until(lambda: b"probe" in terminal.output or b"context left" in terminal.output, terminal)
        os.write(terminal.master, b"LONG_LINUX_CODEX")
        time.sleep(0.3)
        os.write(terminal.master, b"\r")
        while True:
            event = client.receive()
            client.events.append(event)
            if event.get("method") == "item/agentMessage/delta" and "STERM_CODEX_A" in event["params"]["delta"]:
                assert event["params"]["threadId"] == thread
                break
        assert not any(event.get("method") == "turn/completed" for event in client.events)
        urllib.request.urlopen(endpoint + "/hold/release").close()
        while True:
            event = client.receive()
            client.events.append(event)
            if event.get("method") == "turn/completed":
                assert event["params"]["threadId"] == thread
                break
        assert "STERM_CODEX_B" in json.dumps(client.events)
        client.stream.close()
        print("PASS Linux Codex 0.173.0：原生交互终端与第二客户端同 threadId、结束前正文与原生完成事件。", flush=True)
    finally:
        if sys.exc_info()[0]:
            for terminal in terminals:
                print(bytes(terminal.output[-4000:]).decode(errors="replace"), file=sys.stderr)
        for terminal in terminals:
            terminal.close()
        if backend:
            backend.terminate()
            backend.wait(timeout=10)
        mock.terminate()
        mock.wait(timeout=10)
        if server:
            server.shutdown()
            server.server_close()
        shutil.rmtree(root)
        assert not root.exists()


if __name__ == "__main__":
    main()
