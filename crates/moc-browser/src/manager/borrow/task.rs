//! 每次工具调用只捕获一次许可代次。拾取命令不进入模型可见的分发器。
use super::*;
const SCRIPT: &str = concat!(
    "(()=>{",
    include_str!("../../../assets/inspect.js"),
    include_str!("../../../assets/borrow_picker.js"),
    include_str!("../../../assets/borrow_page.js"),
    "})()"
);
impl Page {
    pub(super) fn live(&self) -> bool {
        !self.dead.load(Ordering::Acquire) && self.cdp.is_alive()
    }
    pub(super) async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.cdp
            .call_session_timeout(&self.sid, method, params, Duration::from_secs(5))
            .await
    }
    async fn evaluate(&self, context: u64, expression: &str) -> Result<Value> {
        let result = self
            .call(
                "Runtime.evaluate",
                json!({"expression":expression,"contextId":context,"returnByValue":true,"silent":true}),
            )
            .await?;
        result["result"].get("value").cloned().ok_or_else(invalid)
    }
    pub(super) async fn initialize(&self, url: &str) -> Result<()> {
        let _guard = self.serial.lock().await;
        self.call("Page.enable", json!({})).await?;
        self.bind(Some(url)).await?;
        self.verify().await
    }
    async fn frame(&self) -> Result<Value> {
        let tree = self.call("Page.getFrameTree", json!({})).await?;
        let f = &tree["frameTree"]["frame"];
        if !self.live()
            || f["securityOrigin"] != self.origin
            || Url::parse(field(f, "url")?)
                .map_err(|_| invalid())?
                .origin()
                .ascii_serialization()
                != self.origin
        {
            return Err(invalid());
        }
        Ok(f.clone())
    }
    async fn bind(&self, initial: Option<&str>) -> Result<()> {
        let frame = self.frame().await?;
        if initial.is_some_and(|u| {
            u.split('#').next() != frame["url"].as_str().and_then(|s| s.split('#').next())
        }) {
            return Err(invalid());
        }
        let loader = field(&frame, "loaderId")?.to_owned();
        let res = self
            .call(
                "Page.createIsolatedWorld",
                json!({"frameId":field(&frame,"id")?,"worldName":self.world}),
            )
            .await?;
        let context = res["executionContextId"].as_u64().ok_or_else(invalid)?;
        if self.evaluate(context, SCRIPT).await? != true {
            return Err(invalid());
        }
        *self.document.write() = Some(Document { loader, context });
        Ok(())
    }
    async fn verify(&self) -> Result<()> {
        let frame = self.frame().await?;
        if !self
            .document
            .read()
            .as_ref()
            .is_some_and(|d| frame["loaderId"] == d.loader)
        {
            return Err(invalid());
        }
        Ok(())
    }
    pub(super) fn watch(self: &Arc<Self>) {
        let mut events = self.cdp.subscribe_reliable_control();
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                let Some(p) = weak.upgrade() else { return };
                if ev.method == "Target.detachedFromTarget" && ev.params["sessionId"] == p.sid {
                    break;
                }
                if ev.session_id.as_ref() != Some(&p.sid) {
                    continue;
                }
                match ev.method.as_str() {
                    "Inspector.detached" | "Inspector.targetCrashed" => break,
                    "Page.frameNavigated" if ev.params["frame"]["parentId"].is_null() => {
                        p.generation.fetch_add(1, Ordering::AcqRel);
                        if ev.params["frame"]["securityOrigin"] != p.origin {
                            break;
                        }
                        let _guard = p.serial.lock().await;
                        if p.bind(None).await.is_err() {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(p) = weak.upgrade() {
                p.stop().await;
            }
        });
    }
    pub(super) async fn stop(&self) {
        self.dead.store(true, Ordering::Release);
        let _guard = self.serial.lock().await;
        if self.locks.lock().is_none() {
            return;
        }
        if self.cdp.is_alive() {
            let doc = self.document.write().take();
            if let Some(doc) = doc {
                let _ = self
                    .evaluate(doc.context, "globalThis.__borrow('stop',{})")
                    .await;
            }
            let _ = self
                .cdp
                .call_timeout(
                    "Target.detachFromTarget",
                    json!({"sessionId":self.sid}),
                    Duration::from_secs(2),
                )
                .await;
        }
        self.cdp.disconnect();
        self.locks.lock().take();
    }
    async fn invoke(&self, op: &str, params: Value) -> Result<Value> {
        let context = self.document.read().as_ref().ok_or_else(invalid)?.context;
        let expr = format!(
            "globalThis.__borrow({},JSON.parse({}))",
            json!(op),
            json!(params.to_string())
        );
        self.evaluate(context, &expr).await
    }
    pub(super) async fn local(&self, op: &str, params: Value) -> Result<Value> {
        let _guard = self.serial.lock().await;
        self.verify().await?;
        let v = self.invoke(op, params).await?;
        self.verify().await?;
        Ok(v)
    }
}

