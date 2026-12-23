"""Verify the actual AGY API-key TUI and sTerm web API in the isolated test app."""
import http.cookiejar
import json
import os
import pathlib
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

ROOT = pathlib.Path(sys.argv[1]).resolve()
WORKSPACE = pathlib.Path(__file__).resolve().parent.parent
CLI = pathlib.Path(sys.argv[2]).resolve()
ENDPOINT = sys.argv[3]
WSL = sys.argv[sys.argv.index("--wsl-only")+1:sys.argv.index("--wsl-only")+4] if "--wsl-only" in sys.argv else None
MODEL_ROOT = ROOT/"wsl" if WSL else ROOT
assert ROOT.parent == WORKSPACE / ".tmp" and ROOT.name.startswith("agent-mode-")
DRIVER = WORKSPACE / "scripts/agent-mode-drive.py"
EVENT_COUNTS = {}
OSC = re.compile(r"\x1b\]7501;([^\x1b\x07]*)(?:\x07|\x1b\\)")
CLI_VERSION=re.search(r"\b\d+\.\d+\.\d+\b",subprocess.check_output([str(CLI),"--version"],text=True,encoding="utf8")).group()


def drive(command):
    result = subprocess.run([sys.executable, "-X", "utf8", str(DRIVER), str(ROOT), json.dumps(command)],
                            capture_output=True, text=True, encoding="utf8", timeout=50)
    if result.returncode:
        raise RuntimeError(result.stdout + result.stderr)
    return json.loads(result.stdout)["result"]


def wait(check, timeout=25):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(.15)
    raise AssertionError("Antigravity condition timed out")


def raw(tab):
    path = ROOT / "appdata" / f"probe-terminal-{tab}.ansi"
    return path.read_text(encoding="utf8", errors="replace") if path.exists() else ""


def write(tab, data):
    return drive({"action":"write", "tab":tab, "data":data})


def row(tab):
    return next((entry for entry in drive({"action":"list"})["sessions"] if entry["tabId"] == tab and entry["state"] != "exited"), None)


def snapshot(tab):
    entry = row(tab)
    return drive({"action":"snapshot", "runtimeId":entry["runtimeId"]}) if entry else {}


def sync_events(tab):
    frames = OSC.findall(raw(tab))
    for frame in frames[EVENT_COUNTS.get(tab,0):]:
        fields = dict(field.split("=",1) for field in frame.split(":") if "=" in field)
        if fields.get("app") != "antigravity" or "id" in fields:
            continue
        event = {"idle":"ready","working":"prompt","done":"complete","blocked":"blocked","error":"error","clear":"end"}.get(fields.get("state"))
        if event:
            drive({"action":"agent_event","tab":tab,"agent":"agy","event":event,"title":"sTerm AGY 飞书联调"})
    EVENT_COUNTS[tab] = len(frames)


def launch(tab, command="agy", new=True):
    if new:
        drive({"action":"shell","tab":tab,"cwd":str(ROOT/"workspace")})
        wait(lambda:"\x1b]133;A" in raw(tab))
        if WSL:
            distribution,workspace,_=WSL
            write(tab,"wsl -d '"+distribution.replace("'","''")+"' --cd '"+workspace.replace("'","''")+"'\r")
            wait(lambda:"STERM_AGY_WSL_READY> " in raw(tab),35)
        else:
            configure_windows_shell(tab)
    offset = len(raw(tab))
    write(tab,command+"\r")
    wait(lambda:"state=idle:app=antigravity" in raw(tab)[offset:] or "Do you trust the contents" in raw(tab)[offset:])
    if "state=idle:app=antigravity" not in raw(tab)[offset:]:
        write(tab,"\r")
        wait(lambda:"state=idle:app=antigravity" in raw(tab)[offset:])
    sync_events(tab)


