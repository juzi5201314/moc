//! 转写块模型：一次会话在 TUI 里的线性呈现单元。
//!
//! [`Entry`] 包着 [`Block`] 与内容版本号 `gen`：渲染缓存以 `(gen, 宽度)`
//! 为 key,块内容每次变化 `gen` 自增,流式增量只让**活动的那一块**缓存失效。
//! 协议的 `SessionUpdate` 在 `crate::event` 里被折叠成这些块。

use moc_protocol::ToolResult;
use moc_protocol::methods::{ToolDiff, ToolStatus};
use serde::{Deserialize, Serialize};

/// 转写内容的显示档位；工具全局只用隐藏／简略，完整档由单块点击进入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailLevel {
    /// 只留标题／摘要行。
    Hidden,
    /// 少量预览行：思考末尾 [`crate::render::scrollback::BRIEF_THINKING_ROWS`] 行、
    /// 工具正文 [`crate::render::scrollback::BRIEF_BODY_ROWS`] 行。
    #[default]
    Brief,
    /// 展示已交付正文，仍受输出预算与渲染上限约束。
    Full,
}

impl DetailLevel {
    /// 循环到下一档：隐藏 → 简略 → 完整 → 隐藏。
    pub fn next(self) -> Self {
        match self {
            Self::Hidden => Self::Brief,
            Self::Brief => Self::Full,
            Self::Full => Self::Hidden,
        }
    }

    /// 工具全局预设不展开全文；完整档只保留给单块视图。
    pub fn tool_preset(self) -> Self {
        match self {
            Self::Hidden => Self::Hidden,
            Self::Brief | Self::Full => Self::Brief,
        }
    }

    /// 档位的中文名（切换提示用）。
    pub fn label(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Hidden => moc_i18n::t!("tui.detail.hidden"),
            Self::Brief => moc_i18n::t!("tui.detail.brief"),
            Self::Full => moc_i18n::t!("tui.detail.full"),
        }
    }
}

/// 当前时刻的 UNIX 毫秒时间戳。
pub fn now_ms() -> u64 {
    let Ok(since_epoch) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
        return 0;
    };
    // u128 毫秒 → u64：毫秒计数到 u64 溢出是 5.8 亿年后的事
    u64::try_from(since_epoch.as_millis()).unwrap_or(u64::MAX)
}

