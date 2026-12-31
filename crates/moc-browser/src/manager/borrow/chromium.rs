//! 仅显式指定测试二进制时运行；端口、站点与用户数据全部临时创建。
use super::*;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

async fn fixture_site() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut c, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = c.read(&mut [0; 4096]).await;
                let _=c.write_all(br#"HTTP/1.0 200 OK
Content-Type: text/html

<style>button,input{width:100px;height:50px}</style>
<script>
  window.down=window.clicks=0;
  window.addEventListener('pointerdown',()=>down++,true);
  window.onload=()=>document.title='Fixture ready';
</script>
<button onclick="clicks++">A</button><button onclick="clicks++">B</button><input onfocus="this.nextSibling.focus()"><input>"#).await;
            });
        }
    });
    url
}

async fn borrow_ready(c: &mut BorrowControl, url: &str, write: bool) {
    let key = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let tabs = c.list().await.unwrap();
            if let Some(tab) = tabs
                .as_array()
                .unwrap()
                .iter()
                .find(|tab| tab["url"] == url && tab["title"] == "Fixture ready")
            {
                break tab["id"].as_str().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    c.confirm(&key, write).await.unwrap();
}

#[tokio::test]
#[ignore = "需 MOC_TEST_CHROMIUM 指向隔离测试 Chromium"]
async fn real_picker() {
    let dir = tempfile::tempdir().unwrap();
    let url = fixture_site().await;
    let mut process = tokio::process::Command::new(std::env::var_os("MOC_TEST_CHROMIUM").unwrap())
        .args([
            "--headless",
            "--no-sandbox",
            "--remote-debugging-port=0",
            "--disable-dev-shm-usage",
        ])
        .arg(format!("--user-data-dir={}", dir.path().display()))
        .arg(&url)
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = tokio::io::BufReader::new(process.stderr.take().unwrap()).lines();
    let ws = loop {
        let line = lines.next_line().await.unwrap().unwrap();
        if let Some(ws) = line.strip_prefix("DevTools listening on ") {
            break ws.to_owned();
        }
    };
    let cfg = BrowserConfig {
        cdp_url: ws,
        ..Default::default()
    };
    let m = BrowserManager::new(cfg.clone());
    let mut c = m.borrow_control("test", cfg, None);
    c.dir = Some(dir.path().join("locks"));
    borrow_ready(&mut c, &url, false).await;
    let page = c.page.clone().unwrap();
    let eval = async |code: &str| {
        page.call(
            "Runtime.evaluate",
            json!({"expression":code,"returnByValue":true}),
        )
        .await
        .unwrap()["result"]["value"]
            .clone()
    };
    let click = async |x: i32, y: i32| {
        for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
            page.call(
                "Input.dispatchMouseEvent",
                json!({"type":kind,"x":x,"y":y,"button":"left","clickCount":1}),
            )
            .await
            .unwrap();
        }
    };
    click(40, 30).await;
    assert_eq!(eval("[down,clicks]").await, json!([1, 1]));
    eval("down=clicks=0").await;
    let readonly = m.borrow_task("test").unwrap().unwrap();
    let snapshot = readonly
        .dispatch("snapshot", json!({}), &mut vec![])
        .await
        .unwrap();
    assert_eq!(snapshot["items"][0]["name"], "A");
    let mut shots = vec![];
    readonly
        .dispatch("screenshot", json!({}), &mut shots)
        .await
        .unwrap();
    assert!(shots[0].width > 0);
    // 原文档已有活动指针时不能启用输入层；正文里未提交的值和缩放也不能被更改。
    eval("document.querySelectorAll('input')[1].value='draft'; document.body.style.zoom='1.03'")
        .await;
    eval(
        "document.querySelector('button').onpointerdown=e=>e.target.setPointerCapture(e.pointerId)",
    )
    .await;
    for kind in ["mousePressed", "mouseReleased"] {
        page.call("Input.dispatchMouseEvent",json!({"type":kind,"x":40,"y":30,"button":"left","buttons":if kind == "mousePressed" {1} else {0},"clickCount":1})).await.unwrap();
        if kind == "mousePressed" {
            assert_eq!(
                eval("document.querySelector('button').hasPointerCapture(1)").await,
                true
            );
            assert!(c.command(json!({"type":"pick"})).await.is_err());
            assert_eq!(eval("frames.length").await, 0);
        }
    }
    eval("down=clicks=0").await;
    eval("document.body.insertAdjacentHTML('beforeend','<iframe style=\"position:fixed;left:5px;top:90px\"></iframe>')").await;
    c.command(json!({"type":"pick"})).await.unwrap();
    click(50, 120).await;
    let finish=eval("(()=>{const r=document.querySelector('iframe[popover]').contentDocument.querySelector('button').getBoundingClientRect();return [r.x+5,r.y+5]})()").await;
    click(
        finish[0].as_f64().unwrap() as i32,
        finish[1].as_f64().unwrap() as i32,
    )
    .await;
    assert_eq!(c.poll().await.unwrap().unwrap()["items"], json!([]));
    eval("document.querySelector('iframe').remove()").await;
    c.command(json!({"type":"pick"})).await.unwrap();
    click(40, 30).await;
    page.call(
        "Input.dispatchKeyEvent",
        json!({"type":"keyDown","key":"Escape","code":"Escape","windowsVirtualKeyCode":27}),
    )
    .await
    .unwrap();
    assert_eq!(c.poll().await.unwrap().unwrap()["items"], json!([]));
    assert_eq!(eval("[down,clicks,frames.length]").await, json!([0, 0, 0]));
    let round = c.command(json!({"type":"pick"})).await.unwrap();
    click(40, 30).await;
    click(150, 30).await;
    click(250, 30).await;
    let xy=eval("(()=>{const r=document.querySelector('iframe').contentDocument.querySelector('button').getBoundingClientRect();return [r.x+5,r.y+5]})()").await;
    click(
        xy[0].as_f64().unwrap() as i32,
        xy[1].as_f64().unwrap() as i32,
    )
    .await;
    let picked = c.poll().await.unwrap().unwrap();
    assert_eq!(picked["round"], round["round"]);
    assert_eq!(picked["items"].as_array().unwrap().len(), 3);
    assert!(picked["items"][0]["image"].is_string());
    assert!(c.poll().await.unwrap().is_none());
    assert_eq!(eval("[down,clicks,frames.length]").await, json!([0, 0, 0]));
    assert_eq!(
        eval("[document.querySelectorAll('input')[1].value,document.body.style.zoom]").await,
        json!(["draft", "1.03"])
    );
    eval("document.querySelectorAll('input')[1].value='';document.querySelector('button').onpointerenter=function(){this.replaceWith(this.cloneNode(true))}").await;
    assert!(
        readonly
            .dispatch(
                "click",
                json!({"chain":[{"kind":"ref","value":picked["items"][0]["ref"]}]}),
                &mut vec![]
            )
            .await
            .is_err()
    );
    c.grant(true).unwrap();
    let task = m.borrow_task("test").unwrap().unwrap();
    let params = |i: usize| json!({"chain":[{"kind":"ref","value":picked["items"][i]["ref"]}],"value":"forbidden"});
    for i in 0..2 {
        task.dispatch("click", params(i), &mut vec![])
            .await
            .unwrap();
    }
    assert_eq!(eval("[down,clicks]").await, json!([0, 2]));
    eval("const b=document.querySelector('button');b.replaceWith(b.cloneNode(true))").await;
    assert!(
        task.dispatch("click", params(0), &mut vec![])
            .await
            .is_err()
    );
    assert!(task.dispatch("fill", params(2), &mut vec![]).await.is_err());
    assert_eq!(
        eval("document.querySelectorAll('input')[1].value").await,
        ""
    );
    click(150, 30).await;
    assert_eq!(eval("[down,clicks]").await, json!([1, 3]));
    // 在原节点聚焦与设置值之间撤权，阻断余下的每个步骤。
    let fourth = snapshot["items"][3]["ref"].clone();
    let fill = json!({"chain":[{"kind":"ref","value":fourth}],"value":"draft"});
    task.dispatch("fill", fill.clone(), &mut vec![])
        .await
        .unwrap();
    assert_eq!(
        eval("document.querySelectorAll('input')[1].value").await,
        "draft"
    );
    eval("document.querySelectorAll('input')[1].blur();document.querySelectorAll('input')[1].onfocus=()=>{const t=performance.now();while(performance.now()-t<150){}}").await;
    let mut attempt = fill;
    attempt["value"] = json!("must not be written");
    let mut images = vec![];
    let (outcome, _) = tokio::join!(task.dispatch("fill", attempt, &mut images), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        c.grant(false).unwrap();
    });
    assert!(outcome.is_err());
    assert_eq!(
        eval("document.querySelectorAll('input')[1].value").await,
        "draft"
    );
    c.grant(true).unwrap();
    let task = m.borrow_task("test").unwrap().unwrap();
    c.command(json!({"type":"pick"})).await.unwrap();
    eval("document.querySelector('iframe').style.setProperty('pointer-events','none','important')")
        .await;
    assert_eq!(c.poll().await.unwrap().unwrap()["type"], "unsupported");
    assert_eq!(eval("frames.length").await, 0);
    // 已在正文深处的小浮层进入顶层时既不增删节点，也不覆盖角落和中心的探测点。
    eval(r#"
        down=clicks=0;
        document.body.insertAdjacentHTML('beforeend', `<section><div><button popover="manual"
            style="inset:10px auto auto 10px;margin:0" onclick="clicks++">Popup</button></div></section>`);
        window.popup=document.querySelector('section button');
    "#).await;
    c.command(json!({"type":"pick"})).await.unwrap();
    click(150, 30).await;
    assert_eq!(
        eval("popup.showPopover(); [document.elementFromPoint(40,30)===popup,frames.length]").await,
        json!([true, 0])
    );
    let stopped = c.poll().await.unwrap().unwrap();
    assert_eq!(stopped["type"], "unsupported");
    assert_eq!(stopped["items"], json!([]));
    assert_eq!(eval("[down,clicks]").await, json!([0, 0]));
    eval("popup.hidePopover()").await;
    // 已按下时保留子文档捕获到抬起，不能把剩下的手势交给新浮层。
    c.command(json!({"type":"pick"})).await.unwrap();
    for kind in ["mousePressed", "mouseReleased"] {
        page.call("Input.dispatchMouseEvent", json!({"type":kind,"x":40,"y":30,"button":"left","buttons":if kind == "mousePressed" {1} else {0},"clickCount":1})).await.unwrap();
        if kind == "mousePressed" {
            assert_eq!(eval("popup.showPopover();frames.length").await, 1);
        }
    }
    assert_eq!(c.poll().await.unwrap().unwrap()["type"], "unsupported");
    assert_eq!(eval("[down,clicks,frames.length]").await, json!([0, 0, 0]));
    click(40, 30).await;
    assert_eq!(eval("[down,clicks]").await, json!([1, 1]));
    eval("popup.hidePopover();down=clicks=0").await;
    // 选取中挂载的开放影子树不会把 beforetoggle 传播到 document。
    c.command(json!({"type":"pick"})).await.unwrap();
    eval(
        r#"
        const host = document.createElement('div');
        host.attachShadow({ mode: 'open' }).append(popup);
        document.querySelector('section div').append(host);
        popup.showPopover();
    "#,
    )
    .await;
    assert_eq!(
        eval("[document.elementFromPoint(40,30)===host,frames.length,down,clicks]").await,
        json!([true, 0, 0, 0])
    );
    assert_eq!(c.poll().await.unwrap().unwrap()["type"], "unsupported");
    eval("popup.hidePopover();host.remove()").await;
    c.command(json!({"type":"pick"})).await.unwrap();
    let context = page.document.read().as_ref().unwrap().context;
    page.call(
        "Runtime.evaluate",
        json!({"contextId":context,"expression":"const now=Date.now(); Date.now=()=>now+10000;"}),
    )
    .await
    .unwrap();
    assert_eq!(c.poll().await.unwrap().unwrap()["type"], "unsupported");
    assert_eq!(eval("frames.length").await, 0);
    assert_eq!(eval("location.reload();true").await, true);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        task.dispatch("click", params(1), &mut vec![])
            .await
            .is_err()
    );
    let fresh = m.borrow_task("test").unwrap().unwrap();
    assert!(
        fresh
            .dispatch("click", params(1), &mut vec![])
            .await
            .is_err()
    );
    // 第二个只属于测试的 CDP 客户端观察原文档，断掉宿主后不能再依赖它发清理命令。
    let observer = CdpClient::new(
        CdpTransport::connect_websocket(&page.config.cdp_url)
            .await
            .unwrap(),
    );
    check_expiry(&mut c, &observer, false).await;
    borrow_ready(&mut c, &url, false).await;
    check_expiry(&mut c, &observer, true).await;
    check_handoff(&mut c, &observer, &url).await;
}