def configure_windows_shell(tab):
    # portable-pty 会合并用户注册表环境，这里再次隔离当前测试 Shell 的认证和代理。
    profile = ROOT / "agy-profile"
    values = {"PATH": str(CLI.parent)+";"+os.environ["PATH"], "USERPROFILE":str(profile),
              "HOMEDRIVE":profile.drive,"HOMEPATH":str(profile)[len(profile.drive):],
              "APPDATA":str(ROOT/"appdata"),"LOCALAPPDATA":str(ROOT/"localappdata"),
              "TEMP":str(ROOT/"temp"),"TMP":str(ROOT/"temp"),"TMPDIR":str(ROOT/"temp"),
              "GEMINI_API_KEY":"isolated-test-placeholder","GOOGLE_GEMINI_BASE_URL":ENDPOINT,
              "HTTP_PROXY":ENDPOINT,"HTTPS_PROXY":ENDPOINT,"ALL_PROXY":ENDPOINT,
              "NO_PROXY":"127.0.0.1,localhost","AGY_CLI_DISABLE_AUTO_UPDATE":"true","AGY_CLI_OSC7501":"on"}
    setup = ROOT / "agy-shell-env.ps1"
    commands = ["Get-ChildItem Env: | Where-Object { $_.Name -notlike 'STERM_*' -and $_.Name -match 'API_KEY|TOKEN|SECRET|PASSWORD|AUTH|PROXY|CODEX|CLAUDE|ANTHROPIC|GOOGLE_APPLICATION_CREDENTIALS|GEMINI|AGY_' } | ForEach-Object { [Environment]::SetEnvironmentVariable($_.Name,$null,'Process') }"]
    commands.extend("$env:"+key+"='"+value.replace("'","''")+"'" for key,value in values.items())
    commands.append("Write-Host ('STERM_AGY_ENV_'+'READY')")
    setup.write_text("\n".join(commands),encoding="utf-8-sig")
    write(tab,". '"+str(setup)+"'\r")
    wait(lambda:"STERM_AGY_ENV_READY" in raw(tab))


def ready(tab,text=None):
    def current():
        value = snapshot(tab)
        if value.get("state") not in ("idle","failed","interrupted"):
            return None
        return value if text is None or any(item["text"]==text for item in value["items"]) else None
    value = wait(current)
    wait(lambda:any("state=done" in frame or "state=idle" in frame or "state=error" in frame for frame in OSC.findall(raw(tab))[-2:]))
    sync_events(tab)
    return value


