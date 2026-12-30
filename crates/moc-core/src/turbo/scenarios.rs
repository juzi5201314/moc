//! 跨操作边界的检查点与依赖图，使用真实的磁盘载荷和取消令牌。
use super::{
    load, persist,
    snapshot::{Image, Store, delta},
    task::{Live, Plan, Runtime, Task},
    workspace,
};
use crate::config::TurboStrategy;
use crate::service::{
    events::SessionEventHub,
    management::{PendingSteering, Steering},
    operation::OperationContext,
};
use moc_llm::{ContentPart, ImageSource, Message, Role};
use moc_protocol::{TurboSelection, TurboStatus as Status, TurboSummary};
use std::{fs, path::Path, sync::Arc};

fn operation(id: &str) -> OperationContext {
    let events = SessionEventHub::new("root".into(), 1, Default::default(), Arc::new(|_| {}));
    OperationContext::new(
        id.into(),
        "root".into(),
        Default::default(),
        Default::default(),
        events,
    )
}

fn plan(id: &str, depends: &[&str]) -> Plan {
    Plan {
        id: id.into(),
        objective: id.into(),
        depends: depends.iter().map(|s| s.to_string()).collect(),
        directions: vec!["lock".into(), "dedup".into()],
        research: false,
        bug: false,
    }
}

fn fixture(path: &Path) -> Live {
    let task = Task {
        session: "root".into(),
        summary: TurboSummary {
            task_id: "request".into(),
            revision: 1,
            ..Default::default()
        },
        config: Default::default(),
        parent: "lead".into(),
        pool: vec!["one".into(), "two".into()],
        repo: None,
        groups: Vec::new(),
        receipts: Vec::new(),
        writing: false,
        root_tokens: 0,
        checks: Vec::new(),
    };
    let mut live = Live::new(
        task,
        Store::new(path).unwrap(),
        &operation("start"),
        path.to_owned(),
    );
    live.save_input(
        "request",
        &Message {
            role: Role::User,
            content: vec![ContentPart::Text("fix queue".into())].into(),
        },
    )
    .unwrap();
    live.task.groups = live
        .task
        .plan(
            vec![
                plan("client", &["api"]),
                plan("api", &[]),
                plan("other", &[]),
            ],
            true,
        )
        .unwrap();
    for group in &mut live.task.groups {
        for v in &mut group.versions {
            v.info.status = Status::Passed;
        }
    }
    live
}

#[tokio::test]
async fn dependencies_only_inherit_the_winner_and_reselection_invalidates_only_successors() {
    let dir = tempfile::tempdir().unwrap();
    let mut live = fixture(dir.path());
    let task = &mut live.task;
    assert!(
        task.plan(vec![plan("a", &["b"]), plan("b", &["a"])], true)
            .is_err()
    );
    task.config.strategy = TurboStrategy::SameDirection;
    let groups = task.plan(vec![plan("a", &[])], true).unwrap();
    let alternatives = &groups[0].versions[1..];
    assert_eq!(
        alternatives[0].info.direction,
        alternatives[1].info.direction
    );
    assert_ne!(alternatives[0].info.model, alternatives[1].info.model);
    task.config.strategy = TurboStrategy::SameModel;
    let groups = task.plan(vec![plan("a", &[])], true).unwrap();
    assert!(
        groups[0].versions[1..]
            .iter()
            .all(|v| v.info.model == "one")
    );
    assert_eq!(groups[0].tester().info.model, "lead");
    assert!(!task.available(1));
    let empty = Image::new();
    persist(&dir.path().join("start.json"), &empty).unwrap();
    for j in 1..=2 {
        fs::write(dir.path().join("api.rs"), format!("api_{j}")).unwrap();
        let api = live.store.read(dir.path(), "api.rs").unwrap().unwrap();
        task.groups[0].versions[j]
            .tested
            .insert("api.rs".into(), (None, Some(api)));
    }
    live.choose("api.1", "validated", false).unwrap();
    assert!(live.task.available(1));
    let base = workspace::compose(None, &live.task, &live.store, Some(1))
        .await
        .unwrap();
    assert_eq!(live.store.bytes(&base["api.rs"]).unwrap(), b"api_1");
    fs::write(dir.path().join("client.rs"), "api_1()").unwrap();
    let mut image = base.clone();
    image.insert(
        "client.rs".into(),
        live.store.read(dir.path(), "client.rs").unwrap().unwrap(),
    );
    let change = delta(&base, &image);
    assert_eq!(change.len(), 1);
    assert!(!change.contains_key("api.rs"));
    live.task.groups[1].versions[1].change = change;
    live.choose("client.1", "validated", false).unwrap();
    live.choose("other.2", "unrelated", false).unwrap();
    assert!(live.task.ready());
    live.choose("api.2", "smaller", false).unwrap();
    assert!(!live.task.ready());
    assert!(live.choose("client.1", "stale", false).is_err());
    assert!(
        live.task.groups[1]
            .versions
            .iter()
            .all(|v| v.info.status == Status::Queued && v.change.is_empty())
    );
    assert_eq!(live.task.groups[2].winner().unwrap().info.id, "other.2");
    let base = workspace::compose(None, &live.task, &live.store, Some(1))
        .await
        .unwrap();
    assert_eq!(live.store.bytes(&base["api.rs"]).unwrap(), b"api_2");
}