async fn check_expiry(c: &mut BorrowControl, observer: &CdpClient, freeze: bool) {
    let page = c.page.clone().unwrap();
    let task = c.manager.borrow_task("test").unwrap().unwrap();
    let target = observer
        .call(
            "Target.attachToTarget",
            json!({"targetId":page.target,"flatten":true}),
        )
        .await
        .unwrap();
    let sid = target["sessionId"].as_str().unwrap();
    c.command(json!({"type":"pick"})).await.unwrap();
    let eval = async |expression: &str| {
        observer
            .call_session(
                sid,
                "Runtime.evaluate",
                json!({"expression":expression,"returnByValue":true}),
            )
            .await
            .unwrap()["result"]["value"]
            .clone()
    };
    eval("down=clicks=0").await;
    // 真正冻结文档，冻结事件里推进隔离世界时钟。宿主失联后必须在恢复事件内清掉过期层。
    let context = page.document.read().as_ref().unwrap().context;
    let clock = if freeze {
        "document.addEventListener('freeze', () => {Date.now = () => now + 10000}, {once:true})"
    } else {
        "Date.now = () => now + 10000"
    };
    let expression = format!("const now = Date.now(); {clock}; true");
    let result = page
        .call(
            "Runtime.evaluate",
            json!({"contextId":context,"expression":expression}),
        )
        .await
        .unwrap();
    assert_eq!(result["result"]["value"], true);
    let lifecycle = async |state: &str| {
        observer
            .call_session(sid, "Page.setWebLifecycleState", json!({"state":state}))
            .await
            .unwrap();
    };
    if freeze {
        eval("document.addEventListener('freeze',()=>window.frozen=frames.length);document.addEventListener('resume',()=>window.resumed=frames.length)").await;
        lifecycle("frozen").await;
    }
    page.cdp.disconnect();
    assert!(task.check().is_err());
    if freeze {
        lifecycle("active").await;
        assert_eq!(eval("[window.frozen,window.resumed]").await, json!([1, 0]));
    } else {
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
    assert_eq!(eval("frames.length").await, 0);
    for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
        observer
            .call_session(
                sid,
                "Input.dispatchMouseEvent",
                json!({"type":kind,"x":40,"y":30,"button":"left","clickCount":1}),
            )
            .await
            .unwrap();
    }
    assert_eq!(eval("[down,clicks]").await, json!([1, 1]));
    c.disconnect().await;
    observer
        .call("Target.detachFromTarget", json!({"sessionId":sid}))
        .await
        .unwrap();
}

