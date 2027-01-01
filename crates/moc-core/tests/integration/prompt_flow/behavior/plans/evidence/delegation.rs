//! 使用真实派发、回收与隔离路径，不连接外部模型或启动浏览器。
use super::*;
use moc_protocol::{AgentList, AgentListParams};

fn investigate(id: &str, role: &str, denied: &str) -> String {
    let code = format!(
        r#"const docs = (await tools.read({{path:'tool://agents'}})).content;
        const tasks = [{{role:'{role}',task:'Collect evidence'}},{{role:'{denied}',task:'Forbidden'}}];
        const result = JSON.parse((await tools.spawn_agent({{tasks}})).content);
        const ids = result.agents.map(a => a.agent_id);
        const report = await tools.wait_agent({{agent_ids:ids,timeout_secs:10}});
        return {{visible:docs.includes('{role}:'),hidden:!docs.includes('{denied}:'),
                 rejected:result.errors.map(e=>e.index),report:report.content}};"#
    );
    support::tool_stream(vec![(
        id,
        "execute",
        json!({"description":"派发并收集调研证据","code":code}),
    )])
}

fn evidence(text: &str) -> String {
    support::tool_stream(vec![("finish", "yield", json!({"report":text}))])
}

#[tokio::test]
async fn plan_review_delegation_is_scoped_to_each_caller() {
    assert!(support::require_moc_bin("规划与独立审查委托"));
    let upstream = MockServer::builder().start().await;
    support::mount_tool_rounds(
        &upstream,
        [
            investigate("code", "explorer", "builder"),
            evidence("PLAN_CODE_RESULT"),
            investigate("web", "browser", "builder"),
            evidence("PLAN_WEB_RESULT"),
            initial(),
            investigate("audit", "explorer", "browser"),
            support::tool_stream(vec![
                ("local", "read", json!({"path":"proof.txt"})),
                ("private", "read", json!({"path":"../home/config.toml"})),
            ]),
            evidence("REVIEW_CODE_RESULT"),
            report("checked", vec![], vec![check("verified")]),
        ],
    )
    .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[plan.review]\nmode='auto'\n[providers.test.models.scout]",
    )
    .await;
    crate::plugin_flow::install_plugin(
        &h,
        "planner",
        r#"import { agents } from 'moc';
        agents.registerPreset({name:'builder',description:'构建角色',systemPrompt:'Run a build.'});
        export default {prompt(){return 'PLUGIN_CONTEXT';}};"#,
    );
    let work = h.root.path().join("work");
    std::fs::write(work.join("proof.txt"), "WORKSPACE_EVIDENCE").unwrap();
    std::fs::write(
        work.join(".moc/config.toml"),
        "[models.roles]\nexplore='test/scout:off'",
    )
    .unwrap();
    let id = h.session_plan(SessionEngine::Standard).await;
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        h.prompt(&id, "核查方案"),
    )
    .await
    .expect("派发和收集均不应请求用户确认");
    let requests = upstream.received_requests().await.unwrap();
    let body = |i: usize| requests[i].body_json::<Value>().unwrap();
    let messages = |i| body(i)["messages"].to_string();
    for (index, marker) in [
        (2, "PLAN_CODE_RESULT"),
        (4, "PLAN_WEB_RESULT"),
        (8, "REVIEW_CODE_RESULT"),
    ] {
        let request = body(index);
        let result = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|m| m["role"] == "tool")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(result.contains(marker), "{index}: {result}");
        assert!(
            result.contains("\"visible\":true") && result.contains("\"hidden\":true"),
            "{result}"
        );
        assert!(result.contains("\"rejected\":[1]"), "{result}");
    }
    assert_eq!(body(1)["model"], "scout");
    assert!(messages(1).contains("PLUGIN_CONTEXT"));
    assert!(messages(3).contains("browser_run"));
    assert_eq!(body(6)["model"], "scout");
    assert!(!messages(6).contains("PLUGIN_CONTEXT"));
    assert!(!messages(5).contains("PLAN_CODE_RESULT"));
    assert!(messages(7).contains("WORKSPACE_EVIDENCE"));
    assert!(messages(7).contains("E_ACCESS"));
    let tools = body(6)["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].clone())
        .collect::<Vec<_>>();
    assert_eq!(tools, ["read", "grep", "find", "yield"]);
    assert_eq!(
        reviews(&h, &id).await[0].summary.phase,
        PlanReviewPhase::Passed
    );
    let list = h
        .client
        .call::<AgentList>(AgentListParams { session_id: id })
        .await
        .unwrap();
    assert_eq!(list.agents.len(), 3, "主会话只能看见自己的两位助手和审查者");
    h.close().await;
}
