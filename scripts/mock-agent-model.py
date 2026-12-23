import os,sys,json,pathlib,threading,time,subprocess,uuid,gzip,zlib,traceback,re
from http.server import ThreadingHTTPServer,BaseHTTPRequestHandler
sys.stdout.reconfigure(encoding="utf-8")
ROOT=pathlib.Path(sys.argv[1]).resolve()
REQUESTS=[];HOLD=threading.Event();ATTEMPTS={};AGY_TOOLS=set();FEISHU_EVENTS=[];FEISHU_FAIL_CREATE=False
class Handler(BaseHTTPRequestHandler):
 def log_message(self,*args):pass
 def do_CONNECT(self):self.send_error(403)
 def do_GET(self):
  if self.path.startswith(("http://","https://")):self.send_error(403);return
  if self.path=="/feishu-probe":return self.reply({"events":FEISHU_EVENTS})
  if self.path=="/feishu-probe/fail-create":
   global FEISHU_FAIL_CREATE
   FEISHU_FAIL_CREATE=True
   return self.reply({"code":0})
  if self.path=="/shutdown":threading.Thread(target=self.server.shutdown,daemon=True).start()
  if self.path=="/hold/release":HOLD.set()
  if self.path=="/hold/reset":HOLD.clear()
  self.reply({"data":[]})
 def reply(self,value):
  raw=json.dumps(value).encode();self.send_response(getattr(self,"reply_status",200));self.send_header("Content-Type","application/json");self.send_header("Content-Length",str(len(raw)));self.end_headers();self.wfile.write(raw)
 def do_POST(self):
  if self.path.startswith(("http://","https://")):self.send_error(403);return
  raw=self.rfile.read(int(self.headers.get("Content-Length","0")))
  if self.headers.get("Content-Encoding")=="gzip":raw=gzip.decompress(raw)
  elif self.headers.get("Content-Encoding")=="deflate":raw=zlib.decompress(raw)
  body=json.loads(raw)
  if self.path.startswith(("/open-apis/", "/callback/ws/endpoint")):return self.feishu(body)
  REQUESTS.append(body)
  (ROOT/"mock-requests.json").write_text(json.dumps(REQUESTS,ensure_ascii=False,indent=2),encoding="utf8")
  if ":countTokens" in self.path:return self.reply({"totalTokens":25})
  if "generatecontent" in self.path.lower():return self.antigravity(body)
  # 仅本地模拟网络错误，不连接任何实际网关。
  serialized=json.dumps(body)
  retry=re.findall(r"RETRY_[A-Z]+|FAIL_[A-Z]+",serialized)
  if retry:
   marker=retry[-1];ATTEMPTS[marker]=ATTEMPTS.get(marker,0)+1
   if marker.startswith("FAIL_") or ATTEMPTS[marker]<=2:
    if "messages" not in body:
     self.send_response(200);self.send_header("Content-Type","text/event-stream");self.send_header("Connection","close");self.end_headers()
     self.wfile.write(b'event: response.created\ndata: {"type":"response.created","response":{"id":"retry","status":"in_progress","output":[]}}\n\n')
     self.wfile.flush();self.close_connection=True
     return
    self.reply_status=500
    return self.reply({"type":"error","error":{"type":"api_error","message":"STERM isolated retry fixture"}})
  if "/count_tokens" in self.path:return self.reply({"input_tokens":25})
  if "/messages" in self.path:return self.claude(body)
  return self.codex(body)
 def feishu(self,body):
  global FEISHU_FAIL_CREATE
  result={"code":0}
  if self.path.endswith("/tenant_access_token/internal"):
   return self.reply({"code":0,"tenant_access_token":"fixture-token","expire":7200})
  if self.path=="/callback/ws/endpoint":return self.reply({"code":99990001})
  if self.path=="/open-apis/cardkit/v1/cards":
   if FEISHU_FAIL_CREATE:
    FEISHU_FAIL_CREATE=False
    result["code"]=99990001
   else:result["data"]={"card_id":str(10000+len(FEISHU_EVENTS))}
  elif self.path.startswith("/open-apis/im/v1/messages"):
   result["data"]={"message_id":"om_fixture_"+str(len(FEISHU_EVENTS)),"thread_id":"omt_fixture"}
  FEISHU_EVENTS.append({"path":self.path,"method":self.command,"body":body,"code":result["code"],"data":result.get("data",{})})
  return self.reply(result)
 def do_PUT(self):
  if not self.path.startswith("/open-apis/cardkit/v1/cards/"):self.send_error(404);return
  self.feishu(json.loads(self.rfile.read(int(self.headers.get("Content-Length","0")))))
 do_PATCH=do_PUT
 def antigravity(self,body):
  prompt=""
  for content in reversed(body.get("contents",[])):
   if content.get("role")=="user":
    prompt=" ".join(part.get("text","") for part in content.get("parts",[]));break
  parts=[{"text":"STERM_AGY_REPLY"}]
  # 标题生成也使用 Gemini 端点，只有当前主回合的原生工具请求需要模拟交互。
  tools={decl.get("name") for group in body.get("tools",[]) for decl in group.get("functionDeclarations",[])}
  for marker,filename in (("STERM_AGY_PERMISSION_ALLOW","agy-permission-allowed.txt"),("STERM_AGY_PERMISSION","agy-permission.txt")):
   if marker in prompt and "write_file" in tools and marker not in AGY_TOOLS:
    AGY_TOOLS.add(marker)
    parts=[{"functionCall":{"name":"write_file","args":{"Path":str(ROOT/"workspace"/filename),"Content":"isolated fixture"}}}]
    break
  if "STERM_AGY_QUESTION" in prompt and "ask_question" in tools and "question" not in AGY_TOOLS:
   AGY_TOOLS.add("question")
   parts=[{"functionCall":{"name":"ask_question","args":{"questions":[{"question":"Choose color","options":["Blue","Green"]}]}}}]
  value={"candidates":[{"content":{"role":"model","parts":parts},"index":0,"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":25,"candidatesTokenCount":5,"totalTokenCount":30}}
  if "streamgeneratecontent" not in self.path.lower():return self.reply(value)
  self.send_response(200);self.send_header("Content-Type","text/event-stream");self.send_header("Connection","close");self.end_headers()
  delay=.5
  if tools:
   if "STERM_AGY_FEISHU_FAST" in prompt:delay=.02
   elif "STERM_AGY_FEISHU_SLOW" in prompt:delay=3
   elif "STERM_AGY_STOP_HOLD" in prompt:delay=5
  time.sleep(delay)
  try:self.wfile.write(("data: "+json.dumps(value)+"\n\n").encode());self.wfile.flush()
  except (BrokenPipeError,ConnectionResetError,ConnectionAbortedError):pass
 def claude(self,body):
  messages=body.get("messages",[]);last=-1;text=""
  for i,m in enumerate(messages):
   if m.get("role")!="user":continue
   c=m.get("content",[]);t=c if isinstance(c,str) else " ".join(x.get("text","") for x in c if x.get("type")=="text")
   found=re.findall("(?:APPROVAL|QUESTION|SUBAGENT|BACKGROUND|CHILD|LONG|WEB|LOCAL|RETRY|FAIL)_[A-Z_]+",t)
   if found:last=i;text=found[-1]
  tool_done=any(c.get("type")=="tool_result" for m in messages[last+1:] for c in (m.get("content",[]) if isinstance(m.get("content",[]),list) else []))
  tool=(text.startswith("APPROVAL_") or text.startswith("QUESTION_") or text.startswith("SUBAGENT_") or text.startswith("BACKGROUND_")) and not tool_done
  model=body.get("model","claude-sonnet-4-6");msgid="msg_"+uuid.uuid4().hex
  if not body.get("stream",False):return self.reply({"id":msgid,"type":"message","role":"assistant","model":model,"content":[{"type":"text","text":"OK"}],"stop_reason":"end_turn","usage":{"input_tokens":25,"output_tokens":5}})
  self.send_response(200);self.send_header("Content-Type","text/event-stream");self.end_headers()
  def emit(kind,**data):
   self.wfile.write(("event: "+kind+"\ndata: "+json.dumps({"type":kind,**data})+"\n\n").encode());self.wfile.flush()
  try:
   emit("message_start",message={"id":msgid,"type":"message","role":"assistant","model":model,"content":[],"stop_reason":None,"stop_sequence":None,"usage":{"input_tokens":25,"output_tokens":0}})
   if tool:
    question=text.startswith("QUESTION_")
    child=text.startswith("SUBAGENT_")
    name="Bash" if text.startswith("BACKGROUND_") else "Agent" if child else "AskUserQuestion" if question else "Write"
    arguments={"description":"Isolated child task","prompt":"CHILD_CLAUDE"} if child else {"questions":[{"question":"Choose deployment target?","header":"Target","multiSelect":False,"options":[{"label":"A","description":"Alpha"},{"label":"B","description":"Beta"}]},{"question":"Choose optional features?","header":"Features","multiSelect":True,"options":[{"label":"X","description":"First"},{"label":"Y","description":"Second"}]}]} if question else {"file_path":str(ROOT/"workspace"/(text+".txt")),"content":"isolated "+uuid.uuid4().hex}
    if text.startswith("BACKGROUND_"):arguments={"command":"sleep 5; echo STERM_BACKGROUND_DONE","description":"Isolated background command","run_in_background":True}
    item={"type":"tool_use","id":"call_"+uuid.uuid4().hex,"name":name,"input":{}}
    emit("content_block_start",index=0,content_block=item)
    emit("content_block_delta",index=0,delta={"type":"input_json_delta","partial_json":json.dumps(arguments)})
   else:
    emit("content_block_start",index=0,content_block={"type":"text","text":""})
    emit("content_block_delta",index=0,delta={"type":"text_delta","text":"STERM_CLAUDE_A "})
    if text.startswith("LONG_") or text.startswith("CHILD_"):HOLD.wait(20)
    time.sleep(.25)
    emit("content_block_delta",index=0,delta={"type":"text_delta","text":"STERM_CLAUDE_B"})
   emit("content_block_stop",index=0)
   emit("message_delta",delta={"stop_reason":"tool_use" if tool else "end_turn","stop_sequence":None},usage={"output_tokens":10})
   emit("message_stop")
  except (BrokenPipeError,ConnectionResetError,ConnectionAbortedError):pass
 def codex(self,body):
  texts=[]
  for item in body.get("input",[]):
   if item.get("role")=="user":
    c=item.get("content",[]);texts.append(c if isinstance(c,str) else "".join(p.get("text","") for p in c if isinstance(p,dict)))
  last=texts[-1] if texts else ""
  title_request="title" in body.get("text",{}).get("format",{}).get("schema",{}).get("properties",{})
  last_user=max((i for i,x in enumerate(body.get("input",[])) if x.get("role")=="user"),default=-1)
  tool=not title_request and any(marker in last for marker in ["APPROVAL_","QUESTION_","ASYNC_","SUBAGENT_","BACKGROUND_"]) and not any(x.get("type")=="function_call_output" for x in body.get("input",[])[last_user+1:])
  msgid="msg_"+uuid.uuid4().hex
  response={"id":"resp_"+uuid.uuid4().hex,"object":"response","created_at":int(time.time()),"status":"in_progress","model":body.get("model","probe"),"output":[]}
  self.send_response(200);self.send_header("Content-Type","text/event-stream");self.end_headers()
  def emit(kind,**values):
   data={"type":kind,**values};self.wfile.write(("event: "+kind+"\ndata: "+json.dumps(data)+"\n\n").encode());self.wfile.flush()
  try:
   emit("response.created",response=response)
   if last in ["SAFETY_REVIEW","SAFETY_STOP"]:
    error={"code":"misalignment_policy_violation","message":"This request was blocked by our safety systems. Reason: Potentially unintended activity."}
    if last=="SAFETY_REVIEW":
     error["misalignment"]={"error_type":"unsafe_activity","detailed_explanation":"This isolated test detected an action outside the requested scope. Continue only after reviewing the requested limit.","steer":{"message":"Continue only within the requested scope. Do not change any files."},"review_target":"sterm-isolated-block"}
    emit("response.failed",response={**response,"status":"failed","error":error})
    return
   if tool:
    if "BACKGROUND_" in last:
     toolname="exec_command";args={"cmd":"Start-Sleep -Seconds 5; Write-Output STERM_BACKGROUND_DONE" if os.name=="nt" else "sleep 5; echo STERM_BACKGROUND_DONE","yield_time_ms":1000,"max_output_tokens":200}
    elif "SUBAGENT_" in last:
     toolname="spawn_agent";args={"message":"CHILD_CODEX"}
    elif "ASYNC_" in last:
     toolname="send_message_to_user_async";args={"message":"STERM_ASYNC_NOTICE: please review this update while work continues"}
    elif "QUESTION_" in last:
     toolname="request_user_input";args={"questions":[{"id":"target","header":"Target","question":"Choose deployment target?","options":[{"label":"A","description":"Alpha"},{"label":"B","description":"Beta"}]}]}
    else:
     toolname="exec_command";args={"cmd":"Write-Output STERM_APPROVAL" if os.name=="nt" else "echo STERM_APPROVAL","sandbox_permissions":"require_escalated","justification":"Isolated shared approval verification"}
    item={"id":msgid,"type":"function_call","call_id":"call_"+uuid.uuid4().hex,"name":toolname,"arguments":json.dumps(args),"status":"completed"}
    if toolname=="spawn_agent":item["namespace"]="multi_agent_v1"
    emit("response.output_item.added",output_index=0,item={**item,"arguments":""})
    emit("response.function_call_arguments.delta",item_id=msgid,output_index=0,delta=item["arguments"])
    emit("response.function_call_arguments.done",item_id=msgid,output_index=0,arguments=item["arguments"])
    emit("response.output_item.done",output_index=0,item=item)
   else:
    item={"id":msgid,"type":"message","status":"in_progress","role":"assistant","content":[]}
    emit("response.output_item.added",output_index=0,item=item)
    emit("response.content_part.added",item_id=msgid,output_index=0,content_index=0,part={"type":"output_text","text":"","annotations":[]})
    first=json.dumps({"title":last.rsplit("User prompt:",1)[-1].strip()[:36] or "Isolated Codex task"}) if title_request else "STERM_CODEX_A "
    second="" if title_request else "STERM_CODEX_B"
    emit("response.output_text.delta",item_id=msgid,output_index=0,content_index=0,delta=first)
    if not title_request and ("LONG_" in last or "ASYNC_" in last or "CHILD_" in last):HOLD.wait(20)
    time.sleep(.25)
    emit("response.output_text.delta",item_id=msgid,output_index=0,content_index=0,delta=second)
    item={**item,"status":"completed","content":[{"type":"output_text","text":first+second,"annotations":[]}]}
    emit("response.output_text.done",item_id=msgid,output_index=0,content_index=0,text=first+second)
    emit("response.output_item.done",output_index=0,item=item)
   emit("response.completed",response={**response,"status":"completed","output":[item],"usage":{"input_tokens":25,"output_tokens":10,"total_tokens":35}})
  except (BrokenPipeError,ConnectionResetError,ConnectionAbortedError):pass
server=ThreadingHTTPServer(("127.0.0.1",0),Handler);server.daemon_threads=True
endpoint=f"http://127.0.0.1:{server.server_port}"
(ROOT/"mock-endpoint.json").write_text(json.dumps({"endpoint":endpoint,"pid":os.getpid()}),encoding="utf8")
print(endpoint,flush=True)
server.serve_forever()
