import assert from "node:assert/strict";
import test from "node:test";
import { readFile } from "node:fs/promises";

// 同一公开 Mod 脚本通过模拟 $ API 驱动，验证请求协议，不复制实现。
async function modHarness(messages=[],config={}) {
  const source = await readFile("integrations/claude-mod/hooks/register.js","utf8");
  const module = await import("data:text/javascript;base64,"+Buffer.from("const CONFIG="+JSON.stringify({url:"http://bridge",...config})+";\n"+source+"\n//"+Math.random()).toString("base64"));
  const hooks=new Map(),events=[],batches=[],timers=[],waiting=[],commands=[];
  const $={
    session:{id:async()=>"session",model:async()=>"mock",messages:async()=>messages},
    config:{list:async()=>[{key:"model",options:["mock"]}]},
    agent:{list:async()=>[]},env:{get:async()=>"isolated"},
    clock:{every:(_,cb)=>{timers.push(cb);return{cancel(){}}}},
    http:{fetch:async(url,init={})=>{
      if(url.endsWith("/event")){const batch=JSON.parse(init.body);batches.push(batch);events.push(...batch.events);return{status:200,text:"{}"}}
      if(url.includes("/wait/")) return new Promise(resolve=>waiting.push(resolve));
      if(url.endsWith("/poll"))return{status:200,text:JSON.stringify({commands:commands.splice(0)})};
      return{status:200,text:"{}"};
    }}
  };
  module.register((name,fn)=>hooks.set(name,fn));
  const invoke=(name,e={},fn=async()=>({}))=>{
    const abort=new AbortController();Object.assign(fn,{signal:abort.signal,origin:{plugin:"engine"}});
    return {result:hooks.get(name)($,e,fn),abort};
  };
  await invoke("session.start").result;
  await invoke("turn.start",{turnId:"turn"}).result;
  const flush=async()=>{for(const timer of timers)timer();await new Promise(resolve=>setImmediate(resolve));};
  return{$,events,batches,waiting,commands,hooks,invoke,flush};
}

test("Linux Claude restores history from its native API and leaves approvals in the terminal",async()=>{
  const harness=await modHarness([{role:"assistant",content:[{type:"text",text:"Linux previous answer"}]}],{remoteHistory:true,readOnly:true});
  await harness.invoke("classic.SessionStart",{session_id:"session",transcript_path:"/home/test-user/.claude/projects/work/session.jsonl"}).result;
  await harness.flush();
  assert(harness.events.some(event=>event.type==="items"&&event.items.some(item=>item.text==="Linux previous answer")));
  let native=0;
  await harness.invoke("classic.PermissionRequest",{tool_name:"Write",tool_input:{}},async()=>{native++;return{}}).result;
  await harness.invoke("classic.Elicitation",{},async()=>{native++;return{}}).result;
  assert.equal(native,2);assert.equal(harness.waiting.length,0);
});

test("Claude AskUserQuestion uses the full question as answer key and supports multiple selections",async()=>{
  const h=await modHarness();
  const question={tool_name:"AskUserQuestion",tool_input:{questions:[{question:"Which target?",header:"Target",options:[{label:"A"},{label:"B"}]},{question:"Which features?",header:"Features",multiSelect:true,options:[{label:"X"},{label:"Y"}]}]}};
  const pending=h.invoke("classic.PermissionRequest",question);
  await h.flush();
  const card=h.events.find(e=>e.type==="interaction").interaction;
  assert.equal(card.kind,"question");assert.equal(card.data.questions[1].multiSelect,true);
  assert.equal(h.waiting.length,1);
  h.waiting.shift()({status:200,text:JSON.stringify({command:{id:"reply",response:{answers:{"0":["B"],"1":["X","Y"]}}}})});
  const result=await pending.result;
  assert.deepEqual(result,{decision:{behavior:"allow",updatedInput:{...question.tool_input,answers:{"Which target?":"B","Which features?":"X, Y"}}}});
  await h.invoke("turn.complete",{turnId:"turn",reason:"answer"}).result;await h.flush();
  assert(h.events.some(e=>e.type==="resolved"&&e.id===card.id));
});