static NEXT_LAYOUT_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static ENTRY_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) fn next_layout_epoch() -> u64 {
    NEXT_LAYOUT_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn bump_entry_revision() {
    ENTRY_REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn entry_revision() -> u64 {
    ENTRY_REVISION.load(std::sync::atomic::Ordering::Relaxed)
}

/// 转写条目：块 + 内容版本（渲染缓存 key 的一部分）。
#[derive(Debug, Clone)]
pub struct Entry {
    pub generation: u64,
    /// 新条目或非追加修改会换代；用于拒绝跨块、跨视图状态的后台布局。
    pub(crate) layout_epoch: u64,
    pub block: Block,
    /// 单块档位覆盖；`None` 表示跟随所在层的全局档位。
    pub level_override: Option<DetailLevel>,
    /// 块落地时刻（UNIX 毫秒）：用户消息与助手回复据此显示时间戳。
    /// `None` 表示无从得知（如从历史恢复的会话）。
    pub at_ms: Option<u64>,
    /// 该块所在提示的耗时（毫秒）：提示结束时回填到助手块，
    /// 渲染为 `Worked for` 尾注。
    pub elapsed_ms: Option<u64>,
    /// 正文里每张顶层表格的图表视图态（下标 = 表格序号）。
    ///
    /// 纯进程内视图态：不进会话文件、不随历史恢复回填；追加正文时
    /// 整表清空——表格内容变了，旧的图表数据立刻作废。
    pub charts: Vec<Option<TableChartState>>,
    /// 正文末尾参考链接是否已展开；`false` 时超上限的条目收进可点入口。
    ///
    /// 纯进程内视图态：不进会话文件；追加正文不重置——展开是用户主动
    /// 意图，链接列表随正文增长继续全量列出即可。
    pub links_expanded: bool,
}

impl Entry {
    pub fn new(block: Block) -> Self {
        bump_entry_revision();
        Self {
            generation: 0,
            layout_epoch: next_layout_epoch(),
            block,
            level_override: None,
            at_ms: None,
            elapsed_ms: None,
            charts: Vec::new(),
            links_expanded: false,
        }
    }

    /// 实时创建的块：带上落地时刻（历史恢复的块走 [`Entry::new`]，时间未知）。
    pub fn timed(block: Block) -> Self {
        Self {
            at_ms: Some(now_ms()),
            ..Self::new(block)
        }
    }

    /// 该块第 `table` 张顶层表格的图表态。
    pub fn table_chart(&self, table: usize) -> Option<&TableChartState> {
        self.charts.get(table).and_then(Option::as_ref)
    }

    /// 同上，可变访问：贴图时回填已编码的载荷。
    pub fn table_chart_mut(&mut self, table: usize) -> Option<&mut TableChartState> {
        self.charts.get_mut(table).and_then(Option::as_mut)
    }

    /// 设置/清除某张表格的图表态，并让渲染缓存失效。
    pub fn set_table_chart(&mut self, table: usize, state: Option<TableChartState>) {
        if self.charts.len() <= table {
            self.charts.resize_with(table + 1, || None);
        }
        self.charts[table] = state;
        self.touch();
    }

    /// 内容变化时统一走这里，保证缓存失效。
    pub(crate) fn touch(&mut self) {
        bump_entry_revision();
        self.generation += 1;
        self.layout_epoch = next_layout_epoch();
    }

    pub(crate) fn text_appended(&mut self) {
        bump_entry_revision();
        if !self.charts.is_empty() {
            self.layout_epoch = next_layout_epoch();
        }
        self.charts.clear();
        self.generation += 1;
    }

    /// 提示收尾：把结束时刻与耗时回填到助手块（`Worked for` 尾注 + 回复时间）。
    pub fn stamp_prompt(&mut self, at_ms: u64, elapsed_ms: u64) {
        if !matches!(self.block, Block::Assistant { .. }) {
            return;
        }
        self.at_ms = Some(at_ms);
        self.elapsed_ms = Some(elapsed_ms);
        self.touch();
    }

    /// 该块渲染用的档位：单块覆盖优先，否则用调用方给的层档位。
    pub fn level(&self, axis: DetailLevel) -> DetailLevel {
        self.level_override.unwrap_or(axis)
    }

    /// 切换单块档位：非完整 → 完整；完整 → 当前层的收起形态
    /// （简略层回到简略，其余回到隐藏）。目标与层档位相同时不留覆盖。
    pub fn toggle_level(&mut self, axis: DetailLevel) {
        if !self.block.foldable() {
            return;
        }
        let collapsed = if axis == DetailLevel::Brief {
            DetailLevel::Brief
        } else {
            DetailLevel::Hidden
        };
        self.level_override = match self.level(axis) {
            DetailLevel::Full => (collapsed != axis).then_some(collapsed),
            _ => Some(DetailLevel::Full),
        };
        self.touch();
    }

    /// 丢弃单块覆盖，让该块重新跟随所在层的全局档位。
    pub fn clear_level_override(&mut self) {
        if self.level_override.take().is_some() {
            self.touch();
        }
    }

    /// 续写流式文本（Assistant / Thinking）。
    ///
    /// 追加正文会让表格序号与内容漂移，已展开的图表必须整表作废（回到表格形态），
    /// 否则界面会残留更新前的旧图。
    pub fn push_text(&mut self, delta: &str) {
        match &mut self.block {
            Block::Assistant { text } | Block::Thinking { text, .. } => text.push_str(delta),
            _ => return,
        }
        self.text_appended();
    }

    /// 工具执行结束：回填终态。
    pub fn finish_tool(
        &mut self,
        status: ToolStatus,
        result: ToolResult,
        duration_ms: Option<u64>,
        diff: Option<ToolDiff>,
    ) {
        let Block::Tool(tool) = &mut self.block else {
            return;
        };
        tool.preview = None;
        tool.status = Some(status);
        tool.images = ToolImage::from_sources(result.images);
        tool.result = Some(result.content);
        tool.duration_ms = duration_ms;
        tool.diff = diff;
        tool.running = false;
        tool.progress = None;
        self.touch();
    }
}

/// 一次工具调用的落地信息：`ToolStarted` 的四个字段，建块用。
///
/// 名字与参数都是字符串，按位置传参在调用点极易错位，因此用具名字段承载。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallStart {
    /// 调用 ID。
    pub id: String,
    /// 工具名。
    pub name: String,
    /// 父调用 ID；`Some` 表示 `execute` 沙盒里发起、以该调用为父的嵌套调用。
    pub parent_id: Option<String>,
    /// 参数 JSON 原文（core 实际执行的那一份）。
    pub arguments: String,
}

/// 一张表格的图表视图态。
///
/// 存活期等于「块存在且正文没变」：正文追加时会整表清空。载荷按像素尺寸
/// 缓存，终端尺寸变了（`px` 不同）就重新栅格化——绝不缩放已有的图。
#[derive(Debug, Clone)]
pub struct TableChartState {
    /// 图表数据（类别、系列、单位、极性）。
    pub spec: moc_chart::ChartSpec,
    /// 已编码的图形载荷；`None` = 尚未贴过图。
    pub payload: Option<std::sync::Arc<crate::render::graphics::encode::Payload>>,
    /// 载荷对应的像素尺寸；与当前布局不一致即失效。
    pub px: (u32, u32),
    /// kitty 图像 ID（进程内唯一，放置/删除都靠它对齐）。
    pub image_id: u32,
    /// kitty 像素数据是否已传给终端；被删除后需置 `false`，滚回视口时重新传输。
    pub transmitted: bool,
    /// 后台正在渲染的 `(目标像素尺寸, 启动时刻)`；完成后回填 `payload` 并清为 `None`。
    pub rendering: Option<((u32, u32), std::time::Instant)>,
}

impl TableChartState {
    /// 是否正在后台光栅化/编码。
    pub fn is_rendering(&self) -> bool {
        self.rendering.is_some()
    }

    /// 后台渲染启动时刻（用于计算加载 spinner 帧）。
    pub fn rendering_started_at(&self) -> Option<std::time::Instant> {
        self.rendering.map(|(_, started)| started)
    }
}

/// 一次工具调用的终态：`ToolFinished` 去掉 `prompt_id` 后的字段，回填用。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallFinish {
    /// 调用 ID。
    pub id: String,
    /// 工具名；块缺席时用它命名。
    pub name: String,
    /// 父调用 ID；块缺席时用它建立嵌套关系。
    pub parent_id: Option<String>,
    /// 参数 JSON 原文；块缺席时用它填摘要。
    pub arguments: String,
    /// 终态。
    pub status: ToolStatus,
    /// 工具结果。
    pub result: ToolResult,
    /// 执行耗时。
    pub duration_ms: Option<u64>,
    /// 文件变更 diff。
    pub diff: Option<ToolDiff>,
}

