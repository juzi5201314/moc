//! 用独立的回环 WebSocket 检查外部浏览器实际收到的命令，不连接个人浏览器。
use super::*;
use crate::guard::UploadGuard;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn external_cdp_only_controls_its_own_background_tabs() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = BrowserConfig {
            cdp_url: format!("ws://{}/devtools/browser/test", listener.local_addr().unwrap()),
            deny_domains: vec!["private.example".into()],
            ..Default::default()
        };
        let mock = tokio::spawn(async move {
            let (connection, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(connection).await.unwrap();
            let mut commands = Vec::new();
            let mut seq = 0;
            while let Some(Ok(Message::Text(raw))) = ws.next().await {
                let request: Value = serde_json::from_str(&raw).unwrap();
                let result = match request["method"].as_str().unwrap() {
                    "Target.createTarget" => {
                        seq += 1;
                        json!({"targetId":format!("tab-{seq}")})
                    }
                    "Target.attachToTarget" => json!({"sessionId":format!("session-{seq}")}),
                    "Page.getFrameTree" => json!({"frameTree":{"frame":{"id":format!("frame-{seq}")}}}),
                    _ => json!({}),
                };
                if request["method"] == "Page.enable" && seq == 1 {
                    for event in [
                        json!({"method":"Target.targetCreated", "params":{"targetInfo":{
                            "type":"page","targetId":"personal","openerId":"tab-1","url":"https://private.example/"
                        }}}),
                        json!({"method":"Browser.downloadWillBegin", "params":{
                            "guid":"ca72dc18-a40b-4b2a-b9c8-f98d3325d168", "suggestedFilename":"private.txt"
                        }}),
                    ] {
                        ws.send(Message::Text(event.to_string().into())).await.unwrap();
                    }
                }
                let reply = json!({"id":request["id"],"result":result});
                commands.push(request);
                ws.send(Message::Text(reply.to_string().into())).await.unwrap();
            }
            commands
        });
        let manager = BrowserManager::new(config.clone());
        let session = manager.ensure_session("background", config).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        session.set_download_dir(dir.path().to_owned()).await.unwrap();
        session.human_new_tab(None).await.unwrap();
        session.human_switch_tab("tab-1").await.unwrap();
        assert!(session.state_snapshot().tabs[0].active);
        assert!(session.human_switch_tab("personal").await.is_err());
        session.dispatch_script_op(
            "bringToFront", json!({"targetId":"tab-2"}), &UploadGuard::new([]),
            &CancellationToken::new(), tokio::time::Instant::now() + Duration::from_secs(2), &mut vec![],
        ).await.unwrap();
        assert!(session.state_snapshot().tabs[1].active);
        session.begin_user_pause("请手动完成授权".into()).await;
        assert_eq!(session.state_snapshot().control_mode, crate::ControlMode::WaitingForUser);
        session.release();
        assert!(!session.owns_target("personal"));
        assert!(session.recent_downloads().is_empty());
        manager.shutdown().await;
        let commands = mock.await.unwrap();
        let mut created = 0;
        let mut closed = 0;
        let mut guarded = 0;
        for cmd in commands {
            let params = &cmd["params"];
            match cmd["method"].as_str().unwrap() {
                "Target.createTarget" => {
                    assert_eq!(params["background"], true);
                    created += 1;
                }
                "Target.closeTarget" | "Target.attachToTarget" => {
                    assert!(matches!(params["targetId"].as_str(), Some("tab-1" | "tab-2")));
                    if cmd["method"] == "Target.closeTarget" { closed += 1; }
                }
                "Target.setAutoAttach" => {
                    assert!(cmd["sessionId"].is_string(), "{cmd}");
                    assert_eq!(params["filter"], json!([{"type":"iframe"}, {"type":"worker"}]));
                }
                "Fetch.enable" => {
                    assert!(cmd["sessionId"].is_string());
                    guarded += 1;
                }
                "Target.setDiscoverTargets" | "Browser.close" | "Page.bringToFront" | "Target.activateTarget"
                | "Browser.setDownloadBehavior" | "Browser.cancelDownload" => panic!("外部浏览器收到干扰命令：{cmd}"),
                _ => {}
            }
        }
        assert_eq!((created, guarded, closed), (2, 2, 2));
    }).await.expect("外部会话应正常断开");
}