async fn check_handoff(c: &mut BorrowControl, observer: &CdpClient, url: &str) {
    let manager = c.manager.clone();
    let task = || manager.borrow_task("test").unwrap().unwrap();
    let first_button = async |task: &BorrowTask| {
        let data = task
            .dispatch("snapshot", json!({}), &mut vec![])
            .await
            .unwrap();
        json!({"chain":[{"kind":"ref","value":data["items"][0]["ref"]}]})
    };
    let returned = async |id: &str, url: &str| {
        let info = observer
            .call("Target.getTargetInfo", json!({"targetId":id}))
            .await
            .unwrap();
        assert_eq!(info["targetInfo"]["url"], url);
        assert_eq!(info["targetInfo"]["attached"], false);
    };
    borrow_ready(c, url, true).await;
    let old_page = c.page.clone().unwrap();
    let old_task = task();
    let old_ref = first_button(&old_task).await;
    c.command(json!({"type":"pick"})).await.unwrap();
    let second = format!("{url}second");
    observer
        .call("Target.createTarget", json!({"url":second}))
        .await
        .unwrap();
    borrow_ready(c, &second, true).await;
    let page = c.page.clone().unwrap();
    assert_ne!(old_page.target, page.target);
    returned(&old_page.target, url).await;
    assert!(old_task.check().is_err());
    assert!(
        old_task
            .dispatch("snapshot", json!({}), &mut vec![])
            .await
            .is_err()
    );
    let current = task();
    let button = first_button(&current).await;
    let click =
        async |task: &BorrowTask, args: Value| task.dispatch("click", args, &mut vec![]).await;
    assert!(click(&old_task, button.clone()).await.is_err());
    assert!(click(&current, old_ref).await.is_err());
    click(&current, button.clone()).await.unwrap();

    // 不同回环端口是真正的跨源导航；不依赖控制端主动断开才失效。
    let other = fixture_site().await;
    page.call("Page.navigate", json!({"url":other}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while page.locks.lock().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(!current.can_write());
    for (op, args) in [
        ("snapshot", json!({})),
        ("screenshot", json!({})),
        ("click", button),
    ] {
        assert!(current.dispatch(op, args, &mut vec![]).await.is_err());
    }
    assert!(c.grant(true).is_err());
    assert!(c.command(json!({"type":"capture"})).await.is_err());
    assert_eq!(c.poll().await.unwrap().unwrap()["type"], "ended");
    assert!(c.manager.borrow_task("test").unwrap().is_none());
    returned(&page.target, &other).await;
    borrow_ready(c, &other, false).await;
    assert_eq!(c.active().unwrap().target, page.target);
    let readonly = task();
    assert!(!readonly.can_write());
    let new_ref = first_button(&readonly).await;
    assert!(click(&current, new_ref).await.is_err());
    c.disconnect().await;
    returned(&page.target, &other).await;
}
