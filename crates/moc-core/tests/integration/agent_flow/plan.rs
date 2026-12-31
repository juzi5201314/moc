//! 从计划审批入口启动多代理执行，核对各自会话内的计划引用。
use super::*;
use moc_protocol::methods::*;

pub(super) async fn contract(h: &Harness, id: &str) -> SessionPlanContractResult {
    h.client
        .call::<SessionPlanContract>(SessionPlanContractParams {
            session_id: id.into(),
            plan_ids: vec![],
        })
        .await
        .unwrap()
}

// OperationFinished 先于计划状态写入，不能直接拿事件到达时的快照断言。
pub(super) async fn settled_run(h: &Harness, id: &str) -> PlanRun {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let run = contract(h, id).await.run.unwrap();
            if run.status != PlanRunStatus::Starting {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("计划执行状态未更新")
}

pub(super) async fn draft(upstream: &MockServer) -> (Harness, String, PlanInfo) {
    let draft = support::tool_stream(vec![
        (
            "save",
            "plan",
            json!({"title":"检查接口","markdown":"核对 PLAN_MARKER\n## 验收\n- [ ] 读取计划 ⇒ 包含接口标记"}),
        ),
        (
            "submit",
            "exit_plan",
            json!({"recommended_execution_strategy":"boost"}),
        ),
    ]);
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(draft, "text/event-stream"))
        .up_to_n_times(1)
        .mount(upstream)
        .await;
    let h =
        Harness::for_frontend("webui", &upstream.uri(), "[swarm]\nrequire_approval=false").await;
    let id = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&id, "制定接口检查计划").await;
    let plan = h.load(&id).await.plans.pop().unwrap();
    (h, id, plan)
}

pub(super) async fn execute(
    h: &Harness,
    id: &str,
    strategy: PlanStrategy,
) -> OperationOutcomeSummary {
    let approval = contract(h, id).await.approvals.pop().unwrap();
    let mut events = h.events.subscribe();
    let execution = h
        .client
        .call::<SessionPlanApprove>(SessionPlanApproveParams {
            session_id: id.into(),
            plan_id: approval.contract.plan_id,
            approval_snapshot: Some(approval.snapshot),
            action: PlanAction::Execute,
            execution_strategy: Some(strategy),
            auto_execute: true,
            execution_engine: None,
            execution_model: None,
            accept_risk: None,
        })
        .await
        .unwrap();
    let op = execution.started_operation_id.unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let SessionUpdate::OperationFinished { outcome } = events.recv().await.unwrap()
                && outcome.operation_id == op
            {
                break outcome;
            }
        }
    })
    .await
    .unwrap()
}

fn call(name: &str, args: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(
        support::tool_stream(vec![("step", name, args)]),
        "text/event-stream",
    )
}

fn tool_output(body: &Value) -> Option<&Value> {
    body["messages"]
        .as_array()?
        .iter()
        .find(|m| m["role"] == "tool")
        .map(|m| &m["content"])
}

#[tokio::test]
async fn swarm_can_finish_an_approved_plan_with_a_done_post() {
    let upstream = MockServer::start().await;
    let (h, id, plan) = draft(&upstream).await;
    let lead = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        assert!(!body.to_string().contains("plan_check"));
        match lead.fetch_add(1, Ordering::SeqCst) {
            0 => call("read", json!({"path":plan.path})),
            1 => call("post_message", json!({"text":"[done] 已核对接口标记"})),
            _ => text_response("已核对接口标记"),
        }
    })
    .await;
    execute(&h, &id, PlanStrategy::Swarm).await;
    let run = settled_run(&h, &id).await;
    assert_eq!(run.status, PlanRunStatus::Completed);
    h.close().await;
}

#[tokio::test]
async fn swarm_member_can_read_the_approved_plan() {
    let upstream = MockServer::start().await;
    let (h, id, plan) = draft(&upstream).await;
    let (send, mut reads) = tokio::sync::mpsc::unbounded_channel();
    let n = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        if body["messages"].to_string().contains("You are @reader.") {
            if let Some(output) = tool_output(body) {
                send.send(output.clone()).unwrap();
                return call("swarm_wait", json!({}));
            }
            return call("read", json!({"path":plan.path}));
        }
        if n.fetch_add(1, Ordering::SeqCst) == 0 {
            return call(
                "swarm",
                json!({"action":"add","name":"reader","kind":"execute","group":"g",
                    "task":format!("Check {}",plan.path)}),
            );
        }
        text_response("已派工")
    })
    .await;
    let outcome = execute(&h, &id, PlanStrategy::Swarm).await;
    let output = tokio::time::timeout(Duration::from_secs(8), reads.recv())
        .await
        .unwrap_or_else(|_| panic!("工蜂未读取计划：{outcome:?}"))
        .unwrap();
    assert!(output.to_string().contains("PLAN_MARKER"), "{output}");
    h.close().await;
}