#[test]
fn best_waits_and_first_verified_cancels_only_its_group() {
    let dir = tempfile::tempdir().unwrap();
    let mut live = fixture(dir.path());
    let slow = live.op.cancel.child_token();
    live.cancels.insert("api.2".into(), slow.clone());
    live.task.groups[0].versions[2].info.status = Status::Working;
    assert!(live.choose("api.1", "early", false).is_err());
    assert!(live.choose("api.1", "early", true).is_err());
    live.task.config.selection = TurboSelection::FirstVerified;
    live.choose("api.1", "first", true).unwrap();
    assert!(slow.is_cancelled());
    assert_eq!(
        live.task.groups[0].versions[2].info.status,
        Status::Cancelled
    );
    assert!(live.task.available(2));
    live.rework("api.test", "missed retry").unwrap();
    assert!(live.task.groups[0].winner().is_none());
    assert_eq!(live.task.groups[0].versions[1].info.status, Status::Ready);
}

fn input(id: u64) -> PendingSteering {
    PendingSteering {
        id,
        entry_id: format!("entry-{id}"),
        operation_id: "start".into(),
        message: Message {
            role: Role::User,
            content: vec![
                ContentPart::Text("also retry".into()),
                ContentPart::Image {
                    source: ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "YWJj".into(),
                    },
                    detail: None,
                },
            ]
            .into(),
        },
    }
}

#[tokio::test]
async fn durable_steering_and_withdrawal_survive_a_new_operation() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::default();
    *runtime.gate.lock().await = Some(fixture(dir.path()));
    assert!(runtime.accept(&input(1)).await.unwrap());
    runtime.withdraw(&input(1)).await.unwrap();
    assert!(runtime.accept(&input(2)).await.unwrap());
    assert!(runtime.accept(&input(3)).await.unwrap());
    drop(runtime);
    let restore = || {
        let task: Task = load(&dir.path().join("task.json")).unwrap();
        Live::new(
            task,
            Store::new(dir.path()).unwrap(),
            &operation("resumed"),
            dir.path().into(),
        )
    };
    let live = restore();
    let mut steering = Steering::default();
    live.restore(&mut steering).unwrap();
    assert_eq!(steering.next_id, 3);
    assert_eq!(steering.messages.len(), 2);
    let entry = steering.messages.pop_front().unwrap();
    assert_eq!(entry.message, input(2).message);
    assert_eq!(entry.operation_id, "resumed");
    let runtime = Runtime::default();
    *runtime.gate.lock().await = Some(live);
    runtime.delivered("entry-2").await.unwrap();
    drop(runtime);
    let mut live = restore();
    let mut steering = Steering::default();
    live.restore(&mut steering).unwrap();
    assert_eq!(steering.messages.len(), 1);
    assert_eq!(steering.messages[0].entry_id, "entry-3");
    assert!(live.choose("api.1", "blocked", false).is_err());
    live.respond(2, "progress", &[], true).unwrap();
    assert_eq!(live.task.summary.revision, 1);
    assert_eq!(live.task.groups[0].versions[1].info.status, Status::Passed);
    live.task.receipts[2].delivered = true;
    live.respond(3, "new constraint", &["api".into()], false)
        .unwrap();
    live.flush().unwrap();
    let mut live = restore();
    assert_eq!(live.task.summary.revision, 2);
    assert!(!live.task.pending());
    assert!(live.choose("api.1", "stale", false).is_err());
    assert_eq!(live.task.groups[1].versions[0].info.status, Status::Queued);
    assert_eq!(live.task.groups[2].versions[0].info.status, Status::Passed);
    fs::create_dir(dir.path().join("input-entry-4.json")).unwrap();
    let mut message = input(4);
    message.operation_id = "resumed".into();
    assert!(live.accept(&message).is_err());
    assert_eq!(restore().task.receipts.len(), 3);
}