test("Claude native cancellation removes pending requests and blocks a late web answer",async()=>{
  const h=await modHarness();let fallback=0;
  const pending=h.invoke("classic.PermissionRequest",{tool_name:"Write",tool_input:{file_path:"isolated"}},async()=>{fallback++;return{}});
  await h.flush();const card=h.events.find(e=>e.type==="interaction").interaction;
  pending.abort.abort();await h.flush();
  assert(h.events.some(e=>e.type==="resolved"&&e.id===card.id));
  h.waiting.shift()({status:200,text:JSON.stringify({command:{id:"late",response:{decision:"allow"}}})});
  await pending.result;assert.equal(fallback,1);
});

test("Claude hook remains pending beyond ten seconds by awaiting bridge HTTP", {timeout:16000},async()=>{
  const h=await modHarness();const pending=h.invoke("classic.PermissionRequest",{tool_name:"AskUserQuestion",tool_input:{questions:[{question:"Continue?",options:[{label:"Yes"}]}]}});
  await h.flush();await new Promise(resolve=>setTimeout(resolve,10500));
  assert.equal(h.waiting.length,1);
  h.waiting.shift()({status:200,text:JSON.stringify({command:{id:"later",response:{answers:{"0":["Yes"]}}}})});
  const answer=await pending.result;assert.equal(answer.decision.updatedInput.answers["Continue?"],"Yes");
});

test("Claude child elicitation and failure keep their source without changing the main activity",async()=>{
  const h=await modHarness();
  await h.invoke("turn.start",{agentId:"child",turnId:"child-turn"}).result;
  const pending=h.invoke("classic.Elicitation",{agent_id:"child",elicitation_id:"native-form",mode:"form",message:"Choose",requested_schema:{type:"object",properties:{name:{type:"string"}}}});
  await h.flush();
  const card=h.events.find(e=>e.type==="interaction").interaction;
  assert.equal(card.agentId,"child");assert.equal(card.turnId,"child-turn");assert.equal(card.kind,"form");
  h.waiting.shift()({status:200,text:JSON.stringify({command:{id:"answer",response:{action:"accept",content:{name:"A"}}}})});
  assert.deepEqual(await pending.result,{action:"accept",content:{name:"A"}});
  await h.invoke("classic.StopFailure",{agent_id:"child",error:"child error"}).result;await h.flush();
  assert(h.events.some(e=>e.type==="task"&&e.task.id==="child"&&e.task.state==="failed"));
  assert(!h.events.some(e=>e.type==="activity"&&e.value.kind==="failed"));
});

test("Claude streams ordered blocks, native tool arguments and duration without regrouping on completion",async()=>{
  const h=await modHarness();
  async function* chunks(){yield{kind:"text",index:0,text:"before"};yield{kind:"thinking",index:1,text:"thought"};yield{kind:"tool",index:2,id:"native-tool",name:"Bash"};yield{kind:"input",index:2,json:'{"command":"echo hello"}'};yield{kind:"stop"};return{};}
  const stream=h.invoke("turn.step",{turnId:"turn",index:0},()=>{const stream=chunks();stream.result=Promise.resolve({});return stream;}).result;
  for await(const _ of stream){}
  await h.invoke("tool.call",{tool:"Bash",tool_use_id:"native-tool",command:"echo hello"},async event=>{
    await h.invoke("classic.PreToolUse",event).result;
    return{result:{stdout:"hello"}};
  }).result;
  await h.invoke("turn.complete",{turnId:"turn",reason:"answer",durationMs:12450,usage:{inputTokens:20,outputTokens:5}}).result;
  await h.flush();
  const items=new Map();for(const event of h.events)if(event.type==="upsert")items.set(event.item.id,event.item);
  assert.deepEqual([...items.values()].map(item=>item.kind),["assistant","thinking","tool"]);
  const tool=items.get("native-tool");assert.equal(tool.data.input.command,"echo hello");assert.equal(tool.text,"hello");assert.equal(tool.status,"completed");
  assert.equal(h.events.filter(event=>event.type==="turn").at(-1).value.durationMs,12450);
  assert.equal(h.events.filter(event=>event.type==="items").length,1,"completion replaced the ordered live transcript");
});

