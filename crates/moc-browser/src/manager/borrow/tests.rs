use super::*;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn personal_page_is_exclusive_read_only_and_never_closed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cfg = BrowserConfig {
        enabled: true,
        cdp_url: format!(
            "ws://{}/devtools/browser/test",
            listener.local_addr().unwrap()
        ),
        ..Default::default()
    };
    let commands = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = commands.clone();
    let fail = Arc::new(parking_lot::Mutex::new(None::<&str>));
    let fail_next = fail.clone();
    let server = tokio::spawn(async move {
        while let Ok((conn, _)) = listener.accept().await {
            let log = log.clone();
            let fail = fail_next.clone();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(conn).await.unwrap();
                let info = json!({"targetId":"test1","type":"page","url":"http://127.0.0.1:8199/a?token=secret","title":"Same"});
                while let Some(Ok(Message::Text(text))) = ws.next().await {
                    let r: Value = serde_json::from_str(&text).unwrap();
                    let method = r["method"].as_str().unwrap();
                    log.lock().push(method.to_owned());
                    if *fail.lock() == Some(method) {
                        fail.lock().take();
                        let error =
                            json!({"id":r["id"],"error":{"code":-32001,"message":"fixture"}});
                        ws.send(Message::Text(error.to_string().into()))
                            .await
                            .unwrap();
                        continue;
                    }
                    let result = match method {
                        "Target.getTargets" => {
                            json!({"targetInfos":[info,
                                {"type":"page","targetId":"test2","url":"http://127.0.0.1:8199/b?secret=2","title":"Same"},
                                {"type":"page","targetId":"hidden","url":"chrome://version"},
                                {"type":"page","targetId":"self","url":"http://localhost:7432/","title":"Test — moc"},
                                {"type":"page","targetId":"busy","url":"http://localhost:8888/","attached":true}]})
                        }
                        "Target.getTargetInfo" => json!({"targetInfo":info}),
                        "Target.attachToTarget" => json!({"sessionId":"sid"}),
                        "Page.getFrameTree" => {
                            json!({"frameTree":{"frame":{"id":"frame","loaderId":"document","url":info["url"],"securityOrigin":"http://127.0.0.1:8199"}}})
                        }
                        "Page.createIsolatedWorld" => json!({"executionContextId":5}),
                        "Runtime.evaluate" => json!({"result":{"value":true}}),
                        _ => json!({}),
                    };
                    ws.send(Message::Text(
                        json!({"id":r["id"],"result":result}).to_string().into(),
                    ))
                    .await
                    .unwrap();
                }
            });
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let manager = BrowserManager::new(cfg.clone());
    let other = BrowserManager::new(cfg.clone());
    let mut a = manager.borrow_control("root", cfg.clone(), None);
    let mut b = other.borrow_control("second", cfg, None);
    b.config.cdp_url = b.config.cdp_url.replace("127.0.0.1", "localhost");
    a.dir = Some(dir.path().join("locks"));
    b.dir = a.dir.clone();
    let mut disabled = manager.borrow_control("disabled", BrowserConfig::default(), None);
    assert!(disabled.list().await.is_err());
    assert!(commands.lock().is_empty());
    let aa = a.list().await.unwrap();
    assert_eq!(commands.lock().as_slice(), ["Target.getTargets"]);
    let bb = b.list().await.unwrap();
    assert_eq!(aa.as_array().unwrap().len(), 2);
    assert_eq!(aa[0]["title"], aa[1]["title"]);
    assert_ne!(aa[0]["url"], aa[1]["url"]);
    assert_ne!(aa[0]["id"], aa[1]["id"]);
    assert!(!aa.to_string().contains("secret"));
    assert!(
        b.confirm(aa[0]["id"].as_str().unwrap(), false)
            .await
            .is_err()
    );
    a.confirm(aa[0]["id"].as_str().unwrap(), false)
        .await
        .unwrap();
    let old = manager.borrow_task("root").unwrap().unwrap();
    for op in [
        "click",
        "evaluate",
        "goto",
        "mouse",
        "fill",
        "keyboard",
        "close",
        "scrollIntoViewIfNeeded",
    ] {
        assert!(old.dispatch(op, json!({}), &mut vec![]).await.is_err());
    }
    assert!(
        b.confirm(bb[0]["id"].as_str().unwrap(), true)
            .await
            .is_err()
    );
    a.grant(true).unwrap();
    assert!(old.dispatch("title", json!({}), &mut vec![]).await.is_err());
    let write = manager.borrow_task("root").unwrap().unwrap();
    assert!(
        write
            .dispatch("evaluate", json!({}), &mut vec![])
            .await
            .is_err()
    );
    a.grant(false).unwrap();
    assert!(
        write
            .dispatch("click", json!({}), &mut vec![])
            .await
            .is_err()
    );
    a.disconnect().await;
    for failure in ["Target.attachToTarget", "Page.createIsolatedWorld"] {
        let tabs = a.list().await.unwrap();
        *fail.lock() = Some(failure);
        assert!(
            a.confirm(tabs[0]["id"].as_str().unwrap(), true)
                .await
                .is_err()
        );
        assert!(manager.borrow_task("root").unwrap().is_none());
    }
    // 两个独立管理器都已持有一次性候选，争抢时只能有一个真正附加。
    let aa = a.list().await.unwrap();
    let bb = b.list().await.unwrap();
    let (first, second) = tokio::join!(
        a.confirm(aa[0]["id"].as_str().unwrap(), false),
        b.confirm(bb[0]["id"].as_str().unwrap(), false)
    );
    assert_ne!(first.is_ok(), second.is_ok());
    let winner = if first.is_ok() { &mut a } else { &mut b };
    winner.page.as_ref().unwrap().cdp.disconnect();
    assert_eq!(winner.poll().await.unwrap().unwrap()["type"], "ended");
    b.dir = Some(dir.path().join("unavailable"));
    std::fs::write(b.dir.as_ref().unwrap(), []).unwrap();
    assert!(b.list().await.is_err());
    b.dir = a.dir.clone();
    let bb = b.list().await.unwrap();
    b.confirm(bb[0]["id"].as_str().unwrap(), false)
        .await
        .unwrap();
    let task = other.borrow_task("second").unwrap().unwrap();
    let page = b.page.clone().unwrap();
    drop(b);
    assert!(task.check().is_err());
    assert!(other.borrow_task("second").unwrap().is_none());
    tokio::time::timeout(Duration::from_secs(2), async {
        while page.locks.lock().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    other.shutdown().await;
    server.abort();
    let cmds = commands.lock();
    assert_eq!(
        cmds.iter()
            .filter(|c| *c == "Target.attachToTarget")
            .count(),
        5
    );
    assert_eq!(
        cmds.iter()
            .filter(|c| *c == "Target.detachFromTarget")
            .count(),
        3
    );
    assert!(cmds.iter().all(|c| matches!(
        c.as_str(),
        "Target.getTargets"
            | "Target.getTargetInfo"
            | "Target.attachToTarget"
            | "Target.detachFromTarget"
            | "Page.enable"
            | "Page.getFrameTree"
            | "Page.createIsolatedWorld"
            | "Runtime.evaluate"
    )));
}
