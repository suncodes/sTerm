//! 将 AGY 本地语言服务器的增量轨迹转换为公共 Agent 事件。
use super::{hub::clipped, protocol::{Event, Interaction, Item}};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const MAX_STEPS: usize = 200;
const MAX_TEXT: usize = 64 * 1024;

fn text(value: &Value) -> &str { value.as_str().unwrap_or_default() }

fn timestamp_ms(value: &Value) -> Option<u64> {
    let time = time::OffsetDateTime::parse(value.as_str()?, &time::format_description::well_known::Rfc3339).ok()?;
    u64::try_from(time.unix_timestamp_nanos() / 1_000_000).ok()
}

fn step_status(step: &Value) -> &'static str {
    match text(&step["status"]) {
        "CORTEX_STEP_STATUS_DONE" => "completed",
        "CORTEX_STEP_STATUS_GENERATING" | "CORTEX_STEP_STATUS_RUNNING" => "running",
        "CORTEX_STEP_STATUS_WAITING" => "waiting",
        "CORTEX_STEP_STATUS_QUEUED" | "CORTEX_STEP_STATUS_PENDING" => "pending",
        "CORTEX_STEP_STATUS_CANCELED" | "CORTEX_STEP_STATUS_INTERRUPTED" => "interrupted",
        "CORTEX_STEP_STATUS_ERROR" | "CORTEX_STEP_STATUS_INVALID" => "failed",
        _ => "unknown",
    }
}

pub(super) fn items(trajectory: &str, index: u32, step: &Value) -> Vec<Item> {
    let id = format!("{trajectory}:{index}");
    let turn = text(&step["metadata"]["executionId"]);
    let status = step_status(step);
    let item = |suffix: &str, kind: &str, body: &str, title: &str, data: Value| Item {
        id: format!("{id}:{suffix}"), kind: kind.into(), text: clipped(body, MAX_TEXT),
        title: clipped(title, 512), status: status.into(), turn_id: turn.into(), data,
        ..Default::default()
    };
    if let Some(input) = step.get("userInput") {
        let body = input["userResponse"].as_str().map(str::to_owned).unwrap_or_else(|| {
            input["items"].as_array().into_iter().flatten().filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n")
        });
        return vec![item("user", "user", &body, "", Value::Null)];
    }
    if let Some(response) = step.get("plannerResponse") {
        let mut result = Vec::new();
        let thinking = text(&response["thinking"]);
        let body = response["modifiedResponse"].as_str().filter(|value| !value.is_empty())
            .unwrap_or_else(|| text(&response["response"]));
        if !thinking.is_empty() {
            result.push(item("thinking", "thinking", thinking, "思考", json!({"type":"reasoning"})));
        }
        if !body.is_empty() {
            result.push(item("reply", "assistant", body, "", Value::Null));
        }
        return result;
    }
    if let Some(message) = step["error"]["userErrorMessage"].as_str() {
        return vec![item("error", "activity", message, "Agent 错误", Value::Null)];
    }
    if let Some(questions) = step.pointer("/askQuestion/questions").or_else(||step.pointer("/requestedInteraction/askQuestion/questions"))
        .and_then(Value::as_array) {
        let body = questions.iter().filter_map(|question|question["question"].as_str()).collect::<Vec<_>>().join("\n");
        return vec![item("question", "tool", &body, "提问", json!({"type":"askQuestion"}))];
    }
    let tool = text(&step["metadata"]["toolCall"]["name"]);
    if !tool.is_empty() || step.get("runCommand").is_some() {
        let generic = &step["generic"];
        let command = step["runCommand"]["commandLine"].as_str().or(generic["args"]["CommandLine"].as_str());
        let output = generic["result"]["result"].as_str().or(step["runCommand"]["stdout"].as_str()).unwrap_or_default();
        let args = generic.get("args").map(|value| value.to_string()).unwrap_or_default();
        let detail = [args.as_str(), output].into_iter().filter(|value| !value.is_empty()).collect::<Vec<_>>().join("\n");
        return vec![item("tool", "tool", &detail, if tool.is_empty() { "执行命令" } else { tool },
            json!({"type":if command.is_some(){"commandExecution"}else{"toolCall"},
                "command":command.map(|value|clipped(value,8192)),"output":clipped(output,MAX_TEXT),
                "exitCode":step["runCommand"]["exitCode"]}))];
    }
    Vec::new()
}