def verify_feishu(relay_port):
    port = relay_port or urllib.parse.urlsplit(ENDPOINT).port
    origin = f"http://127.0.0.1:{port}"
    client = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def events():
        with client.open(origin+"/feishu-probe", timeout=10) as response:
            return json.load(response)["events"]

    def run_turn(tab, prompt, structured):
        offset = len(raw(tab))
        write(tab, prompt+"\r")

        def completed():
            sync_events(tab)
            if "state=done:app=antigravity" not in raw(tab)[offset:]:
                return False
            if not structured:
                return row(tab) is None
            current = snapshot(tab)
            return current.get("state")=="idle" and any(item["text"]==prompt for item in current["items"])

        wait(completed)

    def messages(entries):
        return [event for event in entries if event["path"].startswith("/open-apis/im/v1/messages") and event["code"]==0]

    def verify_delivery(start, tab, progress):
        def finished():
            entries=events()[start:]
            sent=messages(entries)
            if not sent:
                return False
            if progress is False:
                return "Antigravity 已完成" in sent[0]["body"]["content"]
            card=json.loads(sent[0]["body"]["content"])
            if card.get("type")!="card":
                if progress is None:
                    return "Antigravity 已完成" in sent[0]["body"]["content"]
                raise AssertionError("Expected streaming card, got "+str(card))
            card_id=card["data"]["card_id"]
            return any(event["path"].endswith(f"/{card_id}/settings") and event["code"]==0
                       and json.loads(event["body"]["settings"])["config"]["summary"]["content"]=="已完成"
                       for event in entries)

        try:
            wait(finished,35)
        except AssertionError:
            current=snapshot(tab)
            print("INFO AGY notification state",json.dumps({"state":current.get("state"),"turnId":current.get("turnId"),"turns":current.get("turns"),
                  "osc":[frame for frame in OSC.findall(raw(tab)) if "app=antigravity" in frame][-12:],"requests":events()[start:]},ensure_ascii=False),flush=True)
            raise
        # 重复的 done/idle 事件不得再发送完成卡片。
        sync_events(tab)
        time.sleep(.6)
        entries=events()[start:]
        sent=messages(entries)
        assert len(sent)==1,entries
        if json.loads(sent[0]["body"]["content"]).get("type")=="card":
            assert any("STERM_AGY_REPLY" in json.dumps(event["body"],ensure_ascii=False) for event in entries if event["code"]==0),entries
        return sent[0]["data"]["message_id"]

    drive({"action":"feishu","port":port})
    launch(940)
    start=len(events())
    run_turn(940,"STERM_AGY_FEISHU_FAST",True)
    message=verify_delivery(start,940,None)
    print("PASS Feishu first AGY turn completion",message,flush=True)
    start=len(events())
    run_turn(940,"STERM_AGY_FEISHU_SLOW",True)
    message=verify_delivery(start,940,True)
    print("PASS Feishu subsequent AGY turn and thread delivery",message,flush=True)

    if not relay_port:
        with client.open(origin+"/feishu-probe/fail-create",timeout=10) as response:
            response.read()
        start=len(events())
        run_turn(940,"STERM_AGY_FEISHU_FALLBACK",True)
        verify_delivery(start,940,False)
        print("PASS Feishu AGY completion fallback when streaming card creation fails",flush=True)

    drive({"action":"feishu","port":port,"progress":False})
    launch(941,"agy --no-server")
    start=len(events())
    run_turn(941,"STERM_AGY_FEISHU_NATIVE",False)
    message=verify_delivery(start,941,False)
    print("PASS Feishu native AGY completion with structured mode disabled",message,flush=True)


if "--feishu-only" in sys.argv:
    verify_feishu(int(sys.argv[sys.argv.index("--feishu-only")+1]))
    sys.exit(0)


remote = drive({"action":"remote"})
ORIGIN = f"http://127.0.0.1:{remote['port']}"
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}),urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))


def http(path, body=None):
    request = urllib.request.Request(ORIGIN+path,data=None if body is None else json.dumps(body).encode(),
                                     headers={"Content-Type":"application/json","Origin":ORIGIN})
    with opener.open(request,timeout=10) as result:
        return json.load(result)


def web_command(current,action):
    identifier = uuid.uuid4().hex
    runtime = current["runtimeId"]
    http("/api/agents/command",{"id":identifier,"runtimeId":runtime,"generation":current["generation"],"sessionId":current["sessionId"],**action})
    receipt = wait(lambda:value if (value:=http(f"/api/agents/{runtime}/commands/{identifier}")).get("status") in ("accepted","rejected") else None)
    assert receipt["status"] == "accepted", receipt


launch(940)
write(940,"STERM_AGY_LOCAL\r")
first = ready(940,"STERM_AGY_LOCAL")
assert any(item["kind"]=="assistant" and "STERM_AGY_REPLY" in item["text"] for item in first["items"])
assert first["historyAvailable"] and first["capabilities"]["send"] and first["model"]
drive({"action":"share","runtimeId":first["runtimeId"],"shared":True,"control":True})
pair_url=drive({"action":"pair","origin":ORIGIN})["url"]
http("/api/pair",{"token":urllib.parse.parse_qs(urllib.parse.urlsplit(pair_url).fragment)["pair"][0]})