/// 未执行的工具预览；确认身份后保留内容直到正式执行开始。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPreview {
    pub content: moc_protocol::ToolPreviewContent,
    pub queued: bool,
    /// 是否由 `execute` 脚本流式解析出的计划子调用。
    pub planned: bool,
}

/// 一次工具调用在转写里的状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallBlock {
    /// 调用 ID（与协议的 `tool_call_id` 一致）。
    pub id: String,
    /// 同一模型响应中的工具批次；历史记录按 assistant 条目恢复。
    pub batch_id: Option<String>,
    /// 父工具调用 ID；PTC 子调用据此在滚动区缩进展示。
    pub parent_id: Option<String>,
    /// 工具名。
    pub name: String,
    /// 参数 JSON 原文（core 执行时下发的那一份）。
    pub arguments: String,
    /// 终态；运行中为 `None`。
    pub status: Option<ToolStatus>,
    /// 工具结果文本。
    pub result: Option<String>,
    /// 文件变更 diff。
    pub diff: Option<ToolDiff>,
    /// 执行耗时。
    pub duration_ms: Option<u64>,
    /// 是否仍在执行。
    pub running: bool,
    /// 运行中工具的进度行（目前只有 `wait_agent` 推送）。
    pub progress: Option<Vec<moc_protocol::methods::ToolProgressRow>>,
    /// 后台 job ID（任务在后台存活期间挂着；前台命令与已结束任务为 `None`）。
    pub job_id: Option<String>,
    /// 生成中/待执行的临时预览，不计入工具执行结果。
    pub preview: Option<ToolPreview>,
    /// 实时输出（bash 前台任务的最新几行）。
    pub live_output: Option<String>,
    /// 结果携带的内联图片（含惰性缓存键，渲染期只查表）。
    pub images: Vec<ToolImage>,
}