test("Claude history keeps interleaved blocks and plain string tool results readable",async()=>{
  const h=await modHarness([{role:"assistant",content:[{type:"text",text:"before"},{type:"thinking",thinking:"thought"},{type:"tool_use",id:"native",name:"Bash",input:{command:"echo one"}}]},{role:"user",content:[{type:"tool_result",tool_use_id:"native",content:"native output"}]},{role:"assistant",content:"after"}]);
  await h.flush();const items=h.events.find(event=>event.type==="items").items;
  assert.deepEqual(items.map(item=>item.kind),["assistant","thinking","tool","assistant"]);assert.equal(items[2].text,"native output");
});

test("Claude history hides injected system reminders while retaining the real user text",async()=>{
  const reminderOne="<system-reminder>\nProject instructions and environment context.\n</system-reminder>";
  const reminderTwo="<system-reminder>\nAdditional tool and skill context.\n</system-reminder>";
  const h=await modHarness([{role:"user",content:[{type:"text",text:reminderOne},{type:"text",text:reminderTwo},{type:"text",text:"真实用户输入"}]}]);
  await h.flush();
  const items=h.events.find(event=>event.type==="items").items;
  assert.deepEqual(items.map(item=>item.text),["真实用户输入"]);
  assert(!items.some(item=>item.text.includes("system-reminder")));
});

test("Claude only native task notifications complete an observed background task",async()=>{
  const h=await modHarness();
  await h.invoke("tool.call",{tool:"Bash",tool_use_id:"bg",command:"sleep",run_in_background:true},async()=>({result:{backgroundTaskId:"job"}})).result;
  const prompt="<task-notification><task-id>job</task-id><status>completed</status><summary>Done</summary></task-notification>";
  await h.invoke("classic.UserPromptSubmit",{prompt,source:"user"}).result;await h.flush();
  assert.equal(h.events.filter(e=>e.type==="task").at(-1).task.state,"running");
  await h.invoke("prompt.submit",{text:prompt,origin:{kind:"task-notification"}}).result;
  await h.invoke("classic.UserPromptSubmit",{prompt}).result;await h.flush();
  const task=h.events.filter(e=>e.type==="task").at(-1).task;
  assert.equal(task.state,"completed");assert.equal(task.message,"Done");assert(task.data.completedAtMs);
});

test("Claude background work survives parent completion and session replacement removes old content",async()=>{
  const h=await modHarness();
  await h.invoke("tool.call",{tool:"Bash",tool_use_id:"shell",command:"long command",run_in_background:true},async()=>({result:{backgroundTaskId:"job-1",stdout:"started"}})).result;
  await h.invoke("turn.complete",{turnId:"turn",reason:"answer",durationMs:500}).result;await h.flush();
  assert.equal(h.events.filter(event=>event.type==="task"&&event.task.kind==="shell").at(-1).task.state,"running");
  await h.invoke("tool.call",{tool:"TaskOutput",tool_use_id:"read-job",task_id:"job-1"},async()=>({result:{status:"completed",stdout:"finished"}})).result;await h.flush();
  const task=h.events.filter(event=>event.type==="task"&&event.task.kind==="shell").at(-1).task;
  assert.equal(task.state,"completed");assert.equal(task.message,"finished");assert(task.data.completedAtMs);
  h.$.session.id=async()=>"replacement";
  await h.invoke("turn.start",{turnId:"new-turn"}).result;
  await h.flush();await h.flush();
  const ready=h.events.findLastIndex(event=>event.type==="ready");
  assert(ready>=0);assert.deepEqual(h.events.slice(ready).find(event=>event.type==="items").items,[]);
});

test("Claude detects an idle resume before dispatch and restores the selected history",async()=>{
  const h=await modHarness([{role:"user",content:"first session"}]);
  await h.invoke("turn.complete",{turnId:"turn",reason:"answer"}).result;await h.flush();
  h.$.session.id=async()=>"resumed";
  h.$.session.messages=async()=>[{role:"user",content:"resumed history"}];
  const submitted=[];h.$.prompt={submit:async command=>{submitted.push(command.text);return{}}};
  h.commands.push({id:"stale",sessionId:"session",action:"sendText",text:"wrong session"},{id:"current",sessionId:"resumed",action:"sendText",text:"right session"});
  await h.flush();await h.flush();
  assert.deepEqual(submitted,["right session"]);
  const resumed=h.batches.filter(batch=>batch.sessionId==="resumed");
  assert(resumed.some(batch=>batch.previousSessionId==="session"&&batch.events.some(event=>event.type==="ready")));
  assert(resumed.flatMap(batch=>batch.events).some(event=>event.type==="items"&&event.items[0]?.text==="resumed history"));
});