multiline="STERM_AGY_WEB_FIRST\n\nSTERM_AGY_WEB_SECOND"
web_command(first,{"action":"sendText","text":multiline})
current=ready(940,multiline)
requests=json.loads((MODEL_ROOT/"mock-requests.json").read_text(encoding="utf8"))
assert any(multiline in part.get("text", "") for request in requests for content in request.get("contents",[]) for part in content.get("parts",[]))
print("PASS actual AGY conversation and web multiline input",flush=True)

if current["capabilities"]["approvals"]:
    write(940,"STERM_AGY_PERMISSION\r")
    pending=wait(lambda:value if (value:=snapshot(940)).get("interactions") else None)
    approval=next(item for item in pending["interactions"] if item["kind"]=="approval")
    web_command(pending,{"action":"respondInteraction","requestId":approval["id"],"response":{"decision":"deny"}})
    ready(940,"STERM_AGY_PERMISSION")
    assert not (MODEL_ROOT/"workspace/agy-permission.txt").exists()
    write(940,"STERM_AGY_PERMISSION_ALLOW\r")
    pending=wait(lambda:value if (value:=snapshot(940)).get("interactions") else None)
    approval=next(item for item in pending["interactions"] if item["kind"]=="approval")
    web_command(pending,{"action":"respondInteraction","requestId":approval["id"],"response":{"decision":"accept"}})
    ready(940,"STERM_AGY_PERMISSION_ALLOW")
    assert (MODEL_ROOT/"workspace/agy-permission-allowed.txt").read_text(encoding="utf8")=="isolated fixture"
    write(940,"STERM_AGY_QUESTION\r")
    pending=wait(lambda:value if (value:=snapshot(940)).get("interactions") else None)
    question=next(item for item in pending["interactions"] if item["kind"]=="question")
    web_command(pending,{"action":"respondInteraction","requestId":question["id"],"response":{"answers":{"0":["Blue"]}}})
    current=ready(940,"STERM_AGY_QUESTION")
    print("PASS AGY native permission and question responses",flush=True)
else:
    assert WSL, "Expected Windows native RPC capabilities"
    offset=len(raw(940))
    write(940,"STERM_AGY_PERMISSION\r")
    wait(lambda:"deny creation" in raw(940)[offset:].lower())
    sync_events(940)
    pending=wait(lambda:value if (value:=snapshot(940)).get("state")=="waiting" else None)
    assert not pending["interactions"]
    try:
        http("/api/agents/command",{"id":uuid.uuid4().hex,"runtimeId":pending["runtimeId"],"generation":pending["generation"],
            "sessionId":pending["sessionId"],"action":"sendText","text":"STERM_AGY_BLOCKED_INPUT"})
        raise AssertionError("WSL AGY accepted text while a native permission was pending")
    except urllib.error.HTTPError as error:
        assert error.code==409
    write(940,"\x1b[B\r")
    ready(940,"STERM_AGY_PERMISSION")
    assert not (MODEL_ROOT/"workspace/agy-permission.txt").exists()
    offset=len(raw(940))
    write(940,"STERM_AGY_QUESTION\r")
    wait(lambda:"Choose color" in raw(940)[offset:] and "Blue" in raw(940)[offset:])
    write(940,"\r")
    current=ready(940,"STERM_AGY_QUESTION")
    print("PASS WSL AGY native approval/question and capability gating",flush=True)

drive({"action":"share","runtimeId":current["runtimeId"],"shared":True,"control":False})
try:
    http("/api/agents/command",{"id":uuid.uuid4().hex,"runtimeId":current["runtimeId"],"generation":current["generation"],
        "sessionId":current["sessionId"],"action":"sendText","text":"STERM_AGY_DENIED"})
    raise AssertionError("read-only AGY share accepted input")
except urllib.error.HTTPError as error:
    assert error.code==409
drive({"action":"share","runtimeId":current["runtimeId"],"shared":True,"control":True})

