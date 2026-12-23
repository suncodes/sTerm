import ctypes,json,os,pathlib,subprocess,sys,time

ROOT=pathlib.Path(sys.argv[1]).resolve()
WORKSPACE=pathlib.Path(__file__).resolve().parent.parent
DRIVER=WORKSPACE/"scripts/agent-mode-drive.py"
assert ROOT.parent==WORKSPACE/".tmp" and ROOT.name.startswith("agent-mode-")

def drive(command):
 result=subprocess.run([sys.executable,"-X","utf8",str(DRIVER),str(ROOT),json.dumps(command)],capture_output=True,text=True,encoding="utf8",timeout=50)
 if result.returncode:raise RuntimeError(result.stdout+result.stderr)
 return json.loads(result.stdout)["result"]

def wait(fn,timeout=25):
 deadline=time.monotonic()+timeout;last=None
 while time.monotonic()<deadline:
  last=fn()
  if last:return last
  time.sleep(.2)
 raise AssertionError("condition timed out: "+str(last))

def children(pid,name="codex.exe"):
 command=f'Get-CimInstance Win32_Process -Filter "ParentProcessId = {pid} AND Name = \'{name}\'" | Select-Object ProcessId,CommandLine | ConvertTo-Json -Compress'
 result=subprocess.run(["pwsh","-NoProfile","-Command",command],capture_output=True,text=True,encoding="utf8",timeout=10,creationflags=subprocess.CREATE_NO_WINDOW)
 if result.returncode:raise RuntimeError(result.stderr)
 value=json.loads(result.stdout) if result.stdout.strip() else []
 return value if isinstance(value,list) else [value]

def argv(command):
 argc=ctypes.c_int();parse=ctypes.windll.shell32.CommandLineToArgvW
 parse.argtypes=[ctypes.c_wchar_p,ctypes.POINTER(ctypes.c_int)];parse.restype=ctypes.POINTER(ctypes.c_wchar_p)
 values=parse(command,ctypes.byref(argc))
 try:return [values[index] for index in range(argc.value)]
 finally:ctypes.windll.kernel32.LocalFree(values)

def send(tab,text):
 drive({"action":"write","tab":tab,"data":text});time.sleep(.15);drive({"action":"write","tab":tab,"data":"\r"})

def stop(tab,pid,name="codex.exe"):
 drive({"action":"write","tab":tab,"data":"\x03"});time.sleep(.4);drive({"action":"write","tab":tab,"data":"\x03"})
 wait(lambda:not children(pid,name),18)

def rows():return drive({"action":"list"})["sessions"]

def session(tab):return next((row for row in rows() if row["tabId"]==tab and row["state"]!="exited"),None)

def snapshot(tab):
 row=session(tab)
 return drive({"action":"snapshot","runtimeId":row["runtimeId"]}) if row else None

def screen(tab):
 path=ROOT/"appdata"/f"probe-terminal-{tab}.ansi"
 if not path.exists():return ""
 source='import headless from "@xterm/headless"; const { Terminal } = headless; import { readFileSync } from "node:fs"; const terminal=new Terminal({cols:130,rows:38,allowProposedApi:true});terminal.write(readFileSync(process.argv[1]),()=>{const buffer=terminal.buffer.active;console.log(Array.from({length:terminal.rows},(_,index)=>buffer.getLine(buffer.viewportY+index)?.translateToString(true)||"").join("\\n"));terminal.dispose();});'
 result=subprocess.run(["node","--input-type=module","-e",source,str(path)],cwd=WORKSPACE,capture_output=True,text=True,encoding="utf8",timeout=10)
 if result.returncode:raise RuntimeError(result.stderr)
 return result.stdout

def ready(tab):
 time.sleep(1)
 if "Trust this folder?" in screen(tab):
  drive({"action":"write","tab":tab,"data":"\r"})
  wait(lambda:"Trust this folder?" not in screen(tab))
 time.sleep(.5)

def launch(tab,pid,command="codex",attached=False):
 send(tab,command);child=wait(lambda:next(iter(children(pid)),None))
 args=argv(child["CommandLine"]);assert ("--remote" in args)==attached,args
 if attached:
  ready(tab)
  wait(lambda:snapshot(tab));wait(lambda:snapshot(tab)["sessionId"])
 else:
  assert session(tab) is None
  time.sleep(1.5)
 return child,args

def cwd(value):return os.path.normcase(str(pathlib.Path(value).resolve()))

project_a=ROOT/"workspace"/"Project A";project_b=ROOT/"workspace"/"Project B"
project_a.mkdir();project_b.mkdir();(project_b/"nested").mkdir()
with (ROOT/"codex/config.toml").open("a",encoding="utf8") as config:
 for path in (project_a,project_b):config.write('\n[projects."'+path.as_posix()+'"]\ntrust_level = "trusted"\n')