/// 单条工具结果最多内联展示的图片数量。
pub const MAX_TOOL_IMAGES: usize = 4;

/// 工具结果里的一张图片：键在结果落地时算一次，渲染期只做哈希查表。
#[derive(Debug, Clone)]
pub struct ToolImage {
    /// 内容寻址的缓存键。
    pub key: crate::render::image::ImageKey,
    /// MIME 类型（`image/png` 等），回落文本时原样显示到终端。
    ///
    /// 展示用的这份已过滤控制字符；解码用的是下面那份原样值。
    pub media_type: std::sync::Arc<str>,
    /// 协议层给的原始 MIME：参与解码期的格式嗅探，不该被展示层的清洗改写。
    raw_media_type: std::sync::Arc<str>,
    /// 不含 `data:` 前缀的 base64 载荷。
    ///
    /// 只有真正会显示的前 [`MAX_TOOL_IMAGES`] 张保留：转写块活到会话结束，
    /// 给一张永远不显示的图留几 MB base64 就是纯占内存。
    pub data: Option<std::sync::Arc<str>>,
}

/// 图片的同一性只由缓存键决定：逐字节比 base64 在热路径上毫无意义。
impl PartialEq for ToolImage {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for ToolImage {}

impl ToolImage {
    /// 协议层图片 → 渲染层图片。
    ///
    /// 载荷按值接管（不克隆）：调用方拿到的是刚从协议层解析出来的 `Vec`。
    /// URL 来源对工具结果无意义，直接丢弃。
    pub fn from_sources(sources: Vec<moc_protocol::ImageSource>) -> Vec<Self> {
        let mut kept = 0usize;
        sources
            .into_iter()
            .filter_map(|source| {
                let moc_protocol::ImageSource::Base64 { media_type, data } = source else {
                    return None;
                };
                let key = crate::render::image::ImageKey::from_bytes(&media_type, &data);
                let keep_payload = kept < MAX_TOOL_IMAGES;
                if keep_payload {
                    kept += 1;
                }
                Some(Self {
                    key,
                    media_type: std::sync::Arc::from(sanitize_media_type(&media_type)),
                    raw_media_type: std::sync::Arc::from(media_type),
                    data: keep_payload.then(|| std::sync::Arc::from(data)),
                })
            })
            .collect()
    }

    /// 仅测试用：绕开 `from_sources`（那里要完整走一遍协议层载荷）。
    #[cfg(test)]
    pub fn for_test(
        key: crate::render::image::ImageKey,
        media_type: &str,
        data: Option<&str>,
    ) -> Self {
        Self {
            key,
            media_type: std::sync::Arc::from(media_type),
            raw_media_type: std::sync::Arc::from(media_type),
            data: data.map(std::sync::Arc::from),
        }
    }

    /// 解码工厂：交给 `ImageStore`，在后台线程里才真正构造载荷。
    ///
    /// 返回 `None` 表示载荷在落地时就被丢弃了（超出显示上限的那几张）。
    pub fn spec_factory(
        &self,
    ) -> Option<impl FnOnce() -> crate::render::image::ImageSourceSpec + Send + 'static> {
        let data = self.data.clone()?;
        let media_type = self.raw_media_type.clone();
        Some(move || crate::render::image::ImageSourceSpec::Base64 {
            media_type: media_type.as_ref().into(),
            data: data.as_ref().into(),
        })
    }
}

/// 系统便签的强调档：普通信息、需留意的警告、失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteTone {
    Info,
    Warn,
    Error,
}

impl NoteTone {
    /// 成败二元到档位的桥：调用方只持有 `error` 布尔时用。
    pub fn from_error(error: bool) -> Self {
        if error { Self::Error } else { Self::Info }
    }
}

