import base64
import hashlib
import http.server
import json
import os
from pathlib import Path
import queue
import secrets
import signal
import shlex
import shutil
import socket
import subprocess
import sys
import threading
import time


MAX_FRAME = 2 * 1024 * 1024


def agent_program(agent):
    if agent not in ("claude", "codex"):
        raise ValueError("不支持的 Agent")
    candidates = [Path.home() / ".local/bin" / agent]
    candidates.extend(Path(part) / agent for part in os.get_exec_path())
    for candidate in candidates:
        if candidate.is_file() and os.access(candidate, os.X_OK):
            resolved = candidate.resolve()
            if resolved.suffix.lower() not in (".exe", ".cmd", ".bat"):
                return str(candidate)
    raise ValueError("未找到 Linux 原生 " + agent)


def request_local(address, token, route, body):
    import urllib.request
    request = urllib.request.Request(address + route, json.dumps(body).encode(), {
        "content-type": "application/json", "authorization": "Bearer " + token,
    })
    with urllib.request.urlopen(request, timeout=50) as response:
        return json.load(response)


def run_agent(agent, arguments):
    address = os.environ["STERM_LINUX_BRIDGE"]
    token = os.environ["STERM_LINUX_TOKEN"]
    try:
        launch = request_local(address, token, "/launch", {
            "agent": agent, "args": arguments, "cwd": os.getcwd(),
        })
    except Exception:
        print("sTerm：Agent 正文接入不可用，继续使用原生 CLI。", file=sys.stderr)
        os.execv(agent_program(agent), [agent_program(agent), *arguments])
    if launch.get("message"):
        print("sTerm：" + launch["message"], file=sys.stderr)
    if launch.get("passthrough"):
        os.execv(launch["program"], [launch["program"], *arguments])
    environment = dict(os.environ)
    environment.update(launch.get("env", {}))
    process = None
    try:
        process = subprocess.Popen([launch["program"], *launch["args"]], cwd=launch["cwd"], env=environment)
        try:
            request_local(address, token, "/started", {"runtimeId": launch["runtimeId"], "pid": process.pid, "parent": os.getpid()})
        except Exception:
            process.terminate()
            process.wait()
            print("sTerm：无法确认 Linux Agent 的进程归属，本次启动已结束。", file=sys.stderr)
            return 1
        return process.wait()
    except KeyboardInterrupt:
        return process.wait() if process else 130
    finally:
        try:
            request_local(address, token, "/finish", {"runtimeId": launch["runtimeId"]})
        except Exception:
            pass