page_query=urllib.parse.urlencode({"generation":current["generation"],"sessionId":current["sessionId"],"before":current["items"][-1]["id"],"limit":2})
page=http(f"/api/agents/{current['runtimeId']}/history?{page_query}",{})
assert page["items"] and page["nextCursor"]
web_command(current,{"action":"sendText","text":"STERM_AGY_STOP_HOLD"})
running=wait(lambda:value if (value:=snapshot(940)).get("state")=="running" and value.get("turnId") else None)
sync_events(940)
web_command(running,{"action":"stopTurn","turnId":running["turnId"]})
stopped=ready(940,None if running["capabilities"]["approvals"] else "STERM_AGY_STOP_HOLD")
assert stopped["state"] in ("idle","interrupted")
if not stopped["capabilities"]["approvals"]:
    assert stopped["state"]=="interrupted"
    assert not any(item["kind"]=="assistant" and item["turnId"]==stopped["turnId"] for item in stopped["items"])
print("PASS bounded native history page and cancellation",flush=True)

launch(941,"agy --no-server")
write(941,"STERM_AGY_OTHER\r")
other=ready(941,"STERM_AGY_OTHER")
assert other["sessionId"]!=first["sessionId"] and other["runtimeId"]!=first["runtimeId"]
assert all(item["text"]!="STERM_AGY_OTHER" for item in snapshot(940)["items"])
offset=len(raw(940))
write(940,"\x03");time.sleep(.25);write(940,"\x03")
wait(lambda:any(entry["runtimeId"]==first["runtimeId"] and entry["state"]=="exited" for entry in drive({"action":"list"})["sessions"]))
wait(lambda:"\x1b]133;A" in raw(940)[offset:])
assert row(941)
offset=len(raw(940));write(940,"agy --version\r")
wait(lambda:CLI_VERSION in raw(940)[offset:] and "\x1b]133;A" in raw(940)[offset:])
assert row(940) is None
launch(940,"agy -r "+first["sessionId"],new=False)
restored=wait(lambda:value if (value:=snapshot(940)).get("sessionId")==first["sessionId"] else None)
assert restored["runtimeId"]!=first["runtimeId"]
assert any(item["text"]=="STERM_AGY_LOCAL" for item in restored["items"])
drive({"action":"share","runtimeId":restored["runtimeId"],"shared":True,"control":True})
write(940,"/clear\r")
def switched():
    current=row(940)
    return current is None or current["sessionId"]!=restored["sessionId"] or current["state"]=="connecting"

wait(switched)
try:
    http("/api/agents/command",{"id":uuid.uuid4().hex,"runtimeId":restored["runtimeId"],"generation":restored["generation"],
        "sessionId":restored["sessionId"],"action":"sendText","text":"STERM_AGY_STALE"})
    raise AssertionError("old native session accepted a command after /clear")
except urllib.error.HTTPError as error:
    assert error.code==409
write(940,"STERM_AGY_AFTER_CLEAR\r")
new=ready(940,"STERM_AGY_AFTER_CLEAR")
assert new["sessionId"]!=first["sessionId"] and row(941)
print("PASS same-directory isolation, Ctrl+C exit, resume and session replacement",flush=True)

if WSL:
    assert new["cwd"]==WSL[1] and new["capabilities"]["end"]
    drive({"action":"share","runtimeId":new["runtimeId"],"shared":True,"control":True})
    offset=len(raw(940))
    http(f"/api/agents/{new['runtimeId']}/end",{"generation":new["generation"],"sessionId":new["sessionId"]})
    wait(lambda:row(940) is None and "\x1b]133;A" in raw(940)[offset:])
    assert row(941)
    launch(940,"agy",new=False)
    write(940,"STERM_AGY_WSL_RESTART\r")
    ready(940,"STERM_AGY_WSL_RESTART")
    drive({"action":"close","tab":940})
    assert row(941)
    offset=len(raw(941));write(941,"/exit\r")
    wait(lambda:row(941) is None and "\x1b]133;A" in raw(941)[offset:])
    offset=len(raw(941));write(941,'saved_path="$PATH"; PATH=/usr/bin:/bin; agy --version; PATH="$saved_path"\r')
    wait(lambda:"未找到 Linux 原生 agy" in raw(941)[offset:] and "\x1b]133;A" in raw(941)[offset:])
    assert row(941) is None
    drive({"action":"remote_stop"})
    launch(941,"agy --no-server",new=False)
    offset=len(raw(941));write(941,"STERM_AGY_NATIVE_ONLY\r")
    wait(lambda:"state=done:app=antigravity" in raw(941)[offset:])
    assert row(941) is None
    offset=len(raw(941));write(941,"/exit\r")
    wait(lambda:"\x1b]133;A" in raw(941)[offset:])
    print("PASS WSL AGY web end, tab close, reuse and native fallback",flush=True)
    sys.exit(0)