pub(super) fn interaction(trajectory: &str, index: u32, step: &Value) -> Option<Interaction> {
    if step["status"] != "CORTEX_STEP_STATUS_WAITING" { return None; }
    let request = step.get("requestedInteraction")?;
    let turn = step["metadata"]["executionId"].as_str().filter(|value| !value.is_empty())?;
    let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(request).ok()?));
    let mut result = Interaction { id: format!("{trajectory}:{index}:{turn}:{digest}"), turn_id:turn.into(), blocking:true,
        data:json!({"trajectoryId":trajectory,"stepIndex":index}), ..Default::default() };
    if let Some(permission) = request.get("permission") {
        let target = text(&permission["resource"]["target"]);
        let action = text(&permission["resource"]["action"]);
        if action.is_empty() || target.is_empty() || permission["approvalScopeFilter"].as_str()
            .is_some_and(|scope| !["PERMISSION_SCOPE_UNSPECIFIED", "PERMISSION_SCOPE_ONCE"].contains(&scope)) { return None; }
        result.kind = "approval".into();
        result.title = clipped(permission["actionDescription"].as_str().unwrap_or("Antigravity 请求权限"), 512);
        result.detail = clipped(target, MAX_TEXT);
        result.data["action"] = json!(clipped(action, 256));
        result.data["decisions"] = json!([{"value":"accept","label":"允许一次"},{"value":"deny","label":"拒绝"}]);
    } else if let Some(questions) = request.pointer("/askQuestion/questions").and_then(Value::as_array) {
        if questions.is_empty() || questions.len() > 16 { return None; }
        let mut mapped = Vec::new();
        for (index, question) in questions.iter().enumerate() {
            let title = question["question"].as_str().filter(|value|!value.is_empty() && value.len()<=8192)?;
            let options = question["options"].as_array().filter(|values|!values.is_empty() && values.len()<=32)?;
            let mut labels = BTreeSet::new();
            let mut choices = Vec::new();
            for option in options {
                let label = option["text"].as_str().filter(|value|!value.is_empty() && value.len()<=8192)?;
                if !labels.insert(label) || option["id"].as_str().is_none_or(str::is_empty) { return None; }
                choices.push(json!({"label":label}));
            }
            mapped.push(json!({"id":index.to_string(),"title":title,"multiSelect":question["isMultiSelect"]==true,"other":false,"options":choices}));
        }
        result.kind = "question".into();
        result.title = "Antigravity 提问".into();
        result.data["questions"] = json!(mapped);
        result.data["cancellable"] = json!(true);
    } else { return None; }
    Some(result)
}

pub(super) fn interaction_response(step: &Value, request: &Interaction, response: &Value) -> Result<Value, String> {
    super::interactions::validate(request, response)?;
    let mut native = json!({"trajectoryId":request.data["trajectoryId"],"stepIndex":request.data["stepIndex"]});
    if request.kind == "approval" {
        native["permission"] = json!({"allow":response["decision"]=="accept","scope":"PERMISSION_SCOPE_ONCE"});
    } else if response["cancel"] == true {
        native["askQuestion"] = json!({"cancelled":true});
    } else {
        let questions = step.pointer("/requestedInteraction/askQuestion/questions").and_then(Value::as_array).ok_or("Antigravity 问题已失效")?;
        let mut responses = Vec::new();
        for (index, question) in questions.iter().enumerate() {
            let values = response["answers"][index.to_string()].as_array().ok_or("问题答案缺失")?;
            let options = question["options"].as_array().ok_or("问题选项缺失")?;
            let ids = values.iter().map(|value|options.iter().find(|option|option["text"]==*value)
                .and_then(|option|option["id"].as_str()).ok_or("原生问题选项已变化")).collect::<Result<Vec<_>,_>>()?;
            let mut answered = question.clone(); answered["selectedOptionIds"] = json!(ids);
            responses.push(answered);
        }
        native["askQuestion"] = json!({"responses":responses});
    }
    Ok(native)
}

