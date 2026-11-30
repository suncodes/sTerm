"""用受控协议快照验证真实网页；真实 CLI 链路由 test-agent-mode.ps1 验证。"""
import argparse, base64, copy, json, os, pathlib, shutil, subprocess, threading, time, urllib.request, uuid
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import websocket

parser=argparse.ArgumentParser()
parser.add_argument("chrome")
parser.add_argument("--keep-artifacts",action="store_true")
args=parser.parse_args()
workspace=pathlib.Path(__file__).resolve().parent.parent
if str(workspace).upper().startswith("C:\\"):raise RuntimeError("浏览器验证需要非 C 盘工作区")
if pathlib.Path(args.chrome).name.lower()!="chrome.exe":raise RuntimeError("仅支持 Google Chrome")
root=workspace/".tmp"/("agent-rendering-"+uuid.uuid4().hex)
root.mkdir();(root/"temp").mkdir()
now=int(time.time()*1000)
row={"protocolVersion":1,"runtimeId":"fixture","sessionId":"native","generation":1,"tabId":1,"agent":"codex","title":"Rendering verification","cwd":"D:/isolated","model":"probe","models":["probe"],"policy":"readOnly","state":"running","turnId":"turn","seq":1,"settingsRevision":1,"shared":True,"allowControl":True,"capabilities":{"send":True,"stop":True,"models":True,"policy":True,"approvals":True},"items":[],"approvals":[],"interactions":[],"tasks":[],"permissions":{},"queuedInputs":[],"activity":{},"turns":[{"id":"turn","agentId":"","state":"inProgress","startedAtMs":now-1000,"timeSource":"native"}],"notices":[],"metadata":{},"error":None}
commands=[];receipts={}
class Handler(SimpleHTTPRequestHandler):
 def __init__(self,*a,**kw):super().__init__(*a,directory=str(workspace/"dist"),**kw)
 def log_message(self,*a):pass
 def reply(self,value):
  raw=json.dumps(value).encode();self.send_response(200);self.send_header("Content-Type","application/json");self.send_header("Cache-Control","no-store");self.send_header("Content-Length",str(len(raw)));self.end_headers();self.wfile.write(raw)
 def do_GET(self):
  if self.path=="/api/auth":return self.reply({"authenticated":True})
  return super().do_GET()
 def do_POST(self):
  data=json.loads(self.rfile.read(int(self.headers.get("Content-Length","0"))) or "{}")
  if self.path=="/api/agents":return self.reply({"revision":row["seq"],"sessions":[copy.deepcopy(row)]})
  if self.path.startswith("/api/agents/fixture/commands/"):return self.reply(receipts[self.path.rsplit("/",1)[-1]])
  if self.path.startswith("/api/agents/fixture"):
   snapshot=copy.deepcopy(row);snapshot["clockMs"]=int(time.time()*1000)
   return self.reply({"snapshot":snapshot,"clockMs":snapshot["clockMs"]})
  if self.path=="/api/agents/command":
   commands.append(data);receipts[data["id"]]={"id":data["id"],"status":"pending"}
   if data.get("action")=="continueBlocked":
    row["activity"]["continuationStatus"]="submitted";row["seq"]+=1
   def ack():
    receipts[data["id"]]["status"]="accepted"
    row["interactions"]=[i for i in row["interactions"] if i["id"]!=data.get("requestId")]
    if data.get("action")=="continueBlocked":
     row.update(state="running",turnId="next-turn",activity={})
     row["turns"].append({"id":"next-turn","agentId":"","state":"inProgress","startedAtMs":int(time.time()*1000)})
    row["seq"]+=1
   threading.Timer(.7,ack).start()
   return self.reply(receipts[data["id"]])
  self.send_error(404)

class CDP:
 def __init__(self,url):self.ws=websocket.create_connection(url,suppress_origin=True,timeout=15);self.n=0
 def call(self,method,params=None):
  self.n+=1;self.ws.send(json.dumps({"id":self.n,"method":method,"params":params or {}}))
  while True:
   value=json.loads(self.ws.recv())
   if value.get("id")==self.n:
    if "error" in value:raise RuntimeError(str(value["error"]))
    return value.get("result",{})
 def evaluate(self,expression):
  value=self.call("Runtime.evaluate",{"expression":expression,"returnByValue":True,"awaitPromise":True})
  if value.get("exceptionDetails"):raise RuntimeError(str(value["exceptionDetails"]))
  return value.get("result",{}).get("value")
 def until(self,expression):
  deadline=time.monotonic()+12
  while time.monotonic()<deadline:
   if self.evaluate(expression):return
   time.sleep(.1)
  raise AssertionError(expression+" :: "+str(self.evaluate("document.body.innerText")))

def item(ident,kind,text,**data):return {"id":ident,"kind":kind,"title":ident,"text":text,"status":"running","turnId":"turn","agentId":"","data":data}
def interaction(ident,kind="question",blocking=True,**data):return {"id":ident,"kind":kind,"title":ident,"detail":"Native readable prompt","turnId":"turn","agentId":"","blocking":blocking,"data":data}
def set_interaction(value):row["interactions"]=[value];row["seq"]+=1
def set_block(details=None,review=None):
 row.update(state="blocked",turnId="",interactions=[],tasks=[],activity={"kind":"blocked","turnId":"turn","reviewId":review,"message":"This request was blocked by our safety systems. Reason: Potentially unintended activity.","details":copy.deepcopy(details)})
 row["turns"]=[{"id":"turn","agentId":"","state":"failed","durationMs":6124}];row["seq"]+=1

def tap(selector):
 browser.call("Emulation.setTouchEmulationEnabled",{"enabled":True,"maxTouchPoints":1})
 rect=browser.evaluate("(async()=>{const frame=()=>new Promise(requestAnimationFrame);await frame();await frame();const n=document.querySelector("+json.dumps(selector)+");n.scrollIntoView({block:'center'});await frame();await frame();const r=n.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2};})()")
 browser.call("Input.dispatchTouchEvent",{"type":"touchStart","touchPoints":[{"x":rect["x"],"y":rect["y"]}]})
 time.sleep(.05)
 browser.call("Input.dispatchTouchEvent",{"type":"touchEnd","touchPoints":[]})
 browser.evaluate("new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))")

def shot(name):
 value=browser.call("Page.captureScreenshot",{"format":"png"});(root/name).write_bytes(base64.b64decode(value["data"]))