def saved_history():
    rows=drive({"action":"agent_sessions","cwd":str(ROOT/"workspace")})
    return rows if any(entry["agent"]=="agy" and entry["session_id"]==first["sessionId"] for entry in rows) else None

wait(saved_history)
assert any(entry["agent"]=="agy" and pathlib.Path(entry["path"]).resolve()==ROOT/"workspace" for entry in drive({"action":"agent_imports"}))
print("PASS native AGY workspace history and import metadata",flush=True)

drive({"action":"shell","tab":942,"shell":"cmd","cwd":str(ROOT/"workspace")})
wait(lambda:"\x1b]133;A" in raw(942))
profile=ROOT/"agy-profile"
variables={"USERPROFILE":str(profile),"HOMEDRIVE":profile.drive,"HOMEPATH":str(profile)[len(profile.drive):],"APPDATA":str(ROOT/"appdata"),"LOCALAPPDATA":str(ROOT/"localappdata"),
           "TEMP":str(ROOT/"temp"),"TMP":str(ROOT/"temp"),"GEMINI_API_KEY":"isolated-test-placeholder",
           "GOOGLE_GEMINI_BASE_URL":ENDPOINT,"HTTP_PROXY":ENDPOINT,"HTTPS_PROXY":ENDPOINT,"ALL_PROXY":ENDPOINT,
           "NO_PROXY":"127.0.0.1,localhost","AGY_CLI_DISABLE_AUTO_UPDATE":"true","AGY_CLI_OSC7501":"on"}
cmd_env=ROOT/"agy-shell-env.cmd"
cmd_env.write_text("@echo off\r\nchcp 65001 >nul\r\n"+"\r\n".join(f'set "{key}={value}"' for key,value in variables.items())+
                   f'\r\nset "PATH=%PATH%;{CLI.parent}"\r\necho STERM_AGY_CMD_READY\r\n',encoding="utf8")
write(942,f'call "{cmd_env}"\r');wait(lambda:"STERM_AGY_CMD_READY" in raw(942))
offset=len(raw(942));write(942,"agy\r")
wait(lambda:"state=idle:app=antigravity" in raw(942)[offset:])
write(942,"STERM_AGY_CMD_INPUT\r")
cmd_session=ready(942,"STERM_AGY_CMD_INPUT")
write(942,"/exit\r")
wait(lambda:any(entry["runtimeId"]==cmd_session["runtimeId"] and entry["state"]=="exited" for entry in drive({"action":"list"})["sessions"]))
assert row(941)
print("PASS CMD wrapper and native exit",flush=True)

drive({"action":"remote_stop"})
offset=len(raw(942));write(942,"agy --no-server\r")
wait(lambda:"state=idle:app=antigravity" in raw(942)[offset:])
assert row(942) is None and row(941)
offset=len(raw(942));write(942,"STERM_AGY_NATIVE_ONLY\r")
wait(lambda:"state=done:app=antigravity" in raw(942)[offset:])
assert row(942) is None
offset=len(raw(942));write(942,"/exit\r")
wait(lambda:"\x1b]133;A" in raw(942)[offset:])
print("PASS remote-off Antigravity stays native and retains OSC status reporting",flush=True)
