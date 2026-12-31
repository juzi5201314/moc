//! 批准计划后自动进入 Boost；每一棒都必须能读取原计划。
use super::*;
use moc_core::session::{entries::Entry, store::SessionStore};

use super::super::plan::{contract, draft, execute};

enum WorkerLog {
    Header,
    NeverStarted,
    LostAfterStart,
}

#[tokio::test]
async fn approved_plan_reaches_both_workers_and_resumes_after_restart() {
    for log in [
        WorkerLog::Header,
        WorkerLog::NeverStarted,
        WorkerLog::LostAfterStart,
    ] {
        resume_plan(log).await;
    }
}

async fn resume_plan(log: WorkerLog) {
    let upstream = MockServer::start().await;
    let (h, id, plan) = draft(&upstream).await;
    let uri = plan.path.clone();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = bodies.clone();
    mount_router(&upstream, move |body| {
        let mut seen = seen.lock();
        seen.push(body["messages"].clone());
        match seen.len() {
            1 => call("boost", decision("code")),
            2 => ResponseTemplate::new(503).set_body_string("中断第一棒"),
            3 | 5 => call("read", json!({"path":uri})),
            4 => call("yield", report("FIRST_REPORT")),
            6 => call("yield", report("IMPROVED_REPORT")),
            7 => ResponseTemplate::new(200).set_body_raw(
                support::tool_stream(vec![("inspect", "read", json!({"path":uri}))]),
                "text/event-stream",
            ),
            8 => call("plan_check", json!({})),
            9 => {
                let proof = body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .rev()
                    .find_map(|m| {
                        let output: Value = serde_json::from_str(m["content"].as_str()?).ok()?;
                        output["evidence"][0][0].as_str().map(str::to_owned)
                    })
                    .expect("主会话应取得验收证据");
                call(
                    "plan_check",
                    json!({"item":1,"status":"passed","observation":"已读到接口标记","evidence":[proof]}),
                )
            }
            10 => call(
                "boost",
                json!({"action":"finish","outcome":"passed","evidence":"核对标记"}),
            ),
            _ => text_response("DONE"),
        }
    })
    .await;
    let outcome = execute(&h, &id, PlanStrategy::Boost).await;
    let cp = snapshot(&h, &id).await.boost.unwrap();
    assert_eq!(cp.phase, BoostPhase::Work);
    assert!(cp.suspended.is_some());
    assert_eq!(bodies.lock().len(), 2, "第一棒未收到执行指令：{outcome:?}");
    let h = h.restart_for("webui").await;
    let worker = cp.worker.as_deref().unwrap();
    let store = SessionStore::new(h.root.path().join("sessions"));
    let paths = store.find(worker).await.unwrap().unwrap();
    match log {
        WorkerLog::Header => {
            super::super::delivery::cut_before(&h, worker, |e| matches!(e, Entry::Message { .. }))
                .await;
            std::fs::remove_dir_all(&paths.sidecar).unwrap();
        }
        WorkerLog::NeverStarted => {
            // 旧版先保存 ID，投影计划时失败，磁盘上只有锁，没有日志和工作者目录。
            std::fs::remove_file(&paths.transcript).unwrap();
            std::fs::remove_dir_all(&paths.sidecar).unwrap();
            assert!(paths.lock_file(worker).exists());
        }
        WorkerLog::LostAfterStart => {
            std::fs::remove_file(&paths.transcript).unwrap();
            assert!(paths.plans().is_dir());
        }
    }
    assert_eq!(snapshot(&h, &id).await.boost.as_ref(), Some(&cp));
    if matches!(log, WorkerLog::LostAfterStart) {
        let retry = h
            .client
            .call::<SessionRetry>(SessionRetryParams {
                session_id: id.clone(),
            })
            .await;
        assert!(retry.is_err());
        assert_eq!(bodies.lock().len(), 2, "不能重跑可能已执行的工作者");
        h.close().await;
        return;
    }
    let result = super::super::suspension::retry_parent(&h, &id).await;
    assert_eq!(result.message.text(), "DONE");
    assert!(snapshot(&h, &id).await.boost.is_none());
    assert_eq!(
        contract(&h, &id).await.run.unwrap().status,
        PlanRunStatus::Completed
    );
    let first = h
        .updates
        .lock()
        .iter()
        .find_map(|update| match update {
            SessionUpdate::BoostChanged { boost: Some(s) } if s.phase == BoostPhase::Improve => {
                s.worker.clone()
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(first == worker, matches!(log, WorkerLog::Header));
    assert!(
        transcript_entries(&h, &first)
            .await
            .iter()
            .any(|e| matches!(e, Entry::AgentYield { .. }))
    );
    {
        let requests = bodies.lock();
        for index in [2, 4] {
            assert!(requests[index].to_string().contains(&plan.path));
            assert!(requests[index + 1].to_string().contains("PLAN_MARKER"));
        }
    }
    h.close().await;
}