server=ThreadingHTTPServer(("127.0.0.1",0),Handler)
threading.Thread(target=server.serve_forever,daemon=True).start()
chrome=None;browser=None;log=None
try:
 row["items"]=[item("before","assistant","Text before"),item("thought","thinking","Reasoning here"),item("command","tool","echo one\n\nresult",type="commandExecution",command="echo one",cwd="D:/isolated",exitCode=0,durationMs=1200),item("after","assistant","Text after")]
 profile=root/"chrome";log=(root/"chrome.log").open("wb")
 chrome=subprocess.Popen([args.chrome,"--headless=new","--remote-debugging-port=0","--user-data-dir="+str(profile),"--disk-cache-dir="+str(root/"cache"),"--crash-dumps-dir="+str(root/"crash"),"--disable-extensions","--disable-background-networking","--disable-component-update","--disable-breakpad","--no-first-run","--no-default-browser-check",f"http://127.0.0.1:{server.server_port}/agent.html"],stdout=log,stderr=log,env={**os.environ,"TEMP":str(root/"temp"),"TMP":str(root/"temp")},creationflags=subprocess.CREATE_NO_WINDOW)
 deadline=time.monotonic()+15
 while not (profile/"DevToolsActivePort").exists():
  if time.monotonic()>deadline:raise RuntimeError("Chrome 未启动")
  time.sleep(.1)
 port=int((profile/"DevToolsActivePort").read_text().splitlines()[0])
 pages=json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list").read())
 browser=CDP(next(page for page in pages if page["type"]=="page")["webSocketDebuggerUrl"])
 browser.until('document.querySelectorAll("#agent-messages>.agent-item").length===4')
 order=browser.evaluate('[...document.querySelectorAll("#agent-messages>.agent-item")].map(i=>i.dataset.item)')
 assert order==["before","thought","command","after"],order
 row["items"][1]["status"]="completed";row["state"]="idle";row["turns"][0].update(state="completed",completedAtMs=now+24000,durationMs=25000);row["seq"]+=1
 browser.until('document.querySelector("#turn-summary")?.textContent.includes("25 秒") && document.querySelector("#activity-bar").hidden')
 browser.call("Page.reload")
 browser.until('document.querySelectorAll("#agent-messages>.agent-item").length===4')
 assert browser.evaluate('[...document.querySelectorAll("#agent-messages>.agent-item")].map(i=>i.dataset.item)')==order
 print("PASS Chrome live/completed/reloaded block order and native duration",flush=True)
 saved_row=copy.deepcopy(row)
 def step(ident,kind,text="",status="completed",turn="visual-turn",agent="",**data):
  value=item(ident,kind,text,**data);value.update(status=status,turnId=turn,agentId=agent,title="");return value
 row.update(state="running",turnId="visual-turn")
 row["items"]=[
  step("prose-1","assistant","I will inspect the workspace."),
  step("empty-thought","thinking",status="running",type="reasoning",summary=[],content=[]),
  step("live-command","tool","echo one\n\n"+"output line\n"*90,status="running",type="commandExecution",command="echo one",description="Check workspace"),
  step("prose-2","assistant","The first check has finished."),
  step("group-one","tool","echo first\n\nfirst output",type="commandExecution",command="echo first",exitCode=0,durationMs=400),
  step("group-two","tool","echo second\n\nsecond output",type="commandExecution",command="echo second",exitCode=0,durationMs=500),
  step("failed-command","tool","false\n\nNative failure",type="commandExecution",command="false",exitCode=1),
  step("prose-next","assistant","A separate reply.",turn="next-turn"),
 ];row["seq"]+=1
 browser.until('Boolean(document.querySelector("[data-item=empty-thought]")) && Boolean(document.querySelector(".command-group"))')
 assert browser.evaluate('document.querySelector("[data-item=empty-thought]").tagName==="ARTICLE" && !document.querySelector("[data-item=empty-thought] summary") && document.querySelector("[data-item=empty-thought] .process-title").textContent==="正在思考"')
 assert browser.evaluate('document.querySelectorAll("#agent-messages>.agent-item-assistant>.agent-item-label:not([hidden])").length===2 && document.querySelector("[data-item=prose-2]>.agent-item-label").hidden && !document.querySelector(".agent-avatar")')
 assert browser.evaluate('!document.querySelector(".command-group").open && document.querySelector(".command-group .process-title").textContent==="执行了 2 条命令" && !document.querySelector("[data-item=failed-command]").closest(".command-group") && document.querySelector("[data-item=failed-command]").dataset.status==="failed"')
 assert browser.evaluate('document.querySelector("[data-item=live-command] summary").textContent.includes("Check workspace") && getComputedStyle(document.querySelector("[data-item=live-command]")).borderTopWidth==="0px" && getComputedStyle(document.querySelector("[data-item=live-command]")).backgroundColor==="rgba(0, 0, 0, 0)"')
 browser.evaluate('const s=document.querySelector("[data-item=live-command]>summary");s.click();s.focus();document.querySelector("[data-item=live-command] .agent-content").scrollTop=160')
 row["items"][2]["text"]+="new streamed output";row["seq"]+=1
 browser.until('document.querySelector("[data-item=live-command] .agent-content").textContent.includes("new streamed output")')
 assert browser.evaluate('document.querySelector("[data-item=live-command]").open && document.querySelector("[data-item=live-command] .agent-content").scrollTop>=150 && document.activeElement===document.querySelector("[data-item=live-command]>summary")')
 row["items"][1]["text"]="Checking the workspace\n\nPublic summary body.";row["seq"]+=1
 browser.until('document.querySelector("[data-item=empty-thought]").tagName==="DETAILS"')
 browser.evaluate('document.querySelector("[data-item=empty-thought]>summary").click()')
 row["items"][1]["text"]+="\nMore public summary.";row["items"][1]["status"]="completed"
 row["items"][2]["status"]="completed";row["items"][2]["data"]["exitCode"]=0;row["seq"]+=1
 browser.until('document.querySelector("[data-item=empty-thought] .process-title").textContent==="推理摘要"')
 assert browser.evaluate('document.querySelector("[data-item=empty-thought]").open && document.querySelector("[data-item=empty-thought] .agent-content").textContent.includes("More public summary.") && document.querySelector("[data-item=live-command]").open && !document.querySelector("[data-item=live-command]>summary").textContent.includes("已完成")')
 browser.evaluate('document.querySelector(".command-group>summary").click();document.querySelector("[data-item=group-one]>summary").click()')
 row["items"].insert(6,step("group-three","tool","echo third\n\nthird output",status="running",type="commandExecution",command="echo third"));row["seq"]+=1
 browser.until('Boolean(document.querySelector("[data-item=group-three]>summary"))')
 browser.evaluate('(()=>{const s=document.querySelector("[data-item=group-three]>summary");s.click();s.focus()})()')
 row["items"][6]["status"]="completed";row["items"][6]["data"]["exitCode"]=0;row["seq"]+=1
 browser.until('document.querySelector(".command-group>.agent-item-label").textContent.includes("3 条命令")')
 assert browser.evaluate('document.querySelector(".command-group").open && document.querySelector("[data-item=group-one]").open && [...document.querySelectorAll(".command-group-body>[data-item]")].map(n=>n.dataset.item).join(",")==="group-one,group-two,group-three"')
 assert browser.evaluate('document.querySelector("[data-item=group-three]").open && document.activeElement===document.querySelector("[data-item=group-three]>summary")')
 assert browser.evaluate('(()=>{const rgb=n=>getComputedStyle(n).color.match(/[0-9.]+/g).slice(0,3).map(Number),lum=a=>a.map(v=>{v/=255;return v<=.04045?v/12.92:((v+.055)/1.055)**2.4}).reduce((s,v,i)=>s+v*[.2126,.7152,.0722][i],0),fg=lum(rgb(document.querySelector(".process-preview"))),bg=lum(getComputedStyle(document.querySelector("#conversation")).backgroundColor.match(/[0-9.]+/g).slice(0,3).map(Number));return (Math.max(fg,bg)+.05)/(Math.min(fg,bg)+.05)>=4.5})()')
 row["items"].insert(2,step("ended-empty","thinking",type="reasoning",summary=[],content=[]))
 row["items"].insert(3,step("stale-empty","thinking",status="running",turn="old-turn",type="reasoning"));row["seq"]+=1
 browser.until('Boolean(document.querySelector("[data-item=group-three]"))')
 time.sleep(.4)
 assert browser.evaluate('!document.querySelector("[data-item=ended-empty]") && !document.querySelector("[data-item=stale-empty]")')
 browser.call("Emulation.setDeviceMetricsOverride",{"width":390,"height":844,"deviceScaleFactor":1,"mobile":True})
 tap(".command-group>summary")
 browser.until('!document.querySelector(".command-group").open')
 tap(".command-group>summary")
 browser.until('document.querySelector(".command-group").open')
 assert browser.evaluate('document.querySelector(".command-group>summary").getBoundingClientRect().height>=44 && document.documentElement.scrollWidth<=390')
 browser.evaluate('for(const n of document.querySelectorAll("#agent-messages details"))n.open=false;document.querySelector("#conversation").scrollTop=0')
 shot("light-process-mobile.png")
 row["agent"]="claude"
 for value in row["items"]:
  if value["id"]=="live-command":value["data"]={"type":"claudeTool","tool":"Bash","input":{"command":"echo one","description":"Check workspace"}}
 row["seq"]+=1
 browser.until('document.querySelector("[data-item=empty-thought] .process-title").textContent==="思考"')
 assert browser.evaluate('document.querySelector("[data-item=prose-1]>.agent-item-label").textContent==="Claude Code" && document.querySelector("[data-item=prose-2]>.agent-item-label").hidden && document.querySelector("[data-item=live-command]>summary").textContent.includes("Check workspace")')
 row["tasks"]=[{"id":"child","kind":"agent","state":"completed","title":"Review worker","turnId":"child-turn"}]
 row["items"].extend([step("child-first","assistant","Child opening",turn="child-turn",agent="child"),step("child-command","tool","echo child\n\nchild output",turn="child-turn",agent="child",command="echo child"),step("child-last","assistant","Child result",turn="child-turn",agent="child")]);row["seq"]+=1
 browser.evaluate('document.querySelector("[data-open=more]").click()')
 browser.until('Boolean(document.querySelector("#sheet [data-open=tasks]"))')
 browser.evaluate('document.querySelector("#sheet [data-open=tasks]").click()')
 browser.until('Boolean(document.querySelector("[data-task=child]"))')
 browser.evaluate('document.querySelector("[data-task=child]").click()')
 browser.until('Boolean(document.querySelector("#task-content [data-item=child-last]"))')
 assert browser.evaluate('document.querySelector("#task-content [data-item=child-first]>.agent-item-label").textContent.includes("Review worker") && document.querySelector("#task-content [data-item=child-last]>.agent-item-label").hidden')
 browser.evaluate('document.querySelector("#task-content [data-item=child-command]>summary").click()')
 row["items"][-2]["text"]+="\nUpdated child output";row["seq"]+=1
 browser.until('document.querySelector("#task-content [data-item=child-command] .agent-content").textContent.includes("Updated child output")')
 assert browser.evaluate('document.querySelector("#task-content [data-item=child-command]").open')
 browser.evaluate('document.querySelector("[data-close-sheet]").click()')
 row.clear();row.update(saved_row);row["seq"]+=20
 browser.call("Page.reload")
 browser.until('document.querySelectorAll("#agent-messages>.agent-item").length===4')
 assert browser.evaluate('document.querySelector("[data-item=after]>.agent-item-label").hidden')
 print("PASS Chrome light process rows, empty thinking, stable streamed reading, ordered command groups, one identity per reply and mobile/child sources",flush=True)
 browser.evaluate('document.querySelector("#agent-draft").focus()')
 set_interaction(interaction("question",questions=[{"id":"q","title":"Pick a target","other":False,"options":[{"label":"A"},{"label":"B"}]}]))
 browser.until('Boolean(document.querySelector("#interaction-card input"))')
 assert browser.evaluate('document.querySelector("#sheet-layer").hidden && !document.querySelector("#interaction-card").contains(document.activeElement) && document.querySelector("#agent-composer").hidden')
 assert not browser.evaluate('Boolean(document.querySelector("[name=notes0]"))')
 browser.evaluate('document.querySelectorAll("[name=q0]")[1].click();document.querySelector("[data-expand-interaction]").click()')
 browser.until('!document.querySelector("#sheet-layer").hidden')
 assert browser.evaluate('document.querySelectorAll("[name=q0]")[1].checked')
 browser.evaluate('document.querySelector("[data-close-sheet]").click();document.querySelector("[data-collapse-interaction]").click();document.querySelector("#interaction-card [data-interaction-open]").click()')
 assert browser.evaluate('document.querySelectorAll("[name=q0]")[1].checked')
 browser.evaluate('document.querySelector("#interaction-form").requestSubmit()')
 browser.until('document.querySelector("#interaction-card").hidden')
 assert commands[-1]["response"]=={"answers":{"q":["B"]}}
 print("PASS Chrome ordinary card without focus theft, Other constraint, draft and native acknowledgement",flush=True)
 browser.call("Emulation.setTouchEmulationEnabled",{"enabled":False})
 for option_count in [4,6,8]:
  set_interaction(interaction("desktop-"+str(option_count),questions=[{"id":"target","title":"选择执行方案","other":True,"options":[{"label":"方案 "+str(i+1),"description":"保留当前工作区的配置，并继续完成任务。"} for i in range(option_count)]}]))
  browser.until(f'document.querySelector("#interaction-card").dataset.interactionId==="desktop-{option_count}"')
  for width,height in [(1920,1080),(1536,864),(1440,900),(1366,768),(1024,768)]:
   browser.call("Emulation.setDeviceMetricsOverride",{"width":width,"height":height,"deviceScaleFactor":1,"mobile":False})
   browser.evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))')
   geometry=browser.evaluate('(()=>{const body=document.querySelector(".interaction-scroll"),card=document.querySelector("#interaction-card").getBoundingClientRect(),options=[...document.querySelectorAll(".question-option")].map(n=>{const r=n.getBoundingClientRect();return {top:r.top,bottom:r.bottom,left:r.left,height:r.height}}),footer=document.querySelector(".interaction-footer").getBoundingClientRect();return {scroll:body.scrollHeight,client:body.clientHeight,wide:body.scrollWidth>body.clientWidth,options,cardBottom:card.bottom,footerBottom:footer.bottom,overflow:document.documentElement.scrollWidth}})()')
   assert geometry["scroll"]<=geometry["client"]+1 and not geometry["wide"],(option_count,width,height,geometry)
   assert abs(geometry["options"][0]["top"]-geometry["options"][1]["top"])<1 and geometry["options"][1]["left"]>geometry["options"][0]["left"],geometry
   assert all(o["height"]>=40 and o["bottom"]<=geometry["footerBottom"] for o in geometry["options"]),geometry
   assert geometry["footerBottom"]<=geometry["cardBottom"] and geometry["cardBottom"]<=height and geometry["overflow"]<=width,geometry
   if option_count==6 and width==1366:shot("desktop-adapted-questions.png")
 # 窄窗口按卡片宽度恢复单列，答案及焦点在重排时仍属于同一个原生选项。
 browser.evaluate('document.querySelectorAll("[name=q0]")[3].click();document.querySelectorAll("[name=q0]")[3].focus()')
 for width,height in [(660,900),(390,844)]:
  browser.call("Emulation.setDeviceMetricsOverride",{"width":width,"height":height,"deviceScaleFactor":1,"mobile":width<520})
  browser.evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))')
  assert browser.evaluate('(()=>{const options=[...document.querySelectorAll(".question-option")].map(n=>n.getBoundingClientRect());return options[1].top>=options[0].bottom && Math.abs(options[1].left-options[0].left)<1 && options.every(r=>r.height>=44) && document.querySelectorAll("[name=q0]")[3].checked && document.activeElement===document.querySelectorAll("[name=q0]")[3] && document.documentElement.scrollWidth<=innerWidth})()')
 browser.call("Emulation.setDeviceMetricsOverride",{"width":1366,"height":768,"deviceScaleFactor":1,"mobile":False})
 browser.evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))')
 set_interaction(interaction("desktop-long-labels",questions=[{"id":"long","title":"Long target names","options":[{"label":"Target_"+chr(65+i)*90,"description":"description_"*25} for i in range(4)]}]))
 browser.until('document.querySelector("#interaction-card").dataset.interactionId==="desktop-long-labels"')
 browser.evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))')
 assert browser.evaluate('document.querySelector(".interaction-scroll").scrollWidth<=document.querySelector(".interaction-scroll").clientWidth && document.documentElement.scrollWidth<=innerWidth')
 # 复杂长内容仍可滚动阅读，操作区可见；带预览的选项保持单列避免压缩代码。
 set_interaction(interaction("desktop-preview",questions=[{"id":"preview","title":"Review changes","options":[{"label":"方案 "+str(i+1),"description":"说明"*80,"preview":"line one\nline two\nline three"} for i in range(4)]}]))
 browser.until('document.querySelector("#interaction-card").dataset.interactionId==="desktop-preview"')
 browser.evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))')
 assert browser.evaluate('(()=>{const labels=[...document.querySelectorAll(".question-option")].map(n=>n.getBoundingClientRect()),body=document.querySelector(".interaction-scroll"),footer=document.querySelector(".interaction-footer").getBoundingClientRect();return labels[1].top>=labels[0].bottom && body.scrollHeight>body.clientHeight && body.scrollWidth<=body.clientWidth && footer.bottom<=innerHeight && document.querySelector(".interaction-footer button[type=submit]").getBoundingClientRect().top>=footer.top})()')
 browser.evaluate('document.querySelector(".interaction-scroll").scrollTop=9999')
 assert browser.evaluate('(()=>{const b=document.querySelector(".interaction-footer button[type=submit]"),r=b.getBoundingClientRect();return document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)===b})()')
 browser.evaluate('document.querySelector("[data-expand-interaction]").click()')
 browser.until('!document.querySelector("#sheet-layer").hidden')
 assert browser.evaluate('document.querySelectorAll("#sheet .detail-code").length===4')
 browser.evaluate('document.querySelector("[data-close-sheet]").click()')
 row["interactions"]=[];row["seq"]+=1
 browser.until('document.querySelector("#interaction-card").hidden')
 print("PASS Chrome desktop question cards fit 4/6/8 choices without inner scrolling, narrow cards keep touch layout, previews and long content remain readable",flush=True)
 browser.call("Emulation.setDeviceMetricsOverride",{"width":390,"height":844,"deviceScaleFactor":1,"mobile":True})
 browser.evaluate('(()=>{const f=document.querySelector("#agent-draft");f.value="Preserved conversation draft";f.dispatchEvent(new Event("input",{bubbles:true}));f.blur()})()')
 set_interaction(interaction("paged",cancellable=True,questions=[
  {"id":"target","title":"选择执行位置","options":[{"label":"A","description":"在当前工作区执行"},{"label":"B","description":"在另一个隔离目录执行"},{"label":"C","description":"稍后由电脑端选择"},{"label":"D","description":"创建一个新的独立目录"}]},
  {"id":"features","title":"选择需要开启的能力","multiSelect":True,"options":[{"label":"Read","description":"允许读取相关资料"},{"label":"Write","description":"允许修改指定文件"}]},
  {"id":"secret","title":"输入测试用密钥","secret":True,"options":[]},
 ]))
 browser.until('document.querySelector("#interaction-form")?.dataset.questionId==="target"')
 assert browser.evaluate('document.querySelectorAll("#interaction-form fieldset:not([hidden])").length===1 && document.querySelector("[data-question-progress]").textContent==="问题 1/3 · 已答 0"')
 assert browser.evaluate('document.querySelector("#agent-composer").hidden && document.querySelector("#composer-draft-hint").textContent==="草稿已保留" && !document.querySelector(".question-other").open')
 tap("#composer-toggle")
 assert browser.evaluate('!document.querySelector("#agent-composer").hidden && document.querySelector("#agent-draft").value==="Preserved conversation draft"')
 tap("#composer-toggle")
 assert browser.evaluate('document.querySelector("#agent-composer").hidden')
 count=len(commands)
 tap('[data-question-nav="1"]')
 assert browser.evaluate('document.querySelector("#interaction-form").dataset.questionId==="target" && document.querySelector(".interaction-error").textContent.includes("当前问题")')
 assert len(commands)==count
 browser.evaluate('document.querySelectorAll("[name=q0]")[1].click()')
 assert browser.evaluate('document.querySelector("[data-question-progress]").textContent.includes("已答 1")')
 browser.call("Emulation.setDeviceMetricsOverride",{"width":390,"height":450,"deviceScaleFactor":1,"mobile":True})
 browser.until('innerHeight===450')
 browser.evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))')
 assert browser.evaluate('document.querySelector(".interaction-scroll").clientHeight>=60 && document.querySelector("#conversation").clientHeight>=30 && [...document.querySelectorAll(".question-option")].filter(n=>n.getClientRects().length).every(n=>n.getBoundingClientRect().height>=44)')
 footer_top=browser.evaluate('document.querySelector(".interaction-footer").getBoundingClientRect().top')
 browser.evaluate('document.querySelector(".interaction-scroll").scrollTop=9999')
 assert abs(browser.evaluate('document.querySelector(".interaction-footer").getBoundingClientRect().top')-footer_top)<1
 shot("paged-questions-mobile.png")
 browser.evaluate('document.querySelector("#interaction-form").requestSubmit()')
 assert browser.evaluate('document.querySelector("#interaction-form").dataset.questionId==="features"')
 assert len(commands)==count,"Selecting or advancing a question sent a partial answer"
 browser.evaluate('document.querySelectorAll("[name=q1]").forEach(n=>n.click());document.querySelector("[data-question-other=features]").open=true')
 browser.until('document.querySelector("[data-question-other=features]").open')
 browser.evaluate('(()=>{const f=document.querySelector("[name=notes1]");f.value="补充能力";f.focus();f.setSelectionRange(1,3);f.dispatchEvent(new Event("input",{bubbles:true}))})()')
 tap('[data-question-nav="-1"]');tap('[data-question-nav="1"]')
 assert browser.evaluate('document.querySelectorAll("[name=q1]:checked").length===2 && document.querySelector("[name=notes1]").value==="补充能力" && document.querySelector("[data-question-other=features]").open')
 tap("[data-expand-interaction]")
 browser.until('!document.querySelector("#sheet-layer").hidden && document.querySelector("#interaction-form").dataset.questionId==="features"')
 assert browser.evaluate('document.querySelector("#sheet [data-question-progress]").textContent==="问题 2/3 · 已答 2"')
 browser.evaluate('(()=>{const f=document.querySelector("[name=notes1]");f.focus();f.setSelectionRange(1,3)})()')
 # 原生刷新重新排列题目和选项时，按问题 ID 与选项内容保留草稿、当前页和焦点。
 questions=row["interactions"][0]["data"]["questions"]
 questions[0]["options"].reverse()
 row["interactions"][0]["data"]["questions"]=[questions[1],questions[0],questions[2]]
 row["interactions"][0]["detail"]="Reordered native questions";row["seq"]+=1
 browser.until('document.querySelector("#sheet .approval-reason").textContent==="Reordered native questions"')
 assert browser.evaluate('document.querySelector("#interaction-form").dataset.questionId==="features" && document.activeElement.name==="notes0" && document.activeElement.value==="补充能力" && document.activeElement.selectionStart===1 && document.activeElement.selectionEnd===3')
 assert browser.evaluate('document.querySelectorAll("[name=q0]:checked").length===2 && document.querySelector("[data-question-other=features]").open && document.querySelector("#sheet [data-question-progress]").textContent==="问题 1/3 · 已答 2"')
 tap("[data-close-sheet]");tap("[data-collapse-interaction]");tap("#interaction-card [data-interaction-open]")
 assert browser.evaluate('document.querySelector("#interaction-form").dataset.questionId==="features" && document.querySelector("[name=notes0]").value==="补充能力" && document.querySelectorAll("[name=q0]:checked").length===2')
 tap('[data-question-nav="1"]')
 assert browser.evaluate('document.querySelector("#interaction-form").dataset.questionId==="target" && document.querySelector("[name=q1]:checked").value==="2"')
 tap('[data-question-nav="1"]')
 browser.evaluate('(()=>{const f=document.querySelector("[name=notes2]");f.value="fixture-only-secret";f.dispatchEvent(new Event("input",{bubbles:true}))})()')
 assert browser.evaluate('document.querySelector("[name=notes2]").type==="password" && !JSON.stringify(sessionStorage).includes("fixture-only-secret")')
 row["allowControl"]=False;row["seq"]+=1
 browser.until('document.querySelector("[name=notes2]").disabled')
 assert browser.evaluate('document.querySelector("[name=notes2]").value==="fixture-only-secret" && !document.querySelector(\'[data-question-nav="-1"]\').disabled && document.querySelector("[data-question-progress]").textContent.includes("已答 3")')
 browser.evaluate('document.querySelector("#interaction-form").requestSubmit()')
 assert len(commands)==count
 row["allowControl"]=True;row["seq"]+=1
 browser.until('!document.querySelector("[name=notes2]").disabled')
 # 用 visualViewport 缩小模拟软键盘的可用区域，不声称替代真实手机验收。
 browser.call("Emulation.setDeviceMetricsOverride",{"width":390,"height":844,"deviceScaleFactor":1,"mobile":True})
 browser.until('innerHeight===844')
 browser.evaluate('document.querySelector("[name=notes2]").focus();Object.defineProperty(visualViewport,"height",{configurable:true,get:()=>340});visualViewport.dispatchEvent(new Event("resize"))')
 browser.until('document.querySelector("#agent-app").dataset.interactionKeyboard==="true"')
 assert browser.evaluate('(()=>{const footer=document.querySelector(".interaction-footer").getBoundingClientRect(),body=document.querySelector(".interaction-scroll");return footer.bottom<=340 && body.clientHeight>=60 && document.querySelector("#agent-app").getBoundingClientRect().height===340 && document.documentElement.scrollWidth<=390})()')
 browser.evaluate('delete visualViewport.height;visualViewport.dispatchEvent(new Event("resize"));document.querySelector("[name=notes2]").blur()')
 browser.until('document.querySelector("#agent-app").dataset.interactionKeyboard==="false"')
 # 即使最后一页触发提交，也必须完整校验之前的页面。
 browser.evaluate('(()=>{const f=document.querySelector("[data-question-id=target] input:checked");f.checked=false;f.dispatchEvent(new Event("change",{bubbles:true}));document.querySelector("#interaction-form").requestSubmit()})()')
 assert browser.evaluate('document.querySelector("#interaction-form").dataset.questionId==="target" && document.querySelector(".interaction-error").textContent.includes("全部问题")')
 assert len(commands)==count
 browser.evaluate('document.querySelectorAll("[name=q1]")[2].click()')
 tap('[data-question-nav="1"]')
 assert browser.evaluate('document.querySelector("[name=notes2]").value==="fixture-only-secret"')
 browser.evaluate('document.querySelector("#interaction-form").requestSubmit();document.querySelector("#interaction-form").requestSubmit()')
 browser.until('document.querySelector("#interaction-card").hidden')
 assert len(commands)==count+1 and commands[-1]["response"]=={"answers":{"features":["Read","Write","补充能力"],"target":["B"],"secret":["fixture-only-secret"]}}
 assert browser.evaluate('!document.querySelector("#agent-composer").hidden && document.querySelector("#agent-draft").value==="Preserved conversation draft" && !JSON.stringify(sessionStorage).includes("fixture-only-secret")')
 print("PASS Chrome compact question pages, fixed navigation, Other, stable identity drafts, secret, readonly, full validation, viewport budget and one complete native reply",flush=True)
 set_interaction(interaction("async","asyncQuestion",False,questions=[{"id":"q","title":"Optional answer","options":[]}]))
 browser.until('document.querySelector("#interaction-card").dataset.interactionId==="async" && Boolean(document.querySelector("#interaction-form"))')
 assert browser.evaluate('document.querySelector("#sheet-layer").hidden && !document.querySelector("#agent-composer").hidden && document.querySelector("#interaction-card").textContent.includes("可随时回答") && !document.querySelector("#interaction-card").contains(document.activeElement)')
 row.update(state="running",turnId="async-followup")
 row["turns"].append({"id":"async-followup","agentId":"","state":"inProgress","startedAtMs":int(time.time()*1000)})
 row["seq"]+=1
 browser.until('document.querySelector("#agent-state").textContent==="运行中"')
 assert browser.evaluate('Boolean(document.querySelector("#interaction-form"))')
 row["state"]="idle";row["turnId"]="";row["turns"][-1]["state"]="completed";row["seq"]+=1
 browser.until('document.querySelector("#agent-state").textContent==="空闲"')
 assert browser.evaluate('Boolean(document.querySelector("#interaction-form"))')
 browser.evaluate('document.querySelector("[data-collapse-interaction]").click()')
 assert not browser.evaluate('Boolean(document.querySelector("#interaction-form"))')
 row["interactions"][0]["detail"]="Continued native work";row["seq"]+=1
 browser.until('document.querySelector("#interaction-card").dataset.interactionId==="async"')
 browser.evaluate('document.querySelector("#interaction-card [data-interaction-open]").click()')
 browser.until('Boolean(document.querySelector("[name=notes0]"))')
 browser.evaluate('(()=>{const f=document.querySelector("[name=notes0]");f.value="draft preserved";f.focus();f.setSelectionRange(3,7);f.dispatchEvent(new Event("input",{bubbles:true}))})()')
 row["interactions"][0]["detail"]="Updated native prompt";row["seq"]+=1
 browser.until('document.querySelector("#interaction-card").textContent.includes("Updated native prompt")')
 assert browser.evaluate('document.activeElement.name==="notes0" && document.activeElement.value==="draft preserved" && document.activeElement.selectionStart===3 && document.activeElement.selectionEnd===7')
 print("PASS Chrome async questions expand by default, survive continued work, respect manual collapse and preserve focus/drafts",flush=True)
 set_interaction(interaction("approval","approval",decisions=[{"label":"Approve once","value":"accept"}],context={"command":"echo <safe>","cwd":"D:/isolated","reason":"Native readable prompt"}))
 browser.until('Boolean(document.querySelector(".tool-command")) && document.querySelector("#interaction-card").textContent.includes("echo <safe>")')
 assert browser.evaluate('document.querySelector("#sheet-layer").hidden && !document.querySelector(".native-detail").open')
 row["tasks"]=[{"id":"shell","parentId":"","kind":"shell","title":"Background command","model":"","state":"running","turnId":"turn","message":"independent output","data":{"backgroundConfirmed":True,"startedAtMs":now}}];row["seq"]+=1
 browser.until('document.querySelector("#activity-text").textContent.includes("1 项任务仍在运行")')
 browser.call("Emulation.setDeviceMetricsOverride",{"width":390,"height":844,"deviceScaleFactor":1,"mobile":True})
 time.sleep(.4);shot("approval-mobile.png")
 assert browser.evaluate('document.querySelector("#conversation").clientHeight>=60 && document.documentElement.scrollWidth<=390')
 browser.evaluate('document.querySelector("[data-expand-interaction]").click()');shot("approval-detail.png")
 browser.evaluate('document.querySelector("[data-close-sheet]").click()')
 set_interaction(interaction("form","form",schema={"type":"object","properties":{"name":{"type":"string","default":"hello"},"choice":{"type":"boolean","default":False},"features":{"type":"array","items":{"type":"string","enum":["A","B"]},"default":["B"]}}}))
 browser.until('document.querySelector("[name=f0]")?.value==="hello"')
 assert browser.evaluate('document.querySelector("[name=f1]").value==="false" && document.querySelectorAll("[name=f2] option")[1].selected')
 browser.evaluate('document.querySelector("#interaction-form").requestSubmit()')
 browser.until('document.querySelector("#interaction-card").hidden')
 assert commands[-1]["response"]["content"]=={"name":"hello","choice":False,"features":["B"]}
 print("PASS Chrome readable approval, mobile layout, independent background work and form defaults",flush=True)
 browser.call("Emulation.setDeviceMetricsOverride",{"width":390,"height":450,"deviceScaleFactor":1,"mobile":True})
 set_interaction(interaction("long-form","form",schema={"type":"object","required":["field9"],"properties":{f"field{i}":{"type":"string","title":f"Field {i}","description":"Native field description"} for i in range(12)}}))
 browser.until('document.querySelector("#interaction-card").dataset.interactionId==="long-form"')
 browser.evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))')
 form_footer=browser.evaluate('document.querySelector(".interaction-footer").getBoundingClientRect().top')
 browser.evaluate('document.querySelector(".interaction-scroll").scrollTop=9999')
 assert abs(browser.evaluate('document.querySelector(".interaction-footer").getBoundingClientRect().top')-form_footer)<1
 count=len(commands)
 browser.evaluate('document.querySelector("#interaction-form").requestSubmit()')
 assert len(commands)==count and browser.evaluate('document.activeElement.name==="f9"')
 browser.evaluate('(()=>{const f=document.querySelector("[name=f9]");f.value="Completed";f.dispatchEvent(new Event("input",{bubbles:true}));document.querySelector("#interaction-form").requestSubmit()})()')
 browser.until('document.querySelector("#interaction-card").hidden')
 assert commands[-1]["response"]=={"action":"accept","content":{"field9":"Completed"}}
 for kind in ["confirmation","url"]:
  pending=interaction("fixed-"+kind,kind,url="https://example.invalid/auth")
  pending["detail"]="Readable native explanation.\n"*50
  set_interaction(pending)
  browser.until(f'document.querySelector("#interaction-card").dataset.interactionId==="fixed-{kind}"')
  browser.evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))')
  assert browser.evaluate('[...document.querySelectorAll(".interaction-footer button")].every(b=>{const r=b.getBoundingClientRect();return r.height>=44 && document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)===b})')
  before=browser.evaluate('document.querySelector(".interaction-footer").getBoundingClientRect().top')
  browser.evaluate('document.querySelector(".interaction-scroll").scrollTop=9999')
  assert abs(browser.evaluate('document.querySelector(".interaction-footer").getBoundingClientRect().top')-before)<1
  tap('[data-form-action="cancel"]')
  browser.until('document.querySelector("#interaction-card").hidden')
  assert commands[-1]["response"]=={"action":"cancel"}
 browser.call("Emulation.setDeviceMetricsOverride",{"width":390,"height":844,"deviceScaleFactor":1,"mobile":True})
 browser.until('innerHeight===844')
 browser.evaluate('(()=>{const f=document.querySelector("#agent-draft");f.focus();f.value="Typing before prompt";f.dispatchEvent(new Event("input",{bubbles:true}))})()')
 set_interaction(interaction("typing-prompt",cancellable=True,questions=[{"id":"free","title":"Free answer","options":[]}]))
 browser.until('document.querySelector("#interaction-card").dataset.interactionId==="typing-prompt"')
 assert browser.evaluate('!document.querySelector("#agent-composer").hidden && document.activeElement.id==="agent-draft" && document.querySelector("#agent-draft").value==="Typing before prompt"')
 tap("#composer-toggle")
 browser.evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))')
 assert browser.evaluate('document.querySelector("#agent-composer").hidden && document.querySelector("#interaction-card").getBoundingClientRect().height<parseFloat(getComputedStyle(document.querySelector("#interaction-card")).maxHeight)')
 tap("[data-interaction-cancel]")
 browser.until('document.querySelector("#interaction-card").hidden')
 assert commands[-1]["response"]=={"cancel":True}
 assert browser.evaluate('!document.querySelector("#agent-composer").hidden && document.querySelector("#agent-draft").value==="Typing before prompt"')
 print("PASS Chrome form constraints and fixed form/confirmation/URL actions, natural short cards, cancellation and uninterrupted conversation drafts",flush=True)
 row["tasks"]=[
  {"id":"foreground","kind":"shell","state":"running","title":"Foreground command","data":{"backgroundConfirmed":False,"itemId":"command"}},
  {"id":"failed","kind":"agent","state":"failed","title":"Past failure"},
  {"id":"done","kind":"shell","state":"completed","title":"Completed background","data":{"backgroundConfirmed":True}},
 ];row["seq"]+=1
 browser.until('document.querySelector("#task-bar").hidden && !document.querySelector("#activity-text").textContent.includes("请查看")')
 browser.evaluate('document.querySelector("[data-open=more]").click()')
 browser.until('Boolean(document.querySelector("#sheet [data-open=tasks]"))')
 browser.evaluate('document.querySelector("#sheet [data-open=tasks]").click()')
 browser.until('document.querySelector("#sheet-title").textContent==="任务记录"')
 assert browser.evaluate('document.querySelector("#sheet").textContent.includes("Past failure")')
 browser.evaluate('document.querySelector("[data-close-sheet]").click()')
 row["tasks"].append({"id":"child-live","kind":"agent","state":"running","title":"Independent child"});row["seq"]+=1
 browser.until('!document.querySelector("#task-bar").hidden && document.querySelector("#task-text").textContent.includes("1 项任务进行中")')
 row["tasks"][-1]["state"]="completed";row["seq"]+=1
 browser.until('document.querySelector("#task-bar").hidden')
 print("PASS Chrome completed/failed/foreground tasks leave activity while history and independent children remain available",flush=True)

 row["notices"]=[{"id":"info","title":"Native info","message":"Completed ordinary notice","severity":"info"}];row["seq"]+=1
 browser.until('!document.querySelector("#toast").hidden && document.querySelector("#toast").textContent==="Completed ordinary notice"')
 assert browser.evaluate('document.querySelector("#native-notice").hidden')
 browser.call("Page.reload")
 browser.until('document.querySelectorAll("#agent-messages>.agent-item").length===4')
 assert browser.evaluate('document.querySelector("#toast").hidden && document.querySelector("#native-notice").hidden')
 row["notices"].append({"id":"warn","title":"Warning","message":"Please review the runtime warning","severity":"warning"});row["seq"]+=1
 browser.until('!document.querySelector("#native-notice").hidden')
 tap("#dismiss-native-notice")
 browser.until('document.querySelector("#native-notice").hidden')
 row["seq"]+=1;time.sleep(.5)
 assert browser.evaluate('document.querySelector("#native-notice").hidden')
 row["notices"][-1]["message"]="Updated runtime warning";row["seq"]+=1
 browser.until('!document.querySelector("#native-notice").hidden && document.querySelector("#native-notice-text").textContent==="Updated runtime warning"')
 browser.until('document.querySelector("#native-notice").hidden')
 row.update(state="running",turnId="turn")
 row["notices"].append({"id":"hook","turnId":"turn","title":"Hook","message":"Hook is running","severity":"info","phase":"running"});row["seq"]+=1
 browser.until('!document.querySelector("#native-notice").hidden && document.querySelector("#native-notice-text").textContent==="Hook is running"')
 row["notices"][-1].update(phase="completed",message="Hook completed");row["seq"]+=1
 browser.until('document.querySelector("#native-notice").hidden')
 row["notices"][-1].update(phase="running",message="Another hook");row["seq"]+=1
 browser.until('!document.querySelector("#native-notice").hidden')
 row.update(state="retrying",activity={"kind":"retrying","message":"API retry in progress"});row["seq"]+=1
 browser.until('!document.querySelector("#agent-activity-detail").hidden')
 row["state"]="idle";row["seq"]+=1
 browser.until('document.querySelector("#native-notice").hidden && document.querySelector("#agent-activity-detail").hidden')
 row["error"]="Historical runtime error";row["seq"]+=1
 browser.until('!document.querySelector("#agent-notice").hidden')
 tap("#dismiss-notice");row["seq"]+=1;time.sleep(.5)
 assert browser.evaluate('document.querySelector("#agent-notice").hidden')
 row["error"]=None;row["activity"]={};row["seq"]+=1
 print("PASS Chrome notices do not replay on refresh, warnings dismiss/expire, progress/retry clears and dismissed errors stay closed",flush=True)

 def async_reply(call,index,title,answer):
  return {"questionItemId":json.dumps(["request_user_input_async",call,index],separators=(",",":")),"question":title,"answer":answer}
 def reply_text(replies):return "<send_user_message_question_reply>\n"+json.dumps(replies)+"\n</send_user_message_question_reply>"
 row["items"].extend([
  item("call-target","assistant","Choose a workspace",id="call-target",questions=[{"title":"Which workspace?"}]),
  item("answer-target","user",reply_text([async_reply("call-target",0,"Which workspace?","D:")])),
  item("answer-orphan","user",reply_text([async_reply("missing-call",0,"Choose target","B <safe>")])),
  item("call-secret","assistant","Enter a secret",id="call-secret",questions=[{"title":"Secret value","secret":True}]),
  item("answer-secret","user",reply_text([async_reply("call-secret",0,"Secret value","must-never-render")])),
 ]);row["seq"]+=1
 browser.until('Boolean(document.querySelector("[data-item=call-target] .question-answer"))')
 assert browser.evaluate('!document.querySelector("[data-item=answer-target]") && !document.querySelector("[data-item=answer-secret]") && !document.querySelector("#agent-messages").textContent.includes("send_user_message_question_reply") && !document.querySelector("#agent-messages").textContent.includes("must-never-render")')
 assert browser.evaluate('document.querySelector("[data-item=call-target] .question-answer summary").textContent.includes("D:") && document.querySelector("[data-item=answer-orphan]").textContent.includes("B <safe>") && !document.querySelector("[data-item=answer-orphan] safe")')
 browser.call("Page.reload")
 browser.until('Boolean(document.querySelector("[data-item=call-secret] .question-answer"))')
 assert browser.evaluate('!document.querySelector("[data-item=answer-target]") && !document.querySelector("#agent-messages").textContent.includes("must-never-render")')
 print("PASS Chrome native async answers fold into questions, missing questions have readable fallback, secrets redact and refresh agrees",flush=True)

 long_command="Write-Output 'preview'\n"+"\n".join("Write-Output 'script line "+str(i)+"'" for i in range(180))
 set_interaction(interaction("long-approval","approval",decisions=[
  {"label":"Approve once","value":"accept"},
  {"label":"Remember rule","value":{"acceptWithExecpolicyAmendment":{"execpolicyAmendment":["powershell","-Command",long_command]}}},
  {"label":"Cancel","value":"cancel"},
 ],context={"command":long_command,"cwd":"D:/isolated","input":{"file_path":"D:/isolated/file.txt","content":"file detail\n"*100}}))
 browser.until('Boolean(document.querySelector("#interaction-card .approval-command-detail"))')
 assert browser.evaluate('!document.querySelector(".approval-command-detail").open && document.querySelector(".interaction-scroll").textContent.includes("后续匹配该规则的命令可自动获准")')
 for width,height in [(1280,900),(760,800),(600,800),(520,800),(390,844),(360,640),(390,450)]:
  browser.call("Emulation.setDeviceMetricsOverride",{"width":width,"height":height,"deviceScaleFactor":1,"mobile":width<760})
  browser.until(f"innerWidth==={width} && innerHeight==={height}")
  browser.evaluate('(async()=>{await new Promise(requestAnimationFrame);await new Promise(requestAnimationFrame);})()')
  geometry=browser.evaluate('(()=>{const rect=id=>{const r=document.getElementById(id).getBoundingClientRect();return {x:r.x,w:r.width,y:r.y,b:r.bottom}};return {messages:rect("agent-messages"),card:rect("interaction-card"),composer:rect(document.querySelector("#agent-composer").hidden?"composer-mode":"agent-composer"),body:rect("conversation"),buttons:[...document.querySelectorAll(".interaction-footer button")].map(b=>{const r=b.getBoundingClientRect();return {top:r.top,bottom:r.bottom,height:r.height,visible:document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)===b}}),overflow:document.documentElement.scrollWidth};})()')
  assert abs(geometry["messages"]["x"]-geometry["card"]["x"])<1.1 and abs(geometry["composer"]["x"]-geometry["card"]["x"])<1.1,(width,geometry)
  assert abs(geometry["messages"]["w"]-geometry["card"]["w"])<1.1 and abs(geometry["composer"]["w"]-geometry["card"]["w"])<1.1,(width,geometry)
  assert geometry["overflow"]<=width and geometry["body"]["b"]-geometry["body"]["y"]>20,(width,geometry)
  assert all(button["visible"] and button["height"]>=44 and button["bottom"]<=geometry["card"]["b"] for button in geometry["buttons"]),(width,geometry)
 assert browser.evaluate('(()=>{const body=document.querySelector(".interaction-scroll").getBoundingClientRect(),reason=document.querySelector(".approval-reason").getBoundingClientRect(),preview=document.querySelector(".approval-command pre").getBoundingClientRect();return reason.top>=body.top && preview.bottom<=body.bottom;})()')
 shot("compact-approval-mobile.png")
 tap(".approval-command-detail>summary")
 browser.until('document.querySelector(".approval-command-detail").open')
 browser.evaluate('document.querySelector(".interaction-scroll").scrollTop=400')
 saved_scroll=browser.evaluate('document.querySelector(".interaction-scroll").scrollTop')
 row["interactions"][0]["detail"]="Updated native approval reason";row["seq"]+=1
 browser.until('document.querySelector("#interaction-card .approval-reason").textContent==="Updated native approval reason"')
 assert browser.evaluate('document.querySelector(".approval-command-detail").open')
 assert abs(browser.evaluate('document.querySelector(".interaction-scroll").scrollTop')-saved_scroll)<1
 assert browser.evaluate('[...document.querySelectorAll(".interaction-footer button")].every(b=>{const r=b.getBoundingClientRect();return document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)===b})')
 tap('[data-interaction-decision="0"]')
 browser.until('document.querySelector("#interaction-card").hidden')
 assert commands[-1]["response"]=={"decision":"accept"}
 print("PASS Chrome shared content column at all breakpoints, long command/rule folding and visible mobile approval actions",flush=True)
 set_interaction(interaction("all-decisions","approval",decisions=[
  {"label":"批准一次","value":"accept"},{"label":"本会话允许","value":"acceptForSession"},
  {"label":"允许并记住命令规则","value":{"acceptWithExecpolicyAmendment":{"execpolicyAmendment":["powershell","-Command",long_command]}}},
  {"label":"拒绝此操作","value":"decline"},{"label":"取消本次请求","value":"cancel"},
 ],context={"command":long_command}))
 browser.until('document.querySelectorAll("#interaction-card .interaction-footer button").length===5')
 assert browser.evaluate('(()=>{const card=document.querySelector("#interaction-card").getBoundingClientRect(),footer=document.querySelector(".interaction-footer").getBoundingClientRect();return footer.bottom<=card.bottom && document.querySelector("#conversation").clientHeight>20;})()')
 tap('[data-interaction-decision="4"]')
 browser.until('document.querySelector("#interaction-card").hidden')
 assert commands[-1]["response"]=={"decision":"cancel"}
 print("PASS Chrome all five native decisions remain reachable in a short viewport",flush=True)
 set_block()
 row["interactions"]=[interaction("old-async","asyncQuestion",False,questions=[{"id":"q","title":"Stale question","options":[]}])];row["seq"]+=1
 browser.until('!document.querySelector("#blocked-card").hidden && document.querySelector("#blocked-card").textContent.includes("没有可用的继续确认")')
 assert browser.evaluate('document.querySelector("#interaction-card").hidden')
 assert browser.evaluate('document.querySelector("#composer").hidden && !document.querySelector("[data-block-continue]") && document.querySelector("#model-button").disabled && document.querySelector("#policy-button").disabled')
 assert browser.evaluate('!document.body.innerText.includes("等待电脑端处理")')
 tap('#blocked-card [data-open="sessions"]')
 browser.until('!document.querySelector("#sheet-layer").hidden && document.querySelector("#sheet-title").textContent==="会话"')
 browser.evaluate('document.querySelector("[data-close-sheet]").click()')
 set_block({"detailedExplanation":"Explanation only","reviewTarget":"opaque"},"review-incomplete")
 browser.until('Boolean(document.querySelector(".block-findings")) && !document.querySelector("[data-block-continue]")')
 print("PASS Chrome real safety error, terminal input disabled, no invented continuation and session switch",flush=True)
 native={"detailedExplanation":"Detected action "+("<unsafe>"+("x"*160)+"</unsafe>\n")*100,"steer":{"message":"Continue only within the requested scope.\nDo not delete user files."},"reviewTarget":"opaque"}
 set_block(native,"review-1")
 browser.until('Boolean(document.querySelector("[data-block-acknowledge]"))')
 assert browser.evaluate('document.querySelector("[data-block-continue]").disabled && !document.querySelector(".block-findings").open && !document.querySelector(".block-explanation unsafe")')
 for width,height in [(360,640),(390,450),(390,844)]:
  browser.call("Emulation.setDeviceMetricsOverride",{"width":width,"height":height,"deviceScaleFactor":1,"mobile":True})
  browser.until(f"innerWidth==={width} && innerHeight==={height}")
  tap(".block-findings>summary")
  browser.until('document.querySelector(".block-findings").open')
  assert browser.evaluate(f'document.documentElement.scrollWidth<={width} && document.querySelector("#blocked-card").getBoundingClientRect().bottom<={height} && document.querySelector("#conversation").clientHeight>20')
  assert browser.evaluate('document.querySelector(".block-actions button").getBoundingClientRect().height>=44')
  tap(".block-findings>summary")
  browser.until('!document.querySelector(".block-findings").open')
 tap(".block-findings>summary");tap(".block-acknowledge")
 browser.until('!document.querySelector("[data-block-continue]").disabled')
 row["seq"]+=1
 time.sleep(.45)
 assert browser.evaluate('document.querySelector("[data-block-acknowledge]").checked')
 set_block({**native,"steer":{"message":"Updated native continuation instruction."}},"review-2")
 browser.until('document.querySelector(".block-steer").textContent==="Updated native continuation instruction."')
 assert browser.evaluate('!document.querySelector("[data-block-acknowledge]").checked && !document.querySelector(".block-findings").open && document.querySelector("[data-block-continue]").disabled')
 tap(".block-findings>summary");tap(".block-acknowledge")
 browser.call("Page.reload")
 browser.until('Boolean(document.querySelector("[data-block-acknowledge]"))')
 assert browser.evaluate('!document.querySelector("[data-block-acknowledge]").checked && document.querySelector("[data-block-continue]").disabled')
 row["allowControl"]=False;row["seq"]+=1
 browser.until('document.querySelector("[data-block-acknowledge]").disabled')
 row["allowControl"]=True;row["seq"]+=1
 browser.until('!document.querySelector("[data-block-acknowledge]").disabled')
 tap(".block-findings>summary");tap(".block-acknowledge")
 browser.until('!document.querySelector("[data-block-continue]").disabled')
 shot("safety-review-mobile.png")
 count=len(commands)
 browser.evaluate('const b=document.querySelector("[data-block-continue]");b.click();b.click()')
 browser.until('document.querySelector("#blocked-card").hidden && !document.querySelector("#composer").hidden')
 assert len(commands)==count+1,commands[count:]
 assert commands[-1]["action"]=="continueBlocked" and commands[-1]["turnId"]=="turn" and commands[-1]["reviewId"]=="review-2"
 assert "text" not in commands[-1] and "message" not in commands[-1]
 print("PASS Chrome mobile touch review, long material, short viewport, readonly, refresh, stale confirmation and one native continuation",flush=True)
 browser.evaluate('document.querySelector("#agent-draft").value="draft for original session";document.querySelector("#agent-draft").dispatchEvent(new Event("input"));true')
 original_session=row["sessionId"]
 row.update(sessionId="resumed-session",state="idle",turnId="",activity={},interactions=[],items=[item("restored","user","restored history")],metadata={"history":{"hasMore":True,"loaded":1}});row["seq"]+=1
 browser.until('document.querySelector("#agent-messages").textContent.includes("restored history") && document.querySelector("#agent-draft").value===""')
 browser.until('!document.querySelector("#history-status").hidden && document.querySelector("#history-status").textContent.includes("1")')
 browser.evaluate('document.querySelector("#agent-draft").value="input for resumed session";document.querySelector("#agent-draft").dispatchEvent(new Event("input"));document.querySelector("#agent-composer").requestSubmit();true')
 browser.until('document.querySelector("#agent-draft").value===""')
 assert commands[-1]["sessionId"]=="resumed-session" and commands[-1]["text"]=="input for resumed session"
 row.update(sessionId=original_session,items=[],metadata={});row["seq"]+=1
 browser.until('document.querySelector("#agent-draft").value==="draft for original session" && document.querySelector("#history-status").hidden')
 browser.call("Page.reload")
 browser.until('document.querySelector("#agent-draft").value==="draft for original session" && !document.querySelector("#agent-draft").disabled')
 print("PASS Chrome native session replacement restores the right history, separates drafts and sends the current native identity",flush=True)
except Exception:
 if browser:
  shot("failure.png")
  print("Failure layout: "+str(browser.evaluate('(()=>{const n=document.querySelector(".block-findings>summary"),r=n?.getBoundingClientRect();return {viewport:[innerWidth,innerHeight,visualViewport?.width,visualViewport?.height],target:r?{x:r.x,y:r.y,w:r.width,h:r.height}:null,hit:r?document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)?.outerHTML:null};})()')),flush=True)
 raise
finally:
 if browser:
  try:browser.call("Browser.close")
  except Exception:pass
  browser.ws.close()
 if chrome:
  try:chrome.wait(8)
  except subprocess.TimeoutExpired:chrome.kill();chrome.wait()
 if log:log.close()
 server.shutdown();server.server_close()
 if args.keep_artifacts:print("Artifacts: "+str(root),flush=True)
 else:
  assert root.parent==(workspace/".tmp") and root.name.startswith("agent-rendering-")
  for attempt in range(5):
   try:shutil.rmtree(root);break
   except PermissionError:
    if attempt==4:raise
    time.sleep(.5)
  assert not root.exists(),str(root)
