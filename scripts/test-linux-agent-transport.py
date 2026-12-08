import base64
import json
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import urllib.error
import urllib.request
import uuid
import os
import platform
import time


REPO = Path(__file__).resolve().parent.parent


def main():
    architecture = "aarch64" if platform.machine() in ("aarch64", "arm64") else "x86_64"
    source = REPO / "src-tauri/resources/linux-agent" / ("sterm-linux-agent-" + architecture + "-unknown-linux-musl")
    source.chmod(0o755)
    (REPO / ".tmp").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="linux-transport-", dir=REPO / ".tmp") as directory:
        root = Path(directory)
        process = subprocess.Popen([str(source)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        wrapper = None

        def send(value):
            process.stdin.write((json.dumps(value) + "\n").encode())
            process.stdin.flush()

        def receive():
            line = process.stdout.readline()
            assert line, process.stderr.read().decode()
            return json.loads(line)

        sequence = 0

        def call(method, params):
            nonlocal sequence
            sequence += 1
            send({"id": sequence, "method": method, "params": params})
            while True:
                value = receive()
                if value.get("id") == sequence:
                    assert "error" not in value, value
                    return value["result"]

        try:
            send({"directory": str(root), "cwd": str(root), "environment": None})
            ready = receive()
            assert ready["type"] == "ready" and ready["protocolVersion"] == 2
            assert Path(ready["shell"][2]).is_file()
            assert ready["cwd"] == str(root)
            response = []

            def launch():
                request = urllib.request.Request(ready["address"] + "/bridge/probe/poll", b"{}", {"authorization": "Bearer " + ready["token"], "content-type": "application/json"})
                with urllib.request.urlopen(request, timeout=10) as received:
                    response.append(json.load(received))

            client = threading.Thread(target=launch)
            client.start()
            request = receive()
            assert request["path"] == "/bridge/probe/poll"
            send({"type": "response", "id": request["id"], "body": {"passthrough": True, "program": "/usr/bin/true"}})
            client.join(timeout=10)
            assert response == [{"passthrough": True, "program": "/usr/bin/true"}]
            invalid = urllib.request.Request(ready["address"] + "/launch", b"{}", {"authorization": "Bearer wrong"})
            try:
                urllib.request.urlopen(invalid, timeout=5)
                raise AssertionError("错误凭据被接受")
            except urllib.error.HTTPError as error:
                assert error.code == 401
            bin_directory = root / "nvm bin"
            bin_directory.mkdir()
            cli = bin_directory / "codex"
            cli.write_text('#!/bin/sh\n[ "$STERM_PROBE_ENV" = "terminal only" ] || exit 7\nprintf "codex-cli 0.174.0\\n"\n', encoding="utf-8")
            cli.chmod(0o755)
            environment = {**os.environ, "PATH": str(bin_directory), "STERM_PROBE_ENV": "terminal only",
                "STERM_LINUX_BRIDGE": ready["address"], "STERM_LINUX_TOKEN": ready["token"]}
            wrapper = subprocess.Popen([str(Path(ready["shell"][2]).parent / "agent"), "--agent", "codex"], cwd=root,
                env=environment, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
            request = receive()
            assert request["path"] == "/launch"
            assert "environment" not in request["body"] and "program" not in request["body"]
            inspected = call("inspect", {"agent": "codex", "cwd": str(root), "context": request["body"]["context"]})
            assert inspected["program"] == str(cli)
            assert inspected["version"] == "codex-cli 0.174.0"
            send({"type": "response", "id": request["id"], "body": {"passthrough": True, "program": str(cli)}})
            stdout, stderr = wrapper.communicate(timeout=10)
            assert wrapper.returncode == 0 and b"codex-cli 0.174.0" in stdout, stderr
            cli.unlink()
            bin_directory.rmdir()
            identity = str(uuid.uuid4())
            listener = call("listen", {"listener": identity})
            stream = socket.create_connection(("127.0.0.1", listener["port"]), timeout=5)
            accepted = receive()
            assert accepted["type"] == "accept" and accepted["listener"] == identity
            stream.sendall("远端正文".encode())
            value = receive()
            assert value["type"] == "data" and base64.b64decode(value["data"]).decode() == "远端正文"
            send({"type": "data", "channel": accepted["channel"], "data": base64.b64encode(b"local reply").decode()})
            assert stream.recv(100) == b"local reply"
            stream.close()
            call("retire", {"runtimeId": identity})
            try:
                socket.create_connection(("127.0.0.1", listener["port"]), timeout=1)
                raise AssertionError("已结束实例仍接受连接")
            except OSError:
                pass
            bin_directory.mkdir()
            cli.write_text('#!/bin/sh\nif [ "$1" = "--version" ]; then printf "codex-cli 0.174.0\\n"; exit; fi\nprintf "%s" "$$" > started.pid\n/bin/sleep 60 &\nprintf "%s" "$!" > child.pid\nwait\n', encoding="utf-8")
            cli.chmod(0o755)
            wrapper = subprocess.Popen([str(Path(ready["shell"][2]).parent / "agent"), "--agent", "codex"], cwd=root,
                env=environment, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
            request = receive()
            assert request["path"] == "/launch"
            runtime = str(uuid.uuid4())
            send({"type": "response", "id": request["id"], "body": {"runtimeId": runtime, "program": str(cli), "args": [], "env": {}, "cwd": str(root)}})
            started = receive()
            assert started["path"] == "/started" and started["body"] == {"runtimeId": runtime}
            send({"type": "response", "id": started["id"], "body": {"ok": True}})
            deadline = time.monotonic() + 5
            while not (root / "child.pid").is_file():
                assert wrapper.poll() is None, wrapper.stderr.read().decode()
                assert time.monotonic() < deadline
                time.sleep(0.05)
            owned = [wrapper.pid, int((root / "started.pid").read_text()), int((root / "child.pid").read_text())]
            time.sleep(0.2)
            assert call("end", {"runtimeId": runtime}) == {"ok": True}
            wrapper.wait(timeout=5)
            for pid in owned:
                status = Path("/proc", str(pid), "stat")
                assert not status.exists() or status.read_text().rsplit(")", 1)[1].split()[0] == "Z", ("残留测试进程", pid)
            assert process.poll() is None, "结束 Agent 不能关闭辅助通道"
            call("retire", {"runtimeId": runtime})
            for file in (root / "started.pid", root / "child.pid"):
                file.unlink()
            wrapper = subprocess.Popen([str(Path(ready["shell"][2]).parent / "agent"), "--agent", "codex"], cwd=root,
                env=environment, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
            request = receive()
            assert request["path"] == "/launch"
            runtime = str(uuid.uuid4())
            send({"type": "response", "id": request["id"], "body": {"runtimeId":runtime,"program":str(cli),"args":[],"env":{},"cwd":str(root)}})
            started = receive()
            assert started["path"] == "/started"
            send({"type":"response","id":started["id"],"body":{"ok":True}})
            deadline = time.monotonic() + 5
            while not (root / "child.pid").is_file():
                assert wrapper.poll() is None and time.monotonic() < deadline
                time.sleep(0.05)
            owned = [wrapper.pid,int((root / "started.pid").read_text()),int((root / "child.pid").read_text())]
            send({"type": "shutdown"})
            process.wait(timeout=10)
            assert process.returncode == 0, process.stderr.read().decode()
            wrapper.wait(timeout=5)
            for pid in owned:
                status = Path("/proc",str(pid),"stat")
                assert not status.exists() or status.read_text().rsplit(")",1)[1].split()[0] == "Z", ("关闭通道残留测试进程",pid)
            for file in (root / "started.pid", root / "child.pid", cli):
                file.unlink()
            bin_directory.rmdir()
            assert list(root.iterdir()) == []
            print("PASS 原生 Linux 管道：无 Python 运行时、终端专属 PATH / 环境、环境不出 WSL、认证、HTTP、双向字节流和资源清理。")
        finally:
            if wrapper and wrapper.poll() is None:
                wrapper.kill()
                wrapper.wait()
            if process.poll() is None:
                process.stdin.close()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


if __name__ == "__main__":
    main()
