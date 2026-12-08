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
import importlib.util


REPO = Path(__file__).resolve().parent.parent


def main():
    source = REPO / "integrations/linux-agent.py"
    with tempfile.TemporaryDirectory(prefix="linux-transport-", dir=REPO / ".tmp") as directory:
        root = Path(directory)
        specification = importlib.util.spec_from_file_location("sterm_linux_agent", source)
        module = importlib.util.module_from_spec(specification)
        specification.loader.exec_module(module)
        owner = subprocess.Popen([sys.executable,"-B","-c","import time;time.sleep(60)"],start_new_session=True)
        try:
            transport = module.AgentTransport({})
            identity = transport.process_identity(owner.pid)
            transport.stop_group(owner.pid,"stale-identity")
            assert owner.poll() is None
            transport.stop_group(owner.pid,identity)
            owner.wait(timeout=5)
            assert owner.returncode is not None
        finally:
            if owner.poll() is None:
                owner.kill()
                owner.wait()
        process = subprocess.Popen([sys.executable, "-B", str(source)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)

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
            send({"source": source.read_text(encoding="utf-8"), "directory": str(root), "cwd": str(root), "environment": None})
            ready = receive()
            assert ready["type"] == "ready" and ready["protocolVersion"] == 1
            assert Path(ready["shell"][2]).is_file()
            assert ready["cwd"] == str(root)
            response = []

            def launch():
                request = urllib.request.Request(ready["address"] + "/launch", b"{}", {"authorization": "Bearer " + ready["token"], "content-type": "application/json"})
                with urllib.request.urlopen(request, timeout=10) as received:
                    response.append(json.load(received))

            client = threading.Thread(target=launch)
            client.start()
            request = receive()
            assert request["path"] == "/launch"
            send({"type": "response", "id": request["id"], "body": {"passthrough": True, "program": "/usr/bin/true"}})
            client.join(timeout=10)
            assert response == [{"passthrough": True, "program": "/usr/bin/true", "env": {}}]
            invalid = urllib.request.Request(ready["address"] + "/launch", b"{}", {"authorization": "Bearer wrong"})
            try:
                urllib.request.urlopen(invalid, timeout=5)
                raise AssertionError("错误凭据被接受")
            except urllib.error.HTTPError as error:
                assert error.code == 401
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
            send({"type": "shutdown"})
            process.wait(timeout=10)
            assert process.returncode == 0, process.stderr.read().decode()
            assert list(root.iterdir()) == []
            print("PASS Linux 管道：空环境配置、认证、HTTP 回传、双向字节流、实例回收和资源清理。")
        finally:
            if process.poll() is None:
                process.stdin.close()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


if __name__ == "__main__":
    main()