pub struct BorrowTask {
    page: Arc<Page>,
    generation: u64,
    write: bool,
}
impl BorrowTask {
    pub fn can_write(&self) -> bool {
        self.write && self.check().is_ok()
    }
    pub(super) fn new(page: Arc<Page>) -> Result<Self> {
        let task = Self {
            generation: page.generation.load(Ordering::Acquire),
            write: page.write.load(Ordering::Acquire),
            page,
        };
        task.check()?;
        Ok(task)
    }
    pub fn check(&self) -> Result<()> {
        if self.page.live() && self.page.generation.load(Ordering::Acquire) == self.generation {
            Ok(())
        } else {
            Err(BrowserError::Cancelled)
        }
    }
    async fn validate(&self) -> Result<()> {
        self.check()?;
        self.page.verify().await?;
        self.check()
    }
    async fn step(&self, op: &str, params: Value) -> Result<Value> {
        self.validate().await?;
        let v = self.page.invoke(op, params).await?;
        self.check()?;
        Ok(v)
    }
    pub(super) async fn capture(&self, reference: Option<&Value>, full: bool) -> Result<String> {
        let _guard = self.page.serial.lock().await;
        let clip = self
            .step("clip", json!({"ref":reference,"full":full}))
            .await?;
        let mut params = json!({"format":"png","captureBeyondViewport":full,"fromSurface":true});
        if !clip.is_null() {
            params["clip"] = clip;
        }
        self.validate().await?;
        let result = self.page.call("Page.captureScreenshot", params).await?;
        self.validate().await?;
        Ok(field(&result, "data")?.to_owned())
    }
    pub async fn dispatch(
        &self,
        op: &str,
        params: Value,
        shots: &mut Vec<CapturedScreenshot>,
    ) -> Result<Value> {
        self.check()?;
        if !params["targetId"].is_null() && params["targetId"] != self.page.target {
            return Err(invalid());
        }
        let reference = match params.get("chain") {
            Some(chain) => match chain.as_array().map(|a| a.as_slice()) {
                Some([step]) if step["kind"] == "ref" && step["value"].is_string() => {
                    Some(&step["value"])
                }
                _ => return Err(invalid()),
            },
            None => None,
        };
        if op == "screenshot" {
            let image = self
                .capture(reference, params["options"]["fullPage"] == true)
                .await?;
            let png_bytes = STANDARD.decode(image).map_err(|_| invalid())?;
            let (width, height) = image::ImageReader::new(std::io::Cursor::new(&png_bytes))
                .with_guessed_format()?
                .into_dimensions()
                .map_err(|_| invalid())?;
            shots.push(CapturedScreenshot {
                png_bytes,
                width,
                height,
            });
            return Ok(json!({"width":width,"height":height}));
        }
        let _guard = self.page.serial.lock().await;
        let args = json!({"ref":reference,"value":params["value"].as_str().unwrap_or_default()});
        match op {
            "title" | "url" | "snapshot" | "innerText" | "textContent" | "isVisible"
            | "isEnabled" | "boundingBox" => self.step(op, args).await,
            "click" if self.write && reference.is_some() => self.step(op, args).await,
            "fill" if self.write && reference.is_some() => {
                // 每次事件都可能换节点或移走焦点，下一步重新核验权限和原节点。
                for stage in ["focus", "set", "input", "change"] {
                    self.step(stage, args.clone()).await?;
                }
                Ok(Value::Null)
            }
            _ => Err(BrowserError::InvalidArgument(
                "Personal tab: use snapshot, screenshot, or page.ref(id).click()/fill() with explicit permission. Ask the user to allow actions if read-only.".into(),
            )),
        }
    }
}