/// 转写中的一个可渲染块。
#[derive(Debug, Clone)]
pub enum Block {
    /// 用户输入。
    User { text: String },
    /// 助手正文（markdown，流式拼接）。
    Assistant { text: String },
    /// 思维链（流式拼接；展示由全局开关与折叠状态共同决定）。
    Thinking {
        text: String,
        reasoning_tokens: Option<u64>,
        duration_ms: Option<u64>,
    },
    /// 一次工具调用。装箱收窄 Block：ToolCallBlock 近 300 字节，比其它变体大一个量级。
    Tool(Box<ToolCallBlock>),
    /// 其它代理投递进来的消息（IRC 卡片）。
    AgentMessage {
        meta: moc_protocol::methods::AgentMessageMeta,
        body: String,
    },
    /// 子代理交付的终态结果，不冒充本会话的工具调用或普通通知。
    AgentResult {
        meta: moc_protocol::methods::AgentResultMeta,
        body: String,
    },
    /// 已送达模型的任务通知：`body` 是模型看到的原文（剥掉 `<system-reminder>` 外壳）。
    JobNotice {
        job: moc_protocol::methods::JobInfo,
        body: String,
    },
    /// goal 自动续跑的一轮（带轮次标记的用户消息）。
    GoalRound {
        meta: moc_protocol::methods::GoalRoundMeta,
        body: String,
    },
    /// 蜂群调度器派发的系统唤醒（消息板更新、初始简报或内部任务）。
    SwarmWake {
        entry_id: Option<String>,
        meta: moc_protocol::methods::SwarmWakeMeta,
        body: String,
    },
    /// 系统提示（授权等待、错误、压缩等）。
    Note { text: String, tone: NoteTone },
}

impl Block {
    /// 任务通知块：剥掉投递外壳，块里只留模型可见的正文。
    pub fn job_notice(job: moc_protocol::methods::JobInfo, body: String) -> Self {
        let body = body
            .strip_prefix("<system-reminder>")
            .and_then(|text| text.strip_suffix("</system-reminder>"))
            .unwrap_or(&body)
            .to_owned();
        Block::JobNotice { job, body }
    }

    /// 块是否响应折叠切换。
    pub fn foldable(&self) -> bool {
        match self {
            Block::Thinking { .. }
            | Block::AgentMessage { .. }
            | Block::AgentResult { .. }
            | Block::JobNotice { .. }
            | Block::GoalRound { .. }
            | Block::SwarmWake { .. } => true,
            Block::Tool(tool) => tool.expandable(),
            Block::Note {
                tone: NoteTone::Error,
                text,
            } => text.contains('\n') || text.chars().count() > 120,
            Block::User { .. } | Block::Assistant { .. } | Block::Note { .. } => false,
        }
    }
}

impl ToolCallBlock {
    /// 工具是否有正文、媒体、通知或失败详情可供展示。
    pub fn has_body(&self) -> bool {
        if let Some(preview) = &self.preview {
            let content = &preview.content;
            return content.diff.is_some()
                || !content.todos.is_empty()
                || !content.entries.is_empty()
                || !content.body.trim().is_empty();
        }
        tool_body_policy(&self.name) != ToolBody::None
            || !self.images.is_empty()
            || self.has_notices()
            || self
                .status
                .is_some_and(|status| status != ToolStatus::Completed)
    }

    pub fn has_notices(&self) -> bool {
        self.result
            .as_deref()
            .is_some_and(|result| tool_notices(result).next().is_some())
    }

    pub fn expandable(&self) -> bool {
        if let Some(preview) = &self.preview {
            let policy = tool_body_policy(&self.name);
            if matches!(
                policy,
                ToolBody::None | ToolBody::Summary | ToolBody::AgentPreview
            ) {
                return false;
            }
            let content = &preview.content;
            return content.diff.is_some()
                || !content.todos.is_empty()
                || !content.entries.is_empty()
                || !content.body.trim().is_empty();
        }
        !matches!(
            tool_body_policy(&self.name),
            ToolBody::None | ToolBody::Summary | ToolBody::AgentPreview
        ) || !self.images.is_empty()
            || self.has_notices()
            || (self.name == "web_fetch" && self.result.is_some())
            || self
                .status
                .is_some_and(|status| status != ToolStatus::Completed)
    }
}