#[tokio::test]
async fn turbo_candidates_and_tester_can_read_the_approved_plan() {
    if !moc_core::sandbox::detect().supports(SessionPermission::WorkspaceOnly) {
        return;
    }
    let upstream = MockServer::start().await;
    let (h, id, plan) = draft(&upstream).await;
    let reads = Arc::new(Mutex::new(Vec::new()));
    let seen = reads.clone();
    let lead = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        let messages = body["messages"].to_string();
        if tool_names(body).contains(&"turbo") {
            let task = messages
                .split_once("task_id=")
                .unwrap()
                .1
                .split_whitespace()
                .next()
                .unwrap();
            return match lead.fetch_add(1, Ordering::SeqCst) {
                0 => call(
                    "turbo",
                    json!({"task_id":task,"action":"plan","write":true,"groups":[
                        {"id":"g","objective":"inspect","directions":["api","tests"]}
                    ]}),
                ),
                1 => call(
                    "turbo",
                    json!({"task_id":task,"action":"pause","reason":"暂停验证"}),
                ),
                _ => text_response("暂停"),
            };
        }
        if let Some(output) = tool_output(body) {
            seen.lock().push(output.clone());
            return call(
                "yield",
                json!({"report":"检查完成","result":{"status":"blocked","evidence":"仅核对计划","commands":[]}}),
            );
        }
        assert!(messages.contains(&plan.path));
        call("read", json!({"path":plan.path}))
    })
    .await;
    let outcome = execute(&h, &id, PlanStrategy::Turbo).await;
    let results = reads.lock().clone();
    assert_eq!(results.len(), 3, "{outcome:?}");
    assert!(
        results
            .iter()
            .all(|r| r.to_string().contains("PLAN_MARKER")),
        "{results:?}"
    );
    let run = settled_run(&h, &id).await;
    assert_eq!(run.status, PlanRunStatus::Paused);
    h.close().await;
}

#[tokio::test]
async fn turbo_delivers_an_approved_plan_with_one_verified_writeback() {
    if !moc_core::sandbox::detect().supports(SessionPermission::WorkspaceOnly) {
        return;
    }
    let upstream = MockServer::start().await;
    let (h, id, _) = draft(&upstream).await;
    let lead = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        let messages = body["messages"].to_string();
        if tool_names(body).contains(&"yield") {
            let tester = messages.contains("Direction: Independent acceptance");
            if tool_output(body).is_none() {
                let file = if tester {
                    json!({"path":"check.sh","content":"test \"$(cat marker.txt)\" = PLAN_MARKER\n"})
                } else {
                    json!({"path":"marker.txt","content":"PLAN_MARKER\n"})
                };
                return call("write", file);
            }
            let checks = if tester { vec!["sh check.sh"] } else { vec![] };
            return call(
                "yield",
                json!({"report":"已完成","result":{"status":"done","evidence":"marker.txt","commands":checks}}),
            );
        }
        if !tool_names(body).contains(&"turbo") {
            return text_response("已交付");
        }
        let task = messages
            .split_once("task_id=")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap();
        match lead.fetch_add(1, Ordering::SeqCst) {
            0 => call(
                "turbo",
                json!({"task_id":task,"action":"plan","write":true,"groups":[
                    {"id":"g","objective":"write marker","directions":["marker.txt"]}
                ]}),
            ),
            1 => call(
                "turbo",
                json!({"task_id":task,"action":"select","candidate":"g.1","reason":"核对标记"}),
            ),
            2 => call(
                "turbo",
                json!({"task_id":task,"action":"deliver","reason":"已核对标记"}),
            ),
            _ => text_response("已交付"),
        }
    })
    .await;
    let outcome = execute(&h, &id, PlanStrategy::Turbo).await;
    let run = settled_run(&h, &id).await;
    assert_eq!(run.status, PlanRunStatus::Completed, "{outcome:?}");
    assert_eq!(
        std::fs::read_to_string(h.root.path().join("work/marker.txt")).unwrap(),
        "PLAN_MARKER\n"
    );
    h.close().await;
}
