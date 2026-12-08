//! 可选的本地 Chromium 回归；只访问临时回环 HTTP 服务，不使用用户 Profile。
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn op(
    session: &BrowserSession,
    operation: &str,
    params: Value,
) -> Result<Value, BrowserError> {
    session
        .dispatch_script_op(
            operation,
            params,
            &UploadGuard::new([]),
            &CancellationToken::new(),
            tokio::time::Instant::now() + Duration::from_secs(8),
            &mut Vec::new(),
        )
        .await
}

#[tokio::test]
#[ignore = "设置 MOC_TEST_CHROMIUM 后显式运行本地浏览器回归"]
async fn local_browser_frames_input_stream_and_navigation() {
    tokio::time::timeout(Duration::from_secs(55), async {
        let executable = std::env::var("MOC_TEST_CHROMIUM").expect("需要指定本地 Chromium 路径");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0; 2048];
                    while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                        let count = socket.read(&mut chunk).await.unwrap_or(0);
                        if count == 0 { return; }
                        request.extend_from_slice(&chunk[..count]);
                    }
                    let request = String::from_utf8_lossy(&request);
                    let path = request.split_whitespace().nth(1).unwrap_or("/");
                    let (status, body) = match path {
                        "/frame" => ("200 OK", format!(r#"<!doctype html><html><body><label>名字<input id="name" aria-label="名字"></label><button onclick="document.querySelector('#result').textContent='已点击'">提交</button><p id="result">初始</p><iframe id="nested" src="http://127.0.0.1:{port}/nested"></iframe><script>console.warn('子帧警告')</script></body></html>"#)),
                        "/nested" => ("200 OK", "<!doctype html><label>嵌套<input aria-label='嵌套'></label>".into()),
                        "/fail" => ("503 Service Unavailable", "失败请求".into()),
                        "/slow" => {
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            ("200 OK", "延迟响应".into())
                        }
                        _ => ("200 OK", format!(r#"<!doctype html><html><head><title>回归页面</title></head><body><h1>初始标题</h1><input id="main"><iframe id="one" title="第一个" src="http://localhost:{port}/frame"></iframe><iframe id="two" title="第二个" src="http://localhost:{port}/frame"></iframe><script>fetch('/fail', {{ method: 'POST' }});</script></body></html>"#)),
                    };
                    let response = format!("HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        let profile = tempfile::tempdir().unwrap();
        let args = vec!["--headless=new".into(), "--no-sandbox".into(), "--remote-debugging-pipe".into(),
            "--site-per-process".into(), "--disable-gpu".into(), "--no-first-run".into(),
            format!("--user-data-dir={}", profile.path().display())];
        let (mut child, transport) = crate::transport::spawn_chromium_pipe(std::path::Path::new(&executable), &args).unwrap();
        let cdp = CdpClient::new(transport);
        let (events, _) = broadcast::channel(256);
        let session = BrowserSession::create("local-regression".into(), cdp, None,
            Arc::new(RwLock::new(UrlGuard::default())), false, true, 1280, 800, events, None).await.unwrap();
        let url = format!("http://127.0.0.1:{port}/main");
        op(&session, "goto", json!({"url": url, "options": {"waitUntil": "domcontentloaded"}})).await.unwrap();
        let first = json!([{"kind":"frame","selector":"#one"},{"kind":"role","role":"textbox","name":"名字"}]);
        let second = json!([{"kind":"frame","selector":"#two"},{"kind":"role","role":"textbox","name":"名字"}]);
        if let Err(error) = op(&session, "fill", json!({"chain": first, "value": "甲"})).await {
            let frame = session.root_frame(&session.resolve_tab(None).unwrap().target_id).await.unwrap();
            let detail = session.enter_frame(&frame, json!([{"kind":"css","selector":"#one"}]), true).await.err();
            panic!("首帧填写失败：{error}；定位诊断：{detail:?}");
        }
        op(&session, "fill", json!({"chain": second, "value": "乙"})).await.unwrap();
        assert_eq!(op(&session, "inputValue", json!({"chain": first})).await.unwrap(), "甲");
        assert_eq!(op(&session, "inputValue", json!({"chain": second})).await.unwrap(), "乙");
        // 同 URL 的两个 OOPIF 必须具有不同 target，且填充不应串到另一帧。
        assert!(session.sub_targets.lock().values().filter(|sub| sub.target_type == "iframe").count() >= 2);
        let nested = json!([{"kind":"frame","selector":"#two"},{"kind":"frame","selector":"#nested"},{"kind":"role","role":"textbox","name":"嵌套"}]);
        op(&session, "fill", json!({"chain": nested, "value": "内层"})).await.unwrap();
        assert_eq!(op(&session, "inputValue", json!({"chain": nested})).await.unwrap(), "内层");
        let full = session.snapshot_output(json!({}), SnapshotRequestMode::Full).await.unwrap();
        assert!(full.yaml.contains("[ref=f"), "跨帧快照必须输出帧限定引用：{}", full.yaml);
        assert!(full.yaml.contains("内层"), "快照必须包含嵌套 iframe 内容：{}", full.yaml);
        assert!(!full.truncated, "测试页面必须能完整感知：{}", full.yaml);
        assert_eq!(session.snapshot_output(json!({}), SnapshotRequestMode::Auto).await.unwrap().mode, SnapshotRenderMode::Unchanged);
        op(&session, "evaluate", json!({"expression": "document.querySelector('h1').textContent = '更新标题'", "isFunction": false})).await.unwrap();
        let diff = session.snapshot_output(json!({}), SnapshotRequestMode::Diff).await.unwrap();
        assert_eq!(diff.mode, SnapshotRenderMode::Diff);
        assert!(diff.yaml.lines().any(|line| line.starts_with('-') && line.contains("初始标题")));
        assert!(diff.yaml.contains("更新标题"));
        op(&session, "waitForURL", json!({"pattern": {"__regex": "/MAIN$", "flags": "i"}, "options": {"timeout": 200}})).await.unwrap();
        let main = json!([{"kind":"css","selector":"#main"}]);
        op(&session, "fill", json!({"chain": main, "value": "old"})).await.unwrap();
        op(&session, "keyboard", json!({"action":"press","key":"Control+a"})).await.unwrap();
        assert_eq!(session.human_copy_selection(false).await.unwrap().as_deref(), Some("old"));
        op(&session, "keyboard", json!({"action":"insertText","text":"new"})).await.unwrap();
        assert_eq!(op(&session, "inputValue", json!({"chain": main})).await.unwrap(), "new");
        assert!(session.recent_network_errors(100).iter().any(|entry| entry.method == "POST" && entry.url.ends_with("/fail") && entry.status == Some(503)));
        assert!(session.recent_console_logs(100).iter().any(|entry| entry.text.contains("子帧警告")));
        let mut stream = session.subscribe_screencast(None, None).await;
        while let Ok(event) = stream.rx.recv().await {
            if let ScreencastEvent::Frame { frame_id, jpeg, .. } = event {
                assert!(!jpeg.is_empty());
                session.ack_screencast_frame(frame_id).await;
                break;
            }
        }
        let second_stream = session.subscribe_screencast(None, None).await;
        assert!(second_stream.initial_frame.is_some(), "静态页重订阅必须有缓存首帧");
        let tab = session.state_snapshot().tabs[0].id.clone();
        session.human_new_tab(None).await.unwrap();
        session.human_switch_tab(&tab).await.unwrap();
        assert_eq!(session.screencast_target.lock().as_deref(), Some(session.resolve_tab(Some(&tab)).unwrap().cdp_session_id.as_str()));
        let guard = UploadGuard::new([]);
        let error = session.dispatch_script_op("evaluate", json!({"expression":"new Promise(() => {})", "isFunction":false}), &guard,
            &CancellationToken::new(), tokio::time::Instant::now() + Duration::from_millis(100), &mut Vec::new()).await.unwrap_err();
        assert!(matches!(error, BrowserError::Timeout(_)));
        assert_eq!(op(&session, "url", json!({})).await.unwrap(), url, "evaluate 超时不得销毁页面");
        let error = op(&session, "goto", json!({"url": format!("http://127.0.0.1:{port}/slow"), "options":{"timeout":100}})).await.unwrap_err();
        assert!(matches!(error, BrowserError::Timeout(_)), "导航应显式超时：{error}");
        drop(second_stream);
        drop(stream);
        session.close_all().await;
        child.kill().await.unwrap();
        server.abort();
    }).await.expect("本地浏览器回归超时");
}