struct Step {
    items: Vec<Item>,
    turn: String,
    started_at_ms: Option<u64>,
    completed_at_ms: Option<u64>,
}

#[derive(Default)]
pub(super) struct Projection {
    trajectory: String,
    steps: BTreeMap<u32, Step>,
    approvals: BTreeMap<u32, Interaction>,
    waiting: BTreeSet<u32>,
    state: String,
    turn: String,
    started_at_ms: Option<u64>,
    completed_at_ms: Option<u64>,
    awaiting_turn: bool,
}

impl Projection {
    pub(super) fn state(&self) -> &str { &self.state }
    pub(super) fn turn(&self) -> &str { &self.turn }

    pub(super) fn apply(&mut self, conversation: &str, update: &Value) -> Result<Vec<Event>, String> {
        if update["conversationId"] != conversation { return Err("Antigravity 会话身份不匹配".into()); }
        let trajectory = update["trajectoryId"].as_str().filter(|id| !id.is_empty() && id.len() <= 128)
            .ok_or("Antigravity 缺少轨迹身份")?;
        let mut snapshot = self.trajectory != trajectory;
        let mut events = Vec::new();
        if snapshot {
            events.extend(self.approvals.values().map(|request| Event::Resolved { id: request.id.clone() }));
            self.steps.clear(); self.waiting.clear(); self.approvals.clear();
            self.trajectory = trajectory.into();
        }
        let main = &update["mainTrajectoryUpdate"];
        let patch = &main["stepsUpdate"];
        let indices = patch["indices"].as_array();
        let steps = patch["steps"].as_array();
        let mut changed = Vec::new();
        if let (Some(indices), Some(steps)) = (indices, steps) {
            if indices.len() != steps.len() { return Err("Antigravity 轨迹增量不完整".into()); }
            for (index, step) in indices.iter().zip(steps) {
                let index = index.as_u64().and_then(|value| u32::try_from(value).ok()).ok_or("无效的轨迹位置")?;
                changed.push((index, step));
            }
        } else if indices.is_some() || steps.is_some() { return Err("Antigravity 轨迹增量不完整".into()); }
        if let Some(waiting) = main["waitingSteps"].as_array() {
            for entry in waiting {
                if let Ok(index) = u32::try_from(entry["stepIndex"].as_u64().unwrap_or(0)) {
                    if !changed.iter().any(|(known, _)| *known == index) {
                        changed.push((index, &entry["step"]));
                    }
                }
            }
        }
        let previous_step_turn = self.steps.values().rev().find(|step| !step.turn.is_empty()).map(|step| step.turn.clone());
        for (index, step) in changed {
            let step_metadata = &step["metadata"];
            let old = self.steps.get(&index);
            let turn = step_metadata["executionId"].as_str().filter(|value| !value.is_empty())
                .or_else(|| old.map(|step| step.turn.as_str())).unwrap_or_default().to_owned();
            let started_at_ms = timestamp_ms(&step_metadata["createdAt"]).or_else(|| timestamp_ms(&step_metadata["startedAt"]))
                .or_else(|| old.filter(|step| step.turn == turn).and_then(|step| step.started_at_ms));
            let completed_at_ms = timestamp_ms(&step_metadata["completedAt"]).or_else(|| timestamp_ms(&step_metadata["finishedGeneratingAt"]))
                .or_else(|| old.filter(|step| step.turn == turn).and_then(|step| step.completed_at_ms));
            let mut next = items(trajectory, index, step);
            for item in &mut next { if item.turn_id.is_empty() { item.turn_id = turn.clone(); } }
            if let Some(old) = self.steps.get(&index) {
                if old.items.iter().any(|old| !next.iter().any(|item| item.id == old.id)) { snapshot = true; }
            }
            events.extend(next.iter().cloned().map(|item| Event::Upsert { item }));
            self.steps.insert(index, Step { items:next, turn, started_at_ms, completed_at_ms });
            if step["status"] == "CORTEX_STEP_STATUS_WAITING" { self.waiting.insert(index); }
            else { self.waiting.remove(&index); }
            let next = interaction(trajectory, index, step);
            if let Some(old) = self.approvals.get(&index) {
                if next.as_ref().is_none_or(|request| request.id != old.id) {
                    events.push(Event::Resolved { id: old.id.clone() });
                    self.approvals.remove(&index);
                }
            }
            if let Some(request) = next {
                if !self.approvals.contains_key(&index) {
                    events.push(Event::Interaction { interaction: request.clone() });
                    self.approvals.insert(index, request);
                }
            }
        }
        if let Some(length) = patch["totalLength"].as_u64() {
            let before = self.steps.len();
            self.steps.retain(|index, _| u64::from(*index) < length);
            snapshot |= before != self.steps.len();
            self.waiting.retain(|index|u64::from(*index)<length);
            self.approvals.retain(|index, request| {
                if u64::from(*index) < length { true } else { events.push(Event::Resolved { id:request.id.clone() }); false }
            });
        }
        while self.steps.len() > MAX_STEPS { self.steps.pop_first(); }
        if snapshot {
            events.retain(|event| !matches!(event, Event::Upsert { .. }));
            events.push(Event::Items { items: self.steps.values().flat_map(|step| step.items.iter().cloned()).collect() });
            if self.steps.first_key_value().is_some_and(|(index, _)| *index > 0) {
                events.push(Event::Metadata { value: json!({"history":{"hasMore":true}}) });
            }
        }
        let metadata = &update["executorMetadata"];
        let latest_step_turn = self.steps.values().rev().find(|step| !step.turn.is_empty()).map(|step| step.turn.as_str());
        let executor_turn = metadata["executionId"].as_str().filter(|value| !value.is_empty());
        // 新回合的步骤可能先于 executorMetadata 到达。旧执行的状态不能覆盖新回合。
        let current_executor = executor_turn.filter(|turn| Some(*turn) == latest_step_turn || !self.steps.values().any(|step| step.turn == *turn));
        let observed_turn = if self.turn.is_empty() { current_executor.or(latest_step_turn) }
            else if latest_step_turn != previous_step_turn.as_deref() && latest_step_turn.is_some() { latest_step_turn }
            else if self.awaiting_turn || matches!(self.state.as_str(),"idle" | "failed" | "interrupted") { current_executor }
            else { None };
        let turn_changed = observed_turn.is_some_and(|turn| turn != self.turn);
        if let Some(turn) = observed_turn.filter(|_|turn_changed) {
            self.turn = turn.into();
            self.started_at_ms = None;
            self.completed_at_ms = None;
        }
        let previous_timing = (self.started_at_ms, self.completed_at_ms);
        for step in self.steps.values().filter(|step| !self.turn.is_empty() && step.turn == self.turn) {
            if let Some(start) = step.started_at_ms { self.started_at_ms = Some(self.started_at_ms.map_or(start, |earlier| earlier.min(start))); }
            if let Some(end) = step.completed_at_ms { self.completed_at_ms = Some(self.completed_at_ms.map_or(end, |later| later.max(end))); }
        }
        let reason = text(&metadata["terminationReason"]);
        let next = match text(&update["status"]) {
            "CASCADE_RUN_STATUS_IDLE" => match reason {
                "EXECUTOR_TERMINATION_REASON_ERROR" => "failed",
                "EXECUTOR_TERMINATION_REASON_USER_CANCELED" => "interrupted",
                "" if self.state == "failed" => "failed",
                "" if self.state == "interrupted" => "interrupted",
                _ => "idle",
            },
            "CASCADE_RUN_STATUS_RUNNING" | "CASCADE_RUN_STATUS_BUSY" | "CASCADE_RUN_STATUS_CANCELING" => {
                if self.waiting.is_empty() { "running" } else { "waiting" }
            },
            _ => return Err("未知的 Antigravity 运行状态".into()),
        };
        if turn_changed { self.awaiting_turn = false; }
        else if matches!(next, "running" | "waiting") && matches!(self.state.as_str(), "idle" | "failed" | "interrupted") {
            self.awaiting_turn = true;
        }
        if ["idle", "failed", "interrupted"].contains(&next) {
            events.extend(self.approvals.values().map(|request|Event::Resolved{id:request.id.clone()}));
            self.approvals.clear(); self.waiting.clear();
        }
        if next != self.state || turn_changed || !self.turn.is_empty() && (metadata.get("executionId").is_some()
            || previous_timing != (self.started_at_ms, self.completed_at_ms)) {
            self.state = next.into();
            if !self.turn.is_empty() && !self.awaiting_turn {
                let turn_state = if next == "idle" { "completed" } else { next };
                let completed_at = if ["completed","failed","interrupted"].contains(&turn_state) { self.completed_at_ms } else { None };
                events.push(Event::Turn { value: json!({"id":self.turn,"agentId":"","state":turn_state,
                    "startedAtMs":self.started_at_ms,"completedAtMs":completed_at}) });
            }
            // 等待状态仍属于同一轮；先上报 running 使公共回合通知建立身份。
            if next == "waiting" && !self.turn.is_empty() && !self.awaiting_turn {
                events.push(Event::State { state:"running".into(), turn_id:self.turn.clone() });
            }
            events.push(Event::State { state:next.into(), turn_id:if self.awaiting_turn { String::new() } else { self.turn.clone() } });
        }
        if let Some(error) = main["lastStepError"]["userErrorMessage"].as_str().or(metadata["executionError"].as_str()) {
            events.push(Event::Error { message: clipped(error, 2000) });
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_steps_reuse_identity_and_resolve_permissions() {
        let mut view = Projection::default();
        let step = json!({"status":"CORTEX_STEP_STATUS_WAITING","metadata":{"executionId":"turn","toolCall":{"id":"tool","name":"write_file"}},
            "requestedInteraction":{"permission":{"resource":{"action":"write_file","target":"D:/test"},"actionDescription":"Writing test"}},"generic":{"args":{"Path":"D:/test"}}});
        let frame = |status:&str, step:Value| json!({"conversationId":"native","trajectoryId":"trajectory","status":status,
            "executorMetadata":{"executionId":"turn"},"mainTrajectoryUpdate":{"stepsUpdate":{"indices":[0],"steps":[step],"totalLength":1}}});
        let events = view.apply("native", &frame("CASCADE_RUN_STATUS_RUNNING", step.clone())).unwrap();
        assert!(events.iter().any(|event| matches!(event, Event::Interaction{..})));
        assert_eq!(view.state(), "waiting");
        let mut done = step; done["status"] = json!("CORTEX_STEP_STATUS_DONE");
        let events = view.apply("native", &frame("CASCADE_RUN_STATUS_IDLE", done)).unwrap();
        assert!(events.iter().any(|event| matches!(event, Event::Resolved{..})));
        assert_eq!(view.state(), "idle");
        assert!(view.apply("other", &frame("CASCADE_RUN_STATUS_IDLE", json!({}))).is_err());
    }

    #[test]
    fn replacement_snapshot_keeps_earlier_history_available_after_step_eviction() {
        let mut view = Projection::default();
        let step = json!({"status":"CORTEX_STEP_STATUS_DONE","userInput":{"userResponse":"message"}});
        let frame = |indices: Vec<u32>, steps: Vec<Value>| json!({
            "conversationId":"native","trajectoryId":"trajectory","status":"CASCADE_RUN_STATUS_IDLE",
            "mainTrajectoryUpdate":{"stepsUpdate":{"indices":indices,"steps":steps,"totalLength":MAX_STEPS+1}}
        });
        view.apply("native", &frame((0..MAX_STEPS as u32).collect(), vec![step.clone(); MAX_STEPS])).unwrap();
        view.apply("native", &frame(vec![MAX_STEPS as u32], vec![step])).unwrap();
        let events = view.apply("native", &frame(vec![MAX_STEPS as u32], vec![json!({})])).unwrap();
        assert!(events.iter().any(|event| matches!(event, Event::Items { .. })));
        assert!(events.iter().any(|event| matches!(event, Event::Metadata { value } if value["history"]["hasMore"] == true)));
    }

    #[test]
    fn new_user_step_identifies_the_turn_before_executor_metadata_catches_up() {
        let mut view=Projection::default();
        let frame=|status:&str,executor:&str,indices:Vec<u32>,steps:Vec<Value>| json!({
            "conversationId":"native","trajectoryId":"trajectory","status":status,"executorMetadata":{"executionId":executor},
            "mainTrajectoryUpdate":{"stepsUpdate":{"indices":indices,"steps":steps,"totalLength":2}}
        });
        let step=|turn:&str,created:&str| json!({"status":"CORTEX_STEP_STATUS_DONE","userInput":{"userResponse":"prompt"},
            "metadata":{"executionId":turn,"createdAt":created}});
        view.apply("native", &frame("CASCADE_RUN_STATUS_IDLE","old",vec![0],vec![step("old","2026-12-23T00:00:00Z")])).unwrap();
        let events=view.apply("native", &frame("CASCADE_RUN_STATUS_RUNNING","old",vec![],vec![])).unwrap();
        assert!(events.iter().any(|event| matches!(event,Event::State{state,turn_id} if state=="running" && turn_id.is_empty())));
        assert!(!events.iter().any(|event| matches!(event,Event::Turn{..})));
        let events=view.apply("native", &frame("CASCADE_RUN_STATUS_RUNNING","old",vec![1],vec![step("new","2026-12-23T00:01:00Z")])).unwrap();
        assert!(events.iter().any(|event| matches!(event,Event::State{state,turn_id} if state=="running" && turn_id=="new")));
        assert!(events.iter().any(|event| matches!(event,Event::Turn{value} if value["id"]=="new" && value["startedAtMs"].is_u64())));
        let events=view.apply("native", &frame("CASCADE_RUN_STATUS_IDLE","new",vec![],vec![])).unwrap();
        assert!(events.iter().any(|event| matches!(event,Event::Turn{value} if value["id"]=="new" && value["state"]=="completed" && value["startedAtMs"].is_u64())));
    }

    #[test]
    fn questionnaire_uses_native_option_ids_and_once_permission_scope() {
        let step=json!({"status":"CORTEX_STEP_STATUS_WAITING","metadata":{"executionId":"turn"},
            "requestedInteraction":{"askQuestion":{"questions":[{"question":"选择颜色","options":[{"id":"1","text":"蓝色"},{"id":"2","text":"绿色"}]}]}}});
        let request=interaction("trajectory",2,&step).unwrap();
        let response=interaction_response(&step,&request,&json!({"answers":{"0":["绿色"]}})).unwrap();
        assert_eq!(response["askQuestion"]["responses"][0]["selectedOptionIds"],json!(["2"]));
        assert!(interaction_response(&step,&request,&json!({"answers":{"0":["其他"]}})).is_err());
        assert_eq!(interaction_response(&step,&request,&json!({"cancel":true})).unwrap()["askQuestion"]["cancelled"],true);
        let permission=json!({"status":"CORTEX_STEP_STATUS_WAITING","metadata":{"executionId":"turn"},
            "requestedInteraction":{"permission":{"resource":{"action":"write_file","target":"D:/test"}}}});
        let request=interaction("trajectory",3,&permission).unwrap();
        let response=interaction_response(&permission,&request,&json!({"decision":"accept"})).unwrap();
        assert_eq!(response["permission"],json!({"allow":true,"scope":"PERMISSION_SCOPE_ONCE"}));
        assert!(interaction_response(&permission,&request,&json!({"decision":"acceptForSession"})).is_err());
    }
}