test("Claude cancels a claimed web input when the native session changes during the claim",async()=>{
  const h=await modHarness();await h.flush();
  let claim;const original=h.$.http.fetch;
  h.$.http.fetch=async(url,init)=>url.endsWith("/claim")?new Promise(resolve=>{claim=resolve}):original(url,init);
  const submitted=[];h.$.prompt={submit:async command=>{submitted.push(command.text);return{}}};
  h.commands.push({id:"old-command",sessionId:"session",action:"sendText",text:"do not send"});
  await h.flush();assert(claim);
  h.$.session.id=async()=>"new-session";
  await h.invoke("turn.start",{turnId:"new-turn"}).result;
  claim({status:200,text:"{}"});await h.flush();await h.flush();
  assert.deepEqual(submitted,[]);
});

test("Claude clear and resume recover after session.end without another session.start hook",async()=>{
  const h=await modHarness();await h.flush();
  await h.invoke("session.end").result;await h.flush();
  h.$.session.id=async()=>"after-clear";h.$.session.messages=async()=>[{role:"user",content:"selected history"}];
  await h.invoke("classic.SessionStart",{source:"clear"}).result;await h.flush();
  const current=h.batches.filter(batch=>batch.sessionId==="after-clear").flatMap(batch=>batch.events);
  assert(current.some(event=>event.type==="ready"&&event.sessionId==="after-clear"));
  assert(current.some(event=>event.type==="state"&&event.state==="idle"));
  assert(current.some(event=>event.type==="items"&&event.items[0].text==="selected history"));
});

test("Claude rapid session replacement recovers a rejected identity transition without replaying old work",async()=>{
  const h=await modHarness();await h.flush();
  const original=h.$.http.fetch;let reject=true;
  h.$.http.fetch=async(url,init)=>{
    if(url.endsWith("/identity"))return{status:200,text:JSON.stringify({sessionId:"actual-hub-session"})};
    if(url.endsWith("/event")&&reject&&JSON.parse(init.body).sessionId==="latest"){reject=false;return{status:409,text:"{}"}};
    return original(url,init);
  };
  h.$.session.id=async()=>"latest";
  await h.invoke("classic.SessionStart",{source:"resume"}).result;
  await h.flush();await h.flush();
  assert(h.batches.some(batch=>batch.sessionId==="latest"&&batch.previousSessionId==="actual-hub-session"&&batch.events.some(event=>event.type==="ready")));
});

test("Claude discards old asynchronous tool results after switching sessions",async()=>{
  const h=await modHarness();let complete;
  const pending=h.invoke("tool.call",{tool:"Bash",tool_use_id:"old-tool",command:"old"},()=>new Promise(resolve=>{complete=resolve}));
  await h.flush();h.$.session.id=async()=>"new-session";
  await h.invoke("turn.start",{turnId:"new-turn"}).result;await h.flush();
  complete({result:{stdout:"late old result",backgroundTaskId:"old-job"}});await pending.result;await h.flush();
  const current=h.batches.filter(batch=>batch.sessionId==="new-session").flatMap(batch=>batch.events);
  assert(!current.some(event=>event.type==="upsert"&&event.item.id==="old-tool"));
  assert(!current.some(event=>event.type==="task"&&event.task.id==="shell:old-job"));
});

test("Claude long histories retain the latest records even with oversized native tool data",async()=>{
  const h=await modHarness([...Array.from({length:900},(_,index)=>({role:"user",content:"history-"+index})),{role:"assistant",content:[{type:"tool_use",id:"large",name:"Bash",input:{payload:"x".repeat(300000)}}]}]);
  await h.flush();const events=h.events,items=events.find(event=>event.type==="items").items;
  assert(items.length>1&&items.length<=500);assert.equal(items.at(-1).id,"large");assert.equal(items.at(-2).text,"history-899");
  assert.equal(items.at(-1).data.truncated,true);
  assert(events.some(event=>event.type==="metadata"&&event.value.history.hasMore));
});