access=ROOT/"appdata/data/agent-access.json";access.parent.mkdir(parents=True,exist_ok=True)
access.write_text('{"enabled":true}',encoding="utf8")
first=drive({"action":"shell","tab":910,"cwd":str(project_a)})["pid"];time.sleep(1.8)
child,_=launch(910,first)
assert not rows()
drive({"action":"remote"});assert children(first)[0]["ProcessId"]==child["ProcessId"] and not rows()
print("PASS remote-off Codex stays native; enabling remote does not replace an already running native session",flush=True)
stop(910,first)
child_a,args_a=launch(910,first,attached=True)
assert cwd(args_a[args_a.index("-C")+1])==cwd(project_a) and cwd(snapshot(910)["cwd"])==cwd(project_a)
print("PASS an existing shell attaches its next Codex launch and passes the actual workspace as -C",flush=True)
ready(910);send(910,"/rename ACCESS_PROJECT_A");time.sleep(1);send(910,"LOCAL_ONE")
wait(lambda:"LOCAL_ONE" in json.dumps(snapshot(910)["items"]) and snapshot(910)["state"]=="idle")
drive({"action":"remote_stop"});assert children(first)[0]["ProcessId"]==child_a["ProcessId"] and snapshot(910)["state"]!="exited"
send(910,"ACCESS_CONTINUES_OFFLINE")
wait(lambda:"ACCESS_CONTINUES_OFFLINE" in json.dumps(snapshot(910)["items"]) and snapshot(910)["state"]=="idle")
print("PASS closing remote preserves the attached Codex process and it can complete another native turn",flush=True)
drive({"action":"remote"});access.write_text('{"enabled":false}',encoding="utf8")
second=drive({"action":"shell","tab":911,"cwd":str(project_b)})["pid"];time.sleep(1.8)
child_b,_=launch(911,second)
assert session(911) is None and children(first)[0]["ProcessId"]==child_a["ProcessId"]
access.write_text('{"enabled":true}',encoding="utf8")
assert children(second)[0]["ProcessId"]==child_b["ProcessId"] and session(911) is None
stop(911,second)
# 仅在本次隔离 Shell 内丢弃首次退出上报，验证宿主依靠进程退出通知完成清理。
send(911, "function global:Invoke-RestMethod { [CmdletBinding()] param([string]$Uri,[string]$Method,[hashtable]$Headers,[string]$ContentType,[string]$Body,[int]$TimeoutSec); "
          "if ($Uri.EndsWith('/finish') -and -not $global:STERM_TEST_FINISH_SKIPPED) { $global:STERM_TEST_FINISH_SKIPPED=$true; Write-Host ('STERM_TEST_'+'FINISH_SKIPPED'); return }; "
          "Microsoft.PowerShell.Utility\\Invoke-RestMethod @PSBoundParameters }; Write-Output ('STERM_TEST_'+'FINISH_PROBE_READY')")
wait(lambda:"STERM_TEST_FINISH_PROBE_READY" in screen(911))
child_b,args_b=launch(911,second,'codex -C ".\\nested\\.."',attached=True)
assert cwd(args_b[args_b.index("-C")+1])==cwd(project_b) and cwd(snapshot(911)["cwd"])==cwd(project_b)
print("PASS automatic access can change on an existing shell; disabled access stays native and relative -C resolves per workspace",flush=True)
ready(911);send(911,"/rename ACCESS_PROJECT_B");time.sleep(1);send(911,"PROJECT_B_ONLY")
wait(lambda:"PROJECT_B_ONLY" in json.dumps(snapshot(911)["items"]) and snapshot(911)["state"]=="idle")
stop(910,first)
wait(lambda:any(row["tabId"]==910 and row["state"]=="exited" for row in rows()))
send(911,"/exit");wait(lambda:not children(second),18)
wait(lambda:"STERM_TEST_FINISH_SKIPPED" in screen(911))
old_b=wait(lambda:next((row for row in rows() if row["tabId"]==911 and row["state"]=="exited"),None))
print("PASS Ctrl+C and a native exit with the finish request deliberately skipped both close the managed runtime",flush=True)
launch(911,second,"codex resume "+old_b["sessionId"],attached=True);ready(911);send(911,"/resume")
picker=wait(lambda:(value if "Resume a previous session" in value and "ACCESS_PROJECT_B" in value else None) if (value:=screen(911)) else None)
assert "ACCESS_PROJECT_A" not in picker,picker
print("PASS actual Codex /resume in workspace B excludes workspace A while resuming the native B history",flush=True)
drive({"action":"write","tab":911,"data":"\x1b"});time.sleep(.3);drive({"action":"remote_stop"})
third=drive({"action":"shell","tab":912,"cwd":str(ROOT/"workspace")})["pid"];time.sleep(1.8)
send(912,"claude");claude=wait(lambda:next(iter(children(third,"claude.exe")),None))
assert "--plugin-dir" not in argv(claude["CommandLine"]) and session(912) is None
stop(912,third,"claude.exe")
print("PASS remote-off Claude launches without the sTerm Mod; all processes use isolated data and credentials",flush=True)