class AgentTransport:
    def __init__(self, config):
        self.config = config
        self.output_lock = threading.Lock()
        self.pending_lock = threading.Lock()
        self.pending = {}
        self.sockets = {}
        self.listeners = {}
        self.processes = []
        self.launches = {}
        self.groups = {}
        self.allowed_ports = set()
        self.stopped = threading.Event()
        self.directory = None
        self.http = None
        self.token = secrets.token_hex(32)

    def emit(self, value):
        if self.stopped.is_set():
            return
        encoded = (json.dumps(value, ensure_ascii=False, separators=(",", ":")) + "\n").encode()
        if len(encoded) > MAX_FRAME:
            raise ValueError("接入消息过大")
        with self.output_lock:
            sys.stdout.buffer.write(encoded)
            sys.stdout.buffer.flush()

    def relay(self, route, body, token):
        if route in ("/launch", "/started", "/finish") and not secrets.compare_digest(token, self.token):
            return 401, {"message": "接入凭据无效"}
        if route == "/started":
            runtime = body.get("runtimeId")
            parent = body.get("parent")
            process = body.get("pid")
            if runtime not in self.launches or not isinstance(parent, int) or not isinstance(process, int) or parent <= 1 or process <= 1:
                return 409, {"message": "Linux 启动记录无效"}
            try:
                status = dict(line.split(":", 1) for line in Path("/proc", str(process), "status").read_text().splitlines() if ":" in line)
                arguments = Path("/proc", str(parent), "cmdline").read_bytes().split(b"\0")
                expected = str(self.directory / "agent.py").encode()
                if int(status["PPid"].strip()) != parent or int(status["Uid"].split()[0]) != os.getuid() or expected not in arguments:
                    raise ValueError("进程身份不匹配")
                if os.getpgid(parent) != parent or os.getpgid(process) != parent or parent == os.getpgrp():
                    raise ValueError("Agent 不在独立终端进程组")
                self.groups[runtime] = (parent, self.process_identity(parent))
                return 200, {"ok": True}
            except (OSError, ValueError):
                return 409, {"message": "Linux Agent 进程归属未确认"}
        identity = secrets.token_hex(16)
        response = queue.Queue(1)
        with self.pending_lock:
            self.pending[identity] = response
        try:
            self.emit({"type": "request", "id": identity, "path": route, "token": token, "body": body})
            result = response.get(timeout=45)
            return result.get("status", 200), result.get("body", {})
        except queue.Empty:
            return 504, {"message": "sTerm 宿主连接超时"}
        finally:
            with self.pending_lock:
                self.pending.pop(identity, None)

    def start(self):
        overrides = self.config.get("environment") or {}
        if overrides:
            for key in list(os.environ):
                if any(part in key.upper() for part in ("API_KEY", "TOKEN", "SECRET", "PASSWORD", "AUTH", "PROXY", "CODEX", "CLAUDE", "ANTHROPIC")):
                    os.environ.pop(key, None)
            os.environ.update(overrides)
        directory = self.config.get("directory")
        base = Path(directory).expanduser() if directory else Path.home() / ".local/share/sterm/runtime"
        base.mkdir(parents=True, exist_ok=True)
        self.directory = base / secrets.token_hex(16)
        self.directory.mkdir(mode=0o700)
        script = self.directory / "agent.py"
        script.write_text(self.config["source"], encoding="utf-8")
        transport = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *arguments):
                pass

            def do_GET(self):
                self.handle_request()

            def do_POST(self):
                self.handle_request()

            def handle_request(self):
                try:
                    length = int(self.headers.get("content-length", "0"))
                    if length < 0 or length > MAX_FRAME:
                        raise ValueError("请求过大")
                    body = json.loads(self.rfile.read(length)) if length else {}
                    token = self.headers.get("authorization", "").removeprefix("Bearer ")
                    status, result = transport.relay(self.path, body, token)
                    if self.path == "/launch" and status == 200 and "program" in result:
                        result["env"] = {**(transport.config.get("environment") or {}), **result.get("env", {})}
                        if result.get("runtimeId"):
                            transport.launches[result["runtimeId"]] = result["program"]
                except (ValueError, UnicodeError):
                    status, result = 400, {"message": "无效接入请求"}
                raw = json.dumps(result, ensure_ascii=False).encode()
                self.send_response(status)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(raw)))
                self.end_headers()
                try:
                    self.wfile.write(raw)
                except (BrokenPipeError, ConnectionResetError):
                    pass

        self.http = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.http.daemon_threads = True
        threading.Thread(target=self.http.serve_forever, daemon=True).start()
        address = "http://127.0.0.1:" + str(self.http.server_port)
        startup = self.directory / "shell.bash"
        quote = shlex.quote
        cwd = self.config.get("cwd")
        if cwd:
            if len(cwd) > 2 and cwd[1:3] in (":\\", ":/"):
                cwd = subprocess.check_output(["wslpath", "-a", "-u", cwd], text=True).strip()
            os.chdir(Path(cwd).expanduser())
        initialization = "cd -- " + quote(os.getcwd()) + " || return\n"
        if not overrides:
            initialization += 'if [ -f "$HOME/.bashrc" ]; then . "$HOME/.bashrc"; fi\n'
        if overrides:
            initialization += "\n".join("export " + key + "=" + quote(value) for key, value in overrides.items()) + "\n"
        startup.write_text(
            initialization
            + "export STERM_LINUX_BRIDGE=" + quote(address) + "\n"
            + "export STERM_LINUX_TOKEN=" + quote(self.token) + "\n"
            + "unalias claude codex 2>/dev/null\n"
            + "function claude { " + quote(sys.executable) + " " + quote(str(script)) + ' --agent claude "$@"; }\n'
            + "function codex { " + quote(sys.executable) + " " + quote(str(script)) + ' --agent codex "$@"; }\n',
            encoding="utf-8",
        )
        startup.chmod(0o600)
        self.emit({"type": "ready", "protocolVersion": 1, "shell": ["bash", "--rcfile", str(startup), "-i"],
                   "cwd": os.getcwd(), "user": os.getuid(), "distribution": os.environ.get("WSL_DISTRO_NAME", ""), "address": address, "token": self.token})

    def track_socket(self, identity, stream):
        self.sockets[identity] = stream

        def receive():
            try:
                while not self.stopped.is_set():
                    data = stream.recv(32768)
                    if not data:
                        break
                    self.emit({"type": "data", "channel": identity, "data": base64.b64encode(data).decode()})
            except (OSError, ValueError):
                pass
            finally:
                self.close_socket(identity)
                self.emit({"type": "closed", "channel": identity})

        threading.Thread(target=receive, daemon=True).start()

    def close_socket(self, identity):
        stream = self.sockets.pop(identity, None)
        if stream:
            try:
                stream.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            stream.close()

    def close_listener(self, identity):
        listener = self.listeners.pop(identity, None)
        if listener:
            try:
                listener.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            listener.close()

    def process_identity(self, process):
        return Path("/proc", str(process), "stat").read_text().rsplit(")", 1)[1].split()[19]

    def stop_group(self, parent, identity):
        try:
            if self.process_identity(parent) != identity or os.getpgid(parent) != parent:
                return
            owned = []
            for candidate in Path("/proc").iterdir():
                if candidate.name.isdigit():
                    process = int(candidate.name)
                    try:
                        if os.getpgid(process) == parent:
                            owned.append((process, self.process_identity(process)))
                    except (ProcessLookupError, FileNotFoundError):
                        pass
            os.killpg(parent, signal.SIGTERM)
            time.sleep(0.1)
            for process, started in owned:
                try:
                    if self.process_identity(process) == started and os.getpgid(process) == parent:
                        os.kill(process, signal.SIGKILL)
                except (ProcessLookupError, FileNotFoundError):
                    pass
        except (ProcessLookupError, FileNotFoundError):
            pass

    def command(self, method, params):
        if method == "inspect":
            program = agent_program(params["agent"])
            result = subprocess.run([program, "--version"], capture_output=True, text=True, timeout=15)
            if result.returncode:
                raise ValueError("无法读取 Linux Agent 版本")
            cwd = Path(params["cwd"])
            if not cwd.is_absolute():
                cwd = Path(params.get("baseCwd", os.getcwd())) / cwd
            cwd = str(cwd.resolve(strict=True))
            if not Path(cwd).is_dir():
                raise ValueError("Linux 工作目录不存在")
            return {"program": program, "version": result.stdout.strip(), "cwd": cwd}
        if method == "claude":
            runtime = params["runtimeId"]
            if not runtime or any(character not in "0123456789abcdef-" for character in runtime):
                raise ValueError("无效运行实例")
            plugin = self.directory / runtime
            (plugin / ".claude-plugin").mkdir(parents=True)
            (plugin / "hooks").mkdir()
            (plugin / ".claude-plugin/plugin.json").write_text(json.dumps({"name": "sterm-agent", "version": "0.1.0"}), encoding="utf-8")
            (plugin / "hooks/hooks.json").write_text(json.dumps({"modules": ["./register.js"]}), encoding="utf-8")
            config = {"url": "http://127.0.0.1:" + str(self.http.server_port) + "/bridge/" + runtime,
                      "tokenEnv": "STERM_CLAUDE_REMOTE", "readOnly": True, "remoteHistory": True}
            (plugin / "hooks/register.js").write_text("const CONFIG = " + json.dumps(config) + ";\n" + params["mod"].replace("__STERM_TOKEN_ENV__", "STERM_CLAUDE_REMOTE"), encoding="utf-8")
            return {"plugin": str(plugin)}
        if method == "codex":
            listener = socket.socket()
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
            listener.close()
            digest = hashlib.sha256(params["token"].encode()).hexdigest()
            process = subprocess.Popen([params["program"], "app-server", "--listen", "ws://127.0.0.1:" + str(port),
                                        "--ws-auth", "capability-token", "--ws-token-sha256", digest],
                                       cwd=params["cwd"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                       stderr=subprocess.DEVNULL)
            self.processes.append(process)
            for attempt in range(100):
                if process.poll() is not None:
                    raise ValueError("Linux Codex app-server 已退出")
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        self.allowed_ports.add(port)
                        return {"port": port}
                except OSError:
                    time.sleep(0.05)
            raise ValueError("Linux Codex app-server 未就绪")
        if method == "listen":
            listener = socket.socket()
            listener.bind(("127.0.0.1", 0))
            listener.listen(8)
            identity = params["listener"]
            self.listeners[identity] = listener

            def accept():
                try:
                    while not self.stopped.is_set():
                        stream, peer = listener.accept()
                        channel = secrets.token_hex(16)
                        self.emit({"type": "accept", "listener": identity, "channel": channel})
                        self.track_socket(channel, stream)
                except OSError:
                    pass

            threading.Thread(target=accept, daemon=True).start()
            return {"port": listener.getsockname()[1]}
        if method == "retire":
            runtime = params["runtimeId"]
            if not runtime or any(character not in "0123456789abcdef-" for character in runtime):
                raise ValueError("无效运行实例")
            self.close_listener(runtime)
            self.groups.pop(runtime, None)
            self.launches.pop(runtime, None)
            plugin = self.directory / runtime
            if plugin.is_dir():
                shutil.rmtree(plugin)
            return {}
        raise ValueError("未知接入命令")

    def dispatch(self, message):
        kind = message.get("type")
        if kind == "response":
            with self.pending_lock:
                pending = self.pending.get(message["id"])
            if pending:
                try:
                    pending.put_nowait(message)
                except queue.Full:
                    pass
        elif kind == "open":
            port = int(message["port"])
            if port not in self.allowed_ports:
                raise ValueError("未授权的 Linux 端口")
            try:
                stream = socket.create_connection(("127.0.0.1", port), timeout=5)
                stream.settimeout(None)
                self.track_socket(message["channel"], stream)
            except OSError:
                self.emit({"type": "closed", "channel": message["channel"]})
        elif kind == "data":
            stream = self.sockets.get(message["channel"])
            if stream:
                try:
                    stream.sendall(base64.b64decode(message["data"], validate=True))
                except OSError:
                    self.close_socket(message["channel"])
                    self.emit({"type": "closed", "channel": message["channel"]})
        elif kind == "close":
            self.close_socket(message["channel"])
        elif kind == "shutdown":
            self.stopped.set()
        elif "method" in message:
            def reply():
                try:
                    result = self.command(message["method"], message.get("params", {}))
                    self.emit({"id": message["id"], "result": result})
                except Exception as error:
                    self.emit({"id": message["id"], "error": str(error)[:500]})
            threading.Thread(target=reply, daemon=True).start()

    def run(self):
        try:
            self.start()
            while not self.stopped.is_set():
                line = sys.stdin.buffer.readline(MAX_FRAME + 1)
                if not line:
                    break
                if len(line) > MAX_FRAME:
                    raise ValueError("接入消息过大")
                self.dispatch(json.loads(line))
        finally:
            self.stopped.set()
            for parent, identity in list(self.groups.values()):
                self.stop_group(parent, identity)
            if self.http:
                self.http.shutdown()
                self.http.server_close()
            for identity in list(self.listeners):
                self.close_listener(identity)
            for identity in list(self.sockets):
                self.close_socket(identity)
            for process in self.processes:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
            if self.directory:
                shutil.rmtree(self.directory)


if __name__ == "__main__":
    if len(sys.argv) >= 3 and sys.argv[1] == "--agent":
        sys.exit(run_agent(sys.argv[2], sys.argv[3:]))
    configuration = json.loads(sys.stdin.buffer.readline(MAX_FRAME + 1))
    AgentTransport(configuration).run()
