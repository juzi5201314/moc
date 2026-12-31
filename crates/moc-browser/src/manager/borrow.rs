//! 私有标签页只由发起连接持有；不加入 BrowserSession、自建页路由或事件广播。
use super::*;
use crate::CapturedScreenshot;
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Url;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::AtomicU64;
mod task;
pub use task::BorrowTask;
#[cfg(test)]
mod chromium;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, BrowserError>;
fn invalid() -> BrowserError {
    BrowserError::InvalidArgument("Tab or element expired. Select it again.".into())
}
fn token() -> String {
    format!(
        "{:016x}{:016x}",
        RandomState::new().hash_one(1),
        RandomState::new().hash_one(2)
    )
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().filter(|s| !s.is_empty()).ok_or_else(invalid)
}
fn lock(dir: &Path, kind: &str, id: &str) -> Result<File> {
    if id.is_empty() || id.len() > 112 {
        return Err(invalid());
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)?;
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid 无参数，只读取当前进程身份。
        if meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
            return Err(invalid());
        }
    }
    let name: String = id.bytes().map(|b| format!("{b:02x}")).collect();
    let mut opts = OpenOptions::new();
    opts.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(dir.join(format!("{kind}-{name}.lock")))?;
    fs4::FileExt::try_lock(&file).map_err(|e| match e {
        fs4::TryLockError::WouldBlock => BrowserError::Busy("Tab or conversation is in use".into()),
        fs4::TryLockError::Error(e) => e.into(),
    })?;
    Ok(file)
}
struct Choices {
    cdp: CdpClient,
    expires: Instant,
    infos: HashMap<String, Value>,
}
pub struct BorrowControl {
    manager: Arc<BrowserManager>,
    root: String,
    config: BrowserConfig,
    dir: Option<PathBuf>,
    own_origin: Option<String>,
    choices: Option<Choices>,
    page: Option<Arc<Page>>,
    round: Option<String>,
}
struct Document {
    loader: String,
    context: u64,
}
pub(super) struct Page {
    cdp: CdpClient,
    sid: String,
    target: String,
    origin: String,
    pub(super) config: BrowserConfig,
    title: String,
    world: String,
    document: RwLock<Option<Document>>,
    serial: Mutex<()>,
    generation: AtomicU64,
    write: AtomicBool,
    dead: AtomicBool,
    locks: parking_lot::Mutex<Option<[File; 2]>>,
}
impl BrowserManager {
    pub fn borrow_control(
        self: &Arc<Self>,
        root: &str,
        config: BrowserConfig,
        own_origin: Option<String>,
    ) -> BorrowControl {
        BorrowControl {
            manager: self.clone(),
            root: root.to_owned(),
            config,
            dir: moc_env_types::home_dir().map(|p| p.join(".moc-browser-locks")),
            own_origin,
            choices: None,
            page: None,
            round: None,
        }
    }
    pub fn borrow_task(&self, root: &str) -> Result<Option<BorrowTask>> {
        self.borrowed
            .read()
            .get(root)
            .map(|weak| BorrowTask::new(weak.upgrade().ok_or_else(invalid)?))
            .transpose()
    }
    pub async fn end_borrow(&self, root: &str) {
        let page = self.borrowed.write().remove(root).and_then(|w| w.upgrade());
        if let Some(p) = page {
            p.stop().await;
        }
    }
}
impl BorrowControl {
    async fn eligible(&self, info: &Value) -> Result<Url> {
        let id = field(info, "targetId")?;
        let title = info["title"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if info["type"] != "page"
            || !info["subtype"].is_null()
            || info["attached"] == true
            || title == "moc"
            || title.ends_with(" — moc")
            || title.ends_with(" · moc")
            || title.starts_with("moc · ")
        {
            return Err(invalid());
        }
        let raw = field(info, "url")?;
        let url = Url::parse(raw).map_err(|_| invalid())?;
        if !matches!(url.scheme(), "http" | "https")
            || self.own_origin.as_ref() == Some(&url.origin().ascii_serialization())
            || self
                .manager
                .state
                .lock()
                .await
                .sessions
                .values()
                .any(|s| s.session.owns_target(id))
        {
            return Err(invalid());
        }
        // 枚举不向外做 DNS 查询，仅在确认后异步复核所选站点。
        UrlGuard::new(&self.config.deny_domains).check(raw)?;
        Ok(url)
    }
    async fn list(&mut self) -> Result<Value> {
        self.choices = None;
        if !self.config.enabled || self.config.cdp_url.trim().is_empty() {
            return Err(BrowserError::Disabled);
        }
        let ws = resolve_cdp_ws_url(&self.config.cdp_url).await?;
        if !Url::parse(&ws).is_ok_and(|u| u.path().contains("/devtools/browser/")) {
            return Err(invalid());
        }
        let cdp = CdpClient::new(CdpTransport::connect_websocket(&ws).await?);
        let response = cdp.call("Target.getTargets", json!({})).await?;
        let mut infos = HashMap::new();
        let mut rows = vec![];
        for info in response["targetInfos"].as_array().ok_or_else(invalid)? {
            let Ok(url) = self.eligible(info).await else {
                continue;
            };
            let id = field(info, "targetId")?;
            match lock(self.dir.as_deref().ok_or_else(invalid)?, "target", id) {
                Ok(_) => {}
                Err(BrowserError::Busy(_)) => continue,
                Err(e) => return Err(e),
            }
            let key = token();
            let path = url
                .path()
                .split('/')
                .map(|s| if s.len() > 32 { "…" } else { s })
                .collect::<Vec<_>>()
                .join("/");
            rows.push(json!({"id":key,"title":title(info),"url":format!("{}{}",url.origin().ascii_serialization(),path.chars().take(80).collect::<String>())}));
            infos.insert(key, info.clone());
        }
        self.choices = Some(Choices {
            cdp,
            infos,
            expires: Instant::now() + Duration::from_secs(60),
        });
        Ok(Value::Array(rows))
    }
    async fn confirm(&mut self, key: &str, write: bool) -> Result<Value> {
        let choices = self
            .choices
            .as_ref()
            .filter(|c| Instant::now() < c.expires)
            .ok_or_else(invalid)?;
        let selected = choices.infos.get(key).ok_or_else(invalid)?.clone();
        let cdp = choices.cdp.clone();
        self.choices = None;
        self.disconnect().await;
        let id = field(&selected, "targetId")?;
        let dir = self.dir.as_deref().ok_or_else(invalid)?;
        let locks = [lock(dir, "root", &self.root)?, lock(dir, "target", id)?];
        // 在枚举时的原连接上核对，不根据端点别名重连或按标题匹配。
        let current = cdp
            .call("Target.getTargetInfo", json!({"targetId":id}))
            .await?;
        let info = &current["targetInfo"];
        if info["targetId"] != id
            || info["url"] != selected["url"]
            || info["browserContextId"] != selected["browserContextId"]
        {
            return Err(invalid());
        }
        let origin = self.eligible(info).await?.origin().ascii_serialization();
        UrlGuard::new(&self.config.deny_domains)
            .check_async(field(info, "url")?)
            .await?;
        let attached = cdp
            .call(
                "Target.attachToTarget",
                json!({"targetId":id,"flatten":true}),
            )
            .await?;
        let page = Arc::new(Page {
            cdp,
            sid: field(&attached, "sessionId")?.to_owned(),
            origin,
            target: id.into(),
            config: self.config.clone(),
            title: title(info),
            world: token(),
            document: Default::default(),
            serial: Mutex::new(()),
            generation: AtomicU64::new(1),
            write: AtomicBool::new(write),
            dead: AtomicBool::new(false),
            locks: parking_lot::Mutex::new(Some(locks)),
        });
        page.watch();
        if let Err(e) = page.initialize(field(info, "url")?).await {
            page.stop().await;
            return Err(e);
        }
        {
            let mut registry = self.manager.borrowed.write();
            if !page.live() {
                return Err(invalid());
            }
            registry.insert(self.root.clone(), Arc::downgrade(&page));
        }
        self.page = Some(page);
        self.status()
    }
    fn status(&self) -> Result<Value> {
        let p = self.active()?;
        Ok(json!({"type":"source","title":p.title,"write":p.write.load(Ordering::Acquire)}))
    }
    fn active(&self) -> Result<&Arc<Page>> {
        self.page.as_ref().filter(|p| p.live()).ok_or_else(invalid)
    }
    fn grant(&self, write: bool) -> Result<Value> {
        let p = self.active()?;
        p.write.store(false, Ordering::Release);
        p.generation.fetch_add(1, Ordering::AcqRel);
        p.write.store(write, Ordering::Release);
        self.status()
    }
    // 控制任务被取消时也要同步摘掉本代的弱引用，不能阻塞之后的自建页或新借用。
    fn retire(&mut self) -> Option<Arc<Page>> {
        self.round = None;
        let page = self.page.take()?;
        page.dead.store(true, Ordering::Release);
        let mut registry = self.manager.borrowed.write();
        if registry
            .get(&self.root)
            .is_some_and(|w| w.ptr_eq(&Arc::downgrade(&page)))
        {
            registry.remove(&self.root);
        }
        Some(page)
    }
    pub async fn disconnect(&mut self) {
        self.choices = None;
        if let Some(page) = self.retire() {
            page.stop().await;
        }
    }
    pub async fn command(&mut self, v: Value) -> Result<Value> {
        match field(&v, "type")? {
            "list" => Ok(json!({"type":"tabs","tabs":self.list().await?})),
            "confirm" => self.confirm(field(&v, "id")?, v["write"] == true).await,
            "grant" => self.grant(v["write"] == true),
            "disconnect" => {
                self.disconnect().await;
                Ok(json!({"type":"ended"}))
            }
            "pick" => {
                let round = token();
                self.active()?.local("pick", json!({"round":round})).await?;
                self.round = Some(round.clone());
                Ok(json!({"type":"picking","round":round}))
            }
            "validate" => {
                self.active()?
                    .local("validate", json!({"refs":v["refs"]}))
                    .await?;
                Ok(json!({"type":"valid","id":v["id"]}))
            }
            "capture" => {
                let task = BorrowTask::new(self.active()?.clone())?;
                let image = task.capture(None, false).await?;
                Ok(json!({"type":"capture","image":image}))
            }
            _ => Err(invalid()),
        }
    }
    pub async fn poll(&mut self) -> Result<Option<Value>> {
        if self
            .choices
            .as_ref()
            .is_some_and(|c| Instant::now() >= c.expires)
        {
            self.choices = None;
        }
        let Some(p) = self.page.clone() else {
            return Ok(None);
        };
        if !p.live() {
            self.disconnect().await;
            return Ok(Some(json!({"type":"ended"})));
        }
        let Some(round) = self.round.clone() else {
            return Ok(None);
        };
        let mut result = match p.local("poll", json!({"round":round})).await {
            Ok(v) => v,
            Err(e) => {
                self.round = None;
                return Err(e);
            }
        };
        if result.is_null() {
            return Ok(None);
        }
        self.round = None;
        if result["round"] != round {
            return Err(invalid());
        }
        let task = BorrowTask::new(p)?;
        for item in result["items"].as_array_mut().ok_or_else(invalid)? {
            if let Ok(image) = task.capture(Some(&item["ref"]), false).await {
                item["image"] = Value::String(image);
            }
        }
        task.check()?;
        Ok(Some(result))
    }
}
fn title(info: &Value) -> String {
    info["title"]
        .as_str()
        .unwrap_or_default()
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(96)
        .collect()
}
impl Drop for BorrowControl {
    fn drop(&mut self) {
        if let Some(page) = self.retire()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(async move { page.stop().await });
        }
    }
}
