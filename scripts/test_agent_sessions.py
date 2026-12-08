import json, pathlib, subprocess, time


def terminal_screen(root,tab):
 workspace=pathlib.Path(__file__).resolve().parent.parent
 path=root/"appdata"/f"probe-terminal-{tab}.ansi"
 if not path.exists():return ""
 source='import headless from "@xterm/headless";import {readFileSync} from "node:fs";const terminal=new headless.Terminal({cols:130,rows:38,allowProposedApi:true});terminal.write(readFileSync(process.argv[1]),()=>{const buffer=terminal.buffer.active;console.log(Array.from({length:terminal.rows},(_,index)=>buffer.getLine(buffer.viewportY+index)?.translateToString(true)||"").join("\\n"));terminal.dispose();});'
 result=subprocess.run(["node","--input-type=module","-e",source,str(path)],cwd=workspace,capture_output=True,text=True,encoding="utf8",timeout=10)
 if result.returncode:raise RuntimeError(result.stderr)
 return result.stdout


def prepare_codex(drive,root,tab):
 deadline=time.monotonic()+25
 while time.monotonic()<deadline:
  screen=terminal_screen(root,tab)
  if "Trust this folder?" in screen:
   drive({"action":"write","tab":tab,"data":"\r"});time.sleep(.5)
  elif "To get started" in screen or "default ·" in screen:
   return
  time.sleep(.2)
 raise AssertionError("Codex terminal did not finish startup: "+terminal_screen(root,tab))


def verify_sessions(browser,drive,root,prompt,native,settled,rows):
 def wait(condition,timeout=25):
  deadline=time.monotonic()+timeout
  while time.monotonic()<deadline:
   value=condition()
   if value:return value
   time.sleep(.2)
  raise AssertionError("Session synchronization timed out: "+screen(tab)+"\n"+json.dumps(snapshot(runtime),ensure_ascii=False))

 def snapshot(runtime):return drive({"action":"snapshot","runtimeId":runtime})

 def screen(tab):
  return terminal_screen(root,tab)

 for agent,tab,peer_tab,clear in [("codex",901,903,"/new"),("claude",900,902,"/clear")]:
  row=next(row for row in rows if row["tabId"]==tab);runtime=row["runtimeId"]
  peer=next(row for row in rows if row["tabId"]==peer_tab)
  peer_before=snapshot(peer["runtimeId"])
  original=snapshot(runtime)["sessionId"]
  browser.evaluate("document.querySelector('[data-runtime="+json.dumps(runtime)+"]').click();true")
  browser.until('!document.querySelector("#agent-draft").disabled')
  seed="SESSION_"+agent.upper()+"_SOURCE"
  native(tab,"/rename "+seed);time.sleep(.8)
  if agent=="codex":wait(lambda:snapshot(runtime)["title"]==seed)
  prompt(seed);browser.until('document.querySelector("#agent-draft").value===""');settled(runtime)
  wait(lambda:seed in screen(tab))
  browser.evaluate('document.querySelector("#agent-draft").value="old session draft";document.querySelector("#agent-draft").dispatchEvent(new Event("input"));true')
  native(tab,clear)
  wait(lambda:snapshot(runtime)["sessionId"]!=original and snapshot(runtime)["state"]=="idle")
  changed=snapshot(runtime)["sessionId"]
  browser.until('document.querySelector("#agent-draft").value==="" && !document.querySelector("#agent-draft").disabled')
  browser.until('!document.querySelector("#agent-messages").textContent.includes('+json.dumps(seed)+')')
  marker="WEB_NEW_"+agent.upper();prompt(marker)
  browser.until('document.querySelector("#agent-draft").value===""');settled(runtime)
  wait(lambda:marker in screen(tab))
  assert any(item.get("text")==marker for item in snapshot(runtime)["items"])
  assert snapshot(peer["runtimeId"])["sessionId"]==peer_before["sessionId"]
  assert not any(marker in item.get("text","") for item in snapshot(peer["runtimeId"])["items"])
  print("PASS "+agent+" native "+clear+" follows current identity, isolates drafts and routes Chrome input into its TUI",flush=True)
  if agent=="codex":
   native(tab,"/resume");wait(lambda:"Resume a previous session" in screen(tab))
   drive({"action":"write","tab":tab,"data":seed});time.sleep(.6)
   drive({"action":"write","tab":tab,"data":"\r"})
  else:native(tab,"/resume "+original)
  wait(lambda:snapshot(runtime)["sessionId"]==original and snapshot(runtime)["state"]=="idle",40)
  if agent=="codex":wait(lambda:snapshot(runtime)["title"]==seed)
  browser.until('document.querySelector("#agent-messages").textContent.includes('+json.dumps(seed)+')')
  browser.until('document.querySelector("#agent-draft").value==="old session draft"')
  assert not any(item.get("text")==marker for item in snapshot(runtime)["items"])
  marker="WEB_RESUMED_"+agent.upper();prompt(marker)
  browser.until('document.querySelector("#agent-draft").value===""');settled(runtime)
  wait(lambda:marker in screen(tab))
  assert snapshot(runtime)["sessionId"]!=changed
  assert snapshot(peer["runtimeId"])["sessionId"]==peer_before["sessionId"]
  assert not any(marker in item.get("text","") for item in snapshot(peer["runtimeId"])["items"])
  print("PASS "+agent+" native /resume restores history before web input and keeps the other terminal isolated",flush=True)

  if agent=="codex":
   source=snapshot(runtime)["sessionId"]
   native(tab,"/fork")
   wait(lambda:snapshot(runtime)["sessionId"]!=source and snapshot(runtime)["state"]=="idle",30)
   assert snapshot(runtime)["title"]!="sTerm Agent"
   prompt("WEB_FORK_CODEX");browser.until('document.querySelector("#agent-draft").value===""');settled(runtime)
   wait(lambda:"WEB_FORK_CODEX" in screen(tab))
   print("PASS Codex native fork keeps its own title and shared input without forced naming",flush=True)
   tab=904
   drive({"action":"shell","tab":tab,"cwd":str(root/"workspace")})
   time.sleep(1.8);native(tab,"codex resume")
   picker=wait(lambda:next((entry for entry in drive({"action":"list"})["sessions"] if entry["tabId"]==tab),None))
   runtime=picker["runtimeId"]
   wait(lambda:"Resume a previous session" in screen(tab))
   assert snapshot(runtime)["sessionId"]=="" and snapshot(runtime)["state"]=="connecting"
   drive({"action":"share","runtimeId":runtime,"shared":True,"control":True})
   browser.until('Boolean(document.querySelector(\'[data-runtime="'+runtime+'"]\'))')
   browser.evaluate('document.querySelector(\'[data-runtime="'+runtime+'"]\').click();true')
   browser.until('document.querySelector("#agent-draft").disabled')
   drive({"action":"write","tab":tab,"data":"WEB_NEW_CODEX"});time.sleep(.7)
   drive({"action":"write","tab":tab,"data":"\r"})
   wait(lambda:snapshot(runtime)["sessionId"]==changed and snapshot(runtime)["state"]=="idle",40)
   browser.until('document.querySelector("#agent-messages").textContent.includes("WEB_NEW_CODEX")')
   prompt("WEB_PICKER_INPUT")
   browser.until('document.querySelector("#agent-messages").textContent.includes("WEB_PICKER_INPUT")')
   wait(lambda:"WEB_PICKER_INPUT" in screen(tab))
   drive({"action":"close","tab":tab})
   print("PASS direct codex resume binds only after selection and sends Chrome input to the restored TUI",flush=True)