/// 工具正文在三个档位下的显示策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolBody {
    /// 成功且无图片时不显示正文（回显参数／致谢／模型向载荷类工具）。
    None,
    /// 隐藏、简略档无正文，完整档才显示（execute / 代码类脚本工具）。
    FullOnly,
    /// 不展示原始正文；通知常显，网页可简略预览，媒体按需展开。
    Summary,
    /// 固定的任务／交付报告开头预览，不可展开。
    AgentPreview,
    /// 简略档给预览，完整档全文（bash、edit 等有输出的工具）。
    Preview,
    /// todo 快照树：隐藏档不显示，简略档取前三项和后两项，完整档全展开。
    Todo,
}

/// 工具名 → 正文策略。未知工具默认走预览，只有明确无正文或只报数量的才单列。
pub(crate) fn tool_body_policy(name: &str) -> ToolBody {
    match name {
        "execute"
        | "browser_run"
            => ToolBody::FullOnly,
        "read" | "grep" | "find" | "web_fetch" | "image_gen" => ToolBody::Summary,
        "spawn_agent" | "yield" => ToolBody::AgentPreview,
        "todo" => ToolBody::Todo,
        "TodoReminder" | "skill" | "clm_context" | "list_agents" | "stop_agent" | "plan"
        | "exit_plan" | "report" => ToolBody::None,
        _ => ToolBody::Preview,
    }
}

/// 工具通知的严重级别：常规分页续读提示按信息降噪，截断、超限与不完整扫描按警告强调。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeTone {
    Info,
    Warn,
}

/// 区分常规分页续读提示与真正需要留意的截断/异常警告。
pub(crate) fn notice_tone(notice: &str) -> NoticeTone {
    let line = notice.trim_start();
    if (line.starts_with("[Showing lines ") && !line.contains("byte budget truncated"))
        || (line.starts_with("[… ") && line.contains(" more; "))
        || line.starts_with("[Continue with read ")
    {
        NoticeTone::Info
    } else {
        NoticeTone::Warn
    }
}

/// 只提取工具生成的通知形状，不把带行号的源码或普通匹配行当成警告。
pub(crate) fn tool_notices(result: &str) -> impl Iterator<Item = &str> {
    result.lines().filter(|line| {
        let line = line.trim_start();
        (line.starts_with("[… ")
            && (line.contains(" bytes omitted; full output: ") || line.contains(" more; ")))
            || line.starts_with("[Showing lines ")
            || line.starts_with("[File exceeds ")
            || line.starts_with("[Invalid UTF-8 ")
            || (line.starts_with("[Line ") && line.contains("content omitted;"))
            || line.starts_with("Lines shown as a size notice")
            || line.starts_with("[Long lines omitted;")
            || line.starts_with("[Continue with read ")
            || line.starts_with("[limit ")
            || line.starts_with("[Scan incomplete")
            || line.starts_with("[skipped ")
            || line.starts_with("[More matching files; continue with skip=")
            || line.starts_with("[Match budget reached in ")
            || line.starts_with("[namespace scan stopped after ")
            || line.starts_with("[The previous file exceeded the ")
            || line.starts_with("[Output truncated; edit anchors ")
            || (line.starts_with('[')
                && (line.contains(" matches shown; ")
                    || (line.contains(" files exceeded the ")
                        && line.ends_with("were not searched]"))
                    || line.ends_with(" more unreadable files skipped]")
                    || line.ends_with(" more unreadable entries skipped]")))
    })
}

/// 媒体类型只保留 `type/subtype` 里合法的那部分字符。
///
/// 这个字段会被原样写进终端（`[图片 image/png]`），而它来自 MCP / 模型输出；
/// 一个带 ESC 的字符串就能往终端里注入控制序列。图片正文本身早就是原样渲染的，
/// 但这一处是新加的写入口，顺手在这里堵住。
fn sanitize_media_type(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(64));
    for ch in raw.chars() {
        if out.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '+' | '-' | '_') {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "image/*".to_owned()
    } else {
        out
    }
}
