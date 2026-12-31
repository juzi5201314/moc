//! 只提取展示字段的增量 JSON 扫描器；不构造临时可执行参数。
//!
//! 遵循最小渲染单位原则：
//! - 元数据字段（`path`、`description`、`pattern`、`url`、`op` 等）在引号或标量闭合后提交，
//!   避免流式生成中途出现半截路径段或触发高频标题动画重播；
//! - 正文/代码/diff/消息/任务文本按完整行（`\n` 或闭合引号）或完整条目提交，
//!   由后端直接投影为最终态的结构化预览（`calls`、`diff`、`todos`、`entries`）。

use super::script::ScriptPreview;
use moc_protocol::{
    DiffHunk, DiffLine, DiffLineKind, TodoItem, TodoPhase, TodoStatus, ToolDiff, ToolFileDiff,
    ToolPreviewContent, ToolPreviewEntry,
};
use std::collections::VecDeque;

const BODY_BYTES: usize = 32 * 1024;
const META_BYTES: usize = 1024;
const MAX_PREVIEW_LINES: usize = 256;
const MAX_SINGLE_LINE_BYTES: usize = 4096;
const MAX_EDIT_OPS: usize = 64;
const MAX_DELETE_LINES_PER_OP: u32 = 16;
const MAX_TODO_PHASES: usize = 32;
const MAX_TODO_ITEMS: usize = 128;
const MAX_SPAWN_TASKS: usize = 16;

fn sanitize_char(c: char) -> char {
    // 展示内容不能把终端控制序列带入 TUI。
    if c.is_control() && !matches!(c, '\n' | '\t') {
        '\u{FFFD}'
    } else {
        c
    }
}

/// 尾部窗口按字符淘汰，保证 UTF-8 边界；用于通用工具的 raw JSON 完整档回退预览。
#[derive(Default)]
struct Tail {
    chars: VecDeque<char>,
    bytes: usize,
    truncated: bool,
}
impl Tail {
    fn push(&mut self, c: char, limit: usize) {
        let c = sanitize_char(c);
        self.bytes += c.len_utf8();
        self.chars.push_back(c);
        while self.bytes > limit {
            self.bytes -= self.chars.pop_front().expect("窗口非空").len_utf8();
            self.truncated = true;
        }
    }
    fn text(&self) -> String {
        self.chars.iter().collect()
    }
}

/// 元数据字段：字符串或标量闭合后才对外可见，消除半截路径/关键词闪烁。
#[derive(Default)]
struct ClosedField {
    committed: String,
    pending: String,
    has_pending: bool,
    truncated: bool,
}
impl ClosedField {
    fn begin(&mut self) {
        self.pending.clear();
        self.has_pending = true;
    }
    fn reset_all(&mut self) {
        self.committed.clear();
        self.pending.clear();
        self.has_pending = false;
        self.truncated = false;
    }
    fn push(&mut self, c: char, limit: usize) {
        let c = sanitize_char(c);
        if self.pending.len().saturating_add(c.len_utf8()) <= limit {
            self.pending.push(c);
        } else {
            self.truncated = true;
        }
    }
    fn commit_replace(&mut self) {
        if !self.has_pending {
            return;
        }
        self.has_pending = false;
        self.committed = std::mem::take(&mut self.pending);
    }
    fn commit_append(&mut self, sep: &str, limit: usize) {
        if !self.has_pending {
            return;
        }
        self.has_pending = false;
        let item = std::mem::take(&mut self.pending);
        if item.is_empty() {
            return;
        }
        if !self.committed.is_empty() {
            if self.committed.len().saturating_add(sep.len()) <= limit {
                self.committed.push_str(sep);
            } else {
                self.truncated = true;
                return;
            }
        }
        for c in item.chars() {
            if self.committed.len().saturating_add(c.len_utf8()) <= limit {
                self.committed.push(c);
            } else {
                self.truncated = true;
                break;
            }
        }
    }
    fn text(&self) -> &str {
        &self.committed
    }
    fn is_empty(&self) -> bool {
        self.committed.is_empty()
    }
}

/// 头部有界的完整行缓冲：仅在收到 `\n` 或闭合引号时提交一行，保留头部避免长文件丢失开头。
#[derive(Default)]
struct LineBuffer {
    lines: Vec<String>,
    current: String,
    bytes: usize,
    has_pending: bool,
    truncated: bool,
}
impl LineBuffer {
    fn begin(&mut self) {
        self.lines.clear();
        self.current.clear();
        self.bytes = 0;
        self.has_pending = true;
        self.truncated = false;
    }
    fn push(&mut self, c: char) {
        if c == '\r' {
            return;
        }
        if c == '\n' {
            let line = std::mem::take(&mut self.current);
            self.push_line(line);
            return;
        }
        let c = sanitize_char(c);
        if self.lines.len() >= MAX_PREVIEW_LINES || self.bytes >= BODY_BYTES {
            self.truncated = true;
            return;
        }
        if self.current.len().saturating_add(c.len_utf8()) <= MAX_SINGLE_LINE_BYTES {
            self.current.push(c);
        } else {
            self.truncated = true;
        }
    }
    fn push_line(&mut self, line: String) {
        if self.lines.len() >= MAX_PREVIEW_LINES {
            self.truncated = true;
            return;
        }
        let cost = line
            .len()
            .saturating_add(usize::from(!self.lines.is_empty()));
        if self.bytes.saturating_add(cost) > BODY_BYTES {
            self.truncated = true;
            return;
        }
        self.bytes += cost;
        self.lines.push(line);
    }
    fn commit(&mut self) {
        if !self.has_pending {
            return;
        }
        self.has_pending = false;
        if !self.current.is_empty() {
            let tail = std::mem::take(&mut self.current);
            self.push_line(tail);
        }
    }
    fn joined(&self) -> String {
        self.lines.join("\n")
    }
    fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

struct StreamingEditOp {
    op: &'static str,
    from: Option<u32>,
    to: Option<u32>,
    after: Option<u32>,
    text: LineBuffer,
    closed: bool,
}
impl StreamingEditOp {
    fn new(op: &'static str) -> Self {
        Self {
            op,
            from: None,
            to: None,
            after: None,
            text: LineBuffer::default(),
            closed: false,
        }
    }
}

#[derive(Default)]
struct StreamingSpawnTask {
    title: ClosedField,
    task: LineBuffer,
}

#[derive(Default)]
struct StreamingTodoPhase {
    phase: ClosedField,
    items: Vec<TodoItem>,
}

#[derive(Clone, Copy, Default)]
enum Field {
    #[default]
    Ignore,
    Path,
    Cwd,
    Description,
    Subject,
    SubjectListItem,
    SubjectLine,
    Command,
    Code,
    Content,
    Report,
    Message,
    SingleTitle,
    SingleTask,
    SpawnTaskTitle,
    SpawnTaskBody,
    EditFrom,
    EditTo,
    EditAfter,
    EditText,
    TodoOp,
    Action,
    TodoRootPhase,
    TodoRootItem,
    TodoPhaseName,
    TodoPhaseItem,
}

#[derive(Clone, Copy, PartialEq)]
enum Context {
    Root,
    Edits,
    EditBucket(&'static str),
    Edit,
    Move,
    SubjectList,
    Tasks,
    TaskItem,
    Questions,
    QuestionItem,
    TodoList,
    TodoPhaseObj,
    TodoPhaseItems,
    TodoRootItems,
    Other,
}

struct Frame {
    context: Context,
    object: bool,
    key: String,
    wants_key: bool,
}

pub(super) struct JsonPreview {
    allow_script: bool,
    stack: Vec<Frame>,
    string: bool,
    key: bool,
    escaped: bool,
    unicode: Option<(u16, u8)>,
    high: Option<u16>,
    key_buffer: String,
    scalar: bool,
    scalar_buffer: String,
    field: Field,
    disabled: bool,
    /// `subject` 槽位的当前优先级：0 空、1 弱摘要（如 `message` 首行）、2 主目标字段。
    subject_priority: u8,
    raw: Tail,
    path: ClosedField,
    cwd: ClosedField,
    description: ClosedField,
    subject: ClosedField,
    command: LineBuffer,
    code: LineBuffer,
    content: LineBuffer,
    report: LineBuffer,
    message: LineBuffer,
    single_title: ClosedField,
    single_task: LineBuffer,
    spawn_tasks: Vec<StreamingSpawnTask>,
    edit_ops: Vec<StreamingEditOp>,
    action: ClosedField,
    todo_op: ClosedField,
    todo_root_phase: ClosedField,
    todo_root_task: ClosedField,
    todo_root_items: Vec<TodoItem>,
    todo_phases: Vec<StreamingTodoPhase>,
    todo_item_pending: ClosedField,
    todo_item_count: usize,
    script: Option<Box<ScriptPreview>>,
}

impl Default for JsonPreview {
    fn default() -> Self {
        Self::new(true)
    }
}

impl JsonPreview {
    fn new(allow_script: bool) -> Self {
        Self {
            allow_script,
            stack: Vec::new(),
            string: false,
            key: false,
            escaped: false,
            unicode: None,
            high: None,
            key_buffer: String::new(),
            scalar: false,
            scalar_buffer: String::new(),
            field: Field::Ignore,
            disabled: false,
            subject_priority: 0,
            raw: Tail::default(),
            path: ClosedField::default(),
            cwd: ClosedField::default(),
            description: ClosedField::default(),
            subject: ClosedField::default(),
            command: LineBuffer::default(),
            code: LineBuffer::default(),
            content: LineBuffer::default(),
            report: LineBuffer::default(),
            message: LineBuffer::default(),
            single_title: ClosedField::default(),
            single_task: LineBuffer::default(),
            spawn_tasks: Vec::new(),
            edit_ops: Vec::new(),
            action: ClosedField::default(),
            todo_op: ClosedField::default(),
            todo_root_phase: ClosedField::default(),
            todo_root_task: ClosedField::default(),
            todo_root_items: Vec::new(),
            todo_phases: Vec::new(),
            todo_item_pending: ClosedField::default(),
            todo_item_count: 0,
            script: None,
        }
    }

    /// 供 `ScriptPreview` 子调用使用：禁止嵌套启用脚本提取器，避免递归开销。
    pub(super) fn without_script() -> Self {
        Self::new(false)
    }

    pub(super) fn feed(&mut self, input: &str) {
        for c in input.chars() {
            self.raw.push(c, BODY_BYTES);
            if self.disabled {
                continue;
            }
            if self.string {
                self.string_char(c);
                continue;
            }
            if self.scalar {
                if matches!(c, ',' | '}' | ']') || c.is_whitespace() {
                    self.finish_scalar();
                } else {
                    self.push_scalar_char(c);
                    continue;
                }
            }
            match c {
                '"' => {
                    self.key = self.stack.last().is_some_and(|f| f.object && f.wants_key);
                    self.key_buffer.clear();
                    self.escaped = false;
                    self.unicode = None;
                    self.high = None;
                    if !self.key {
                        self.begin_value(true);
                    }
                    self.string = true;
                }
                '{' | '[' => {
                    // JSON 执行校验独立进行；展示的嵌套栈严格限制在 128 层。
                    if self.stack.len() == 128 {
                        self.disabled = true;
                        continue;
                    }
                    let (context, bucket_op) = match self.stack.last() {
                        None if c == '{' => (Context::Root, None),
                        Some(f) if f.context == Context::Root && c == '[' => match f.key.as_str() {
                            "glob" | "literals" | "urls" | "agent_ids" => {
                                (Context::SubjectList, None)
                            }
                            "tasks" => (Context::Tasks, None),
                            "questions" => (Context::Questions, None),
                            "list" => (Context::TodoList, None),
                            "items" => (Context::TodoRootItems, None),
                            _ => (Context::Other, None),
                        },
                        Some(f) if f.context == Context::Root && f.key == "edits" && c == '{' => {
                            (Context::Edits, None)
                        }
                        Some(f) if f.context == Context::Edits && c == '[' => {
                            match f.key.as_str() {
                                "replace" => (Context::EditBucket("replace"), None),
                                "insert" => (Context::EditBucket("insert"), None),
                                "delete" => (Context::EditBucket("delete"), None),
                                _ => (Context::Other, None),
                            }
                        }
                        Some(f)
                            if f.context == Context::TodoPhaseObj
                                && f.key == "items"
                                && c == '[' =>
                        {
                            (Context::TodoPhaseItems, None)
                        }
                        Some(f) if c == '{' => match f.context {
                            Context::EditBucket(op) => (Context::Edit, Some(op)),
                            Context::Root if f.key == "move" => (Context::Move, None),
                            Context::Tasks => (Context::TaskItem, None),
                            Context::Questions => (Context::QuestionItem, None),
                            Context::TodoList => (Context::TodoPhaseObj, None),
                            _ => (Context::Other, None),
                        },
                        _ => (Context::Other, None),
                    };
                    if matches!(
                        context,
                        Context::SubjectList | Context::Tasks | Context::Questions
                    ) {
                        self.subject.reset_all();
                        self.subject_priority = 2;
                    }
                    if context == Context::Edit
                        && let Some(op) = bucket_op
                        && self.edit_ops.len() < MAX_EDIT_OPS
                    {
                        self.edit_ops.push(StreamingEditOp::new(op));
                    }
                    if context == Context::TaskItem && self.spawn_tasks.len() < MAX_SPAWN_TASKS {
                        self.spawn_tasks.push(StreamingSpawnTask::default());
                    }
                    if context == Context::TodoPhaseObj && self.todo_phases.len() < MAX_TODO_PHASES
                    {
                        self.todo_phases.push(StreamingTodoPhase::default());
                    }
                    self.stack.push(Frame {
                        context,
                        object: c == '{',
                        key: String::new(),
                        wants_key: c == '{',
                    });
                    debug_assert!(self.stack.len() <= 128);
                }
                '}' | ']' => {
                    if let Some(frame) = self.stack.pop()
                        && frame.context == Context::Edit
                        && let Some(op) = self.edit_ops.last_mut()
                    {
                        op.closed = true;
                    }
                }
                ':' => {
                    if let Some(f) = self.stack.last_mut() {
                        f.wants_key = false;
                    }
                }
                ',' => {
                    if let Some(f) = self.stack.last_mut() {
                        f.wants_key = f.object;
                    }
                }
                c if c.is_whitespace() => {}
                _ => {
                    self.begin_value(false);
                    self.scalar = true;
                    self.scalar_buffer.clear();
                    self.push_scalar_char(c);
                }
            }
        }
    }

    fn begin_value(&mut self, is_string: bool) {
        self.field = match self.stack.last() {
            Some(f) if f.context == Context::Root => match f.key.as_str() {
                "path" | "file_path" | "output_path" => Field::Path,
                "cwd" => Field::Cwd,
                "description" => Field::Description,
                "command" => Field::Command,
                "code" => Field::Code,
                "content" => Field::Content,
                "report" => Field::Report,
                "action" => Field::Action,
                "op" => {
                    if self.subject_priority < 2 {
                        self.subject.reset_all();
                        self.subject_priority = 1;
                    }
                    Field::TodoOp
                }
                "phase" => Field::TodoRootPhase,
                "task" => Field::SingleTask,
                "title" => {
                    self.subject.reset_all();
                    self.subject_priority = 2;
                    Field::SingleTitle
                }
                "pattern" | "glob" | "name" | "target" | "agent_id" | "job_id" | "selector"
                | "reason" | "query" | "url" | "saved" | "run_id" | "hole" | "tool" | "channel" => {
                    self.subject.reset_all();
                    self.subject_priority = 2;
                    Field::Subject
                }
                "prompt" | "summary" | "objective" | "text" => {
                    if self.subject_priority < 2 {
                        self.subject.reset_all();
                        self.subject_priority = 1;
                        Field::SubjectLine
                    } else {
                        Field::Ignore
                    }
                }
                "message" => {
                    if self.subject_priority < 2 {
                        self.subject.reset_all();
                        self.subject_priority = 1;
                    }
                    Field::Message
                }
                _ => Field::Ignore,
            },
            Some(f) if f.context == Context::SubjectList => Field::SubjectListItem,
            Some(f) if f.context == Context::TaskItem && f.key == "title" => Field::SpawnTaskTitle,
            Some(f) if f.context == Context::TaskItem && f.key == "task" => Field::SpawnTaskBody,
            Some(f)
                if f.context == Context::QuestionItem
                    && f.key == "question"
                    && self.subject.is_empty() =>
            {
                Field::SubjectLine
            }
            Some(f) if f.context == Context::Edit => match f.key.as_str() {
                "from" => Field::EditFrom,
                "to" => Field::EditTo,
                "after" => Field::EditAfter,
                "text" => Field::EditText,
                _ => Field::Ignore,
            },
            Some(f) if f.context == Context::TodoPhaseObj && f.key == "phase" => {
                Field::TodoPhaseName
            }
            Some(f) if f.context == Context::TodoPhaseItems => Field::TodoPhaseItem,
            Some(f) if f.context == Context::TodoRootItems => Field::TodoRootItem,
            _ => Field::Ignore,
        };

        if !is_string {
            match self.field {
                Field::Path => self.path.begin(),
                Field::Cwd => self.cwd.begin(),
                Field::Description => self.description.begin(),
                Field::Subject | Field::SubjectListItem => self.subject.begin(),
                Field::Action => self.action.begin(),
                Field::TodoOp => {
                    if self.subject_priority == 1 {
                        self.subject.begin();
                    }
                    self.todo_op.begin();
                }
                Field::TodoRootPhase => self.todo_root_phase.begin(),
                Field::SingleTitle => {
                    self.subject.begin();
                    self.single_title.begin();
                }
                _ => {}
            }
            return;
        }

        match self.field {
            Field::Path => self.path.begin(),
            Field::Cwd => self.cwd.begin(),
            Field::Description => self.description.begin(),
            Field::Subject | Field::SubjectListItem | Field::SubjectLine => self.subject.begin(),
            Field::Command => self.command.begin(),
            Field::Code => {
                self.code.begin();
                if self.allow_script {
                    self.script = Some(Box::new(ScriptPreview::default()));
                }
            }
            Field::Content => self.content.begin(),
            Field::Report => self.report.begin(),
            Field::Message => {
                self.message.begin();
                if self.subject_priority == 1 {
                    self.subject.begin();
                }
            }
            Field::SingleTitle => {
                self.subject.begin();
                self.single_title.begin();
            }
            Field::SingleTask => {
                self.single_task.begin();
                self.todo_root_task.begin();
            }
            Field::SpawnTaskTitle => {
                self.subject.begin();
                if let Some(task) = self.spawn_tasks.last_mut() {
                    task.title.begin();
                }
            }
            Field::SpawnTaskBody => {
                if let Some(task) = self.spawn_tasks.last_mut() {
                    task.task.begin();
                }
            }
            Field::EditText => {
                if let Some(op) = self.edit_ops.last_mut() {
                    op.text.begin();
                }
            }
            Field::Action => self.action.begin(),
            Field::TodoOp => {
                if self.subject_priority == 1 {
                    self.subject.begin();
                }
                self.todo_op.begin();
            }
            Field::TodoRootPhase => self.todo_root_phase.begin(),
            Field::TodoPhaseName => {
                if let Some(phase) = self.todo_phases.last_mut() {
                    phase.phase.begin();
                }
            }
            Field::TodoPhaseItem | Field::TodoRootItem => self.todo_item_pending.begin(),
            Field::Ignore | Field::EditFrom | Field::EditTo | Field::EditAfter => {}
        }
    }

    fn push_scalar_char(&mut self, c: char) {
        if self.scalar_buffer.len() < 32 {
            self.scalar_buffer.push(c);
        }
        match self.field {
            Field::Path => self.path.push(c, META_BYTES),
            Field::Cwd => self.cwd.push(c, META_BYTES),
            Field::Description => self.description.push(c, META_BYTES),
            Field::Action => self.action.push(c, META_BYTES),
            Field::Subject | Field::SubjectListItem => self.subject.push(c, META_BYTES),
            _ => {}
        }
    }

    fn finish_scalar(&mut self) {
        self.scalar = false;
        let parsed_u32 = self.scalar_buffer.parse::<u32>().ok();
        match self.field {
            Field::EditFrom => {
                if let (Some(op), Some(n)) = (self.edit_ops.last_mut(), parsed_u32) {
                    op.from = Some(n);
                }
            }
            Field::EditTo => {
                if let (Some(op), Some(n)) = (self.edit_ops.last_mut(), parsed_u32) {
                    op.to = Some(n);
                }
            }
            Field::EditAfter => {
                if let (Some(op), Some(n)) = (self.edit_ops.last_mut(), parsed_u32) {
                    op.after = Some(n);
                }
            }
            Field::Path => self.path.commit_replace(),
            Field::Cwd => self.cwd.commit_replace(),
            Field::Description => self.description.commit_replace(),
            Field::Action => self.action.commit_replace(),
            Field::Subject => self.subject.commit_replace(),
            Field::SubjectListItem => self.subject.commit_append(" ", META_BYTES),
            _ => {}
        }
        self.scalar_buffer.clear();
        self.field = Field::Ignore;
    }

    fn finish_string_value(&mut self) {
        match self.field {
            Field::Path => self.path.commit_replace(),
            Field::Cwd => self.cwd.commit_replace(),
            Field::Description => self.description.commit_replace(),
            Field::Subject | Field::SubjectLine => self.subject.commit_replace(),
            Field::SubjectListItem => self.subject.commit_append(" ", META_BYTES),
            Field::Command => self.command.commit(),
            Field::Code => self.code.commit(),
            Field::Content => self.content.commit(),
            Field::Report => self.report.commit(),
            Field::Message => {
                self.message.commit();
                if self.subject_priority == 1 {
                    self.subject.commit_replace();
                }
            }
            Field::SingleTitle => {
                self.subject.commit_replace();
                self.single_title.commit_replace();
            }
            Field::SingleTask => {
                self.single_task.commit();
                self.todo_root_task.commit_replace();
            }
            Field::SpawnTaskTitle => {
                self.subject.commit_append(" · ", META_BYTES);
                if let Some(task) = self.spawn_tasks.last_mut() {
                    task.title.commit_replace();
                }
            }
            Field::SpawnTaskBody => {
                if let Some(task) = self.spawn_tasks.last_mut() {
                    task.task.commit();
                }
            }
            Field::EditText => {
                if let Some(op) = self.edit_ops.last_mut() {
                    op.text.commit();
                }
            }
            Field::Action => self.action.commit_replace(),
            Field::TodoOp => {
                if self.subject_priority == 1 {
                    self.subject.commit_replace();
                }
                self.todo_op.commit_replace();
            }
            Field::TodoRootPhase => self.todo_root_phase.commit_replace(),
            Field::TodoPhaseName => {
                if let Some(phase) = self.todo_phases.last_mut() {
                    phase.phase.commit_replace();
                }
            }
            Field::TodoPhaseItem => {
                self.todo_item_pending.commit_replace();
                let text = self.todo_item_pending.text().trim();
                if !text.is_empty()
                    && self.todo_item_count < MAX_TODO_ITEMS
                    && let Some(phase) = self.todo_phases.last_mut()
                {
                    phase.items.push(TodoItem {
                        task: text.to_owned(),
                        status: TodoStatus::Pending,
                        reason: None,
                    });
                    self.todo_item_count += 1;
                }
            }
            Field::TodoRootItem => {
                self.todo_item_pending.commit_replace();
                let text = self.todo_item_pending.text().trim();
                if !text.is_empty() && self.todo_item_count < MAX_TODO_ITEMS {
                    self.todo_root_items.push(TodoItem {
                        task: text.to_owned(),
                        status: TodoStatus::Pending,
                        reason: None,
                    });
                    self.todo_item_count += 1;
                }
            }
            Field::Ignore | Field::EditFrom | Field::EditTo | Field::EditAfter => {}
        }
        self.field = Field::Ignore;
    }

    fn output(&mut self, c: char) {
        if self.key {
            if self.key_buffer.len() < META_BYTES {
                self.key_buffer.push(c);
            }
            return;
        }
        match self.field {
            Field::Path => self.path.push(c, META_BYTES),
            Field::Cwd => self.cwd.push(c, META_BYTES),
            Field::Description => self.description.push(c, META_BYTES),
            Field::Action => self.action.push(c, META_BYTES),
            Field::Subject | Field::SubjectListItem => self.subject.push(c, META_BYTES),
            Field::SubjectLine => {
                if c == '\n' {
                    self.subject.commit_replace();
                    self.field = Field::Ignore;
                } else {
                    self.subject.push(c, META_BYTES);
                }
            }
            Field::Command => self.command.push(c),
            Field::Code => {
                self.code.push(c);
                if let Some(script) = &mut self.script {
                    script.push_char(c);
                }
            }
            Field::Content => self.content.push(c),
            Field::Report => self.report.push(c),
            Field::Message => {
                self.message.push(c);
                if self.subject_priority == 1 {
                    if c == '\n' {
                        self.subject.commit_replace();
                        self.subject_priority = 3; // 首行已定稿，不再被后续行覆盖
                    } else {
                        self.subject.push(c, META_BYTES);
                    }
                }
            }
            Field::SingleTitle => {
                self.subject.push(c, META_BYTES);
                self.single_title.push(c, META_BYTES);
            }
            Field::SingleTask => {
                self.single_task.push(c);
                self.todo_root_task.push(c, META_BYTES);
            }
            Field::SpawnTaskTitle => {
                self.subject.push(c, META_BYTES);
                if let Some(task) = self.spawn_tasks.last_mut() {
                    task.title.push(c, META_BYTES);
                }
            }
            Field::SpawnTaskBody => {
                if let Some(task) = self.spawn_tasks.last_mut() {
                    task.task.push(c);
                }
            }
            Field::EditText => {
                if let Some(op) = self.edit_ops.last_mut() {
                    op.text.push(c);
                }
            }
            Field::TodoOp => {
                if self.subject_priority == 1 {
                    self.subject.push(c, META_BYTES);
                }
                self.todo_op.push(c, META_BYTES);
            }
            Field::TodoRootPhase => self.todo_root_phase.push(c, META_BYTES),
            Field::TodoPhaseName => {
                if let Some(phase) = self.todo_phases.last_mut() {
                    phase.phase.push(c, META_BYTES);
                }
            }
            Field::TodoPhaseItem | Field::TodoRootItem => {
                self.todo_item_pending.push(c, META_BYTES);
            }
            Field::Ignore | Field::EditFrom | Field::EditTo | Field::EditAfter => {}
        }
    }

    fn string_char(&mut self, c: char) {
        if let Some((value, digits)) = self.unicode {
            let Some(digit) = c.to_digit(16) else {
                self.disabled = true;
                return;
            };
            let value = (value << 4) | digit as u16;
            if digits < 3 {
                self.unicode = Some((value, digits + 1));
                return;
            }
            self.unicode = None;
            if (0xD800..=0xDBFF).contains(&value) {
                self.high = Some(value);
            } else {
                let point = if let Some(high) = self.high.take() {
                    if !(0xDC00..=0xDFFF).contains(&value) {
                        self.disabled = true;
                        return;
                    }
                    0x10000 + ((u32::from(high) - 0xD800) << 10) + u32::from(value) - 0xDC00
                } else {
                    u32::from(value)
                };
                if let Some(c) = char::from_u32(point) {
                    self.output(c);
                }
            }
            return;
        }
        if self.escaped {
            self.escaped = false;
            let c = match c {
                'u' => {
                    self.unicode = Some((0, 0));
                    return;
                }
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                'b' => '\u{8}',
                'f' => '\u{c}',
                '"' => '"',
                '\\' => '\\',
                '/' => '/',
                _ => {
                    self.disabled = true;
                    return;
                }
            };
            self.output(c);
        } else {
            match c {
                '\\' => self.escaped = true,
                '"' => {
                    self.string = false;
                    if self.key {
                        if let Some(f) = self.stack.last_mut() {
                            f.key = std::mem::take(&mut self.key_buffer);
                        }
                    } else {
                        self.finish_string_value();
                    }
                    self.key = false;
                }
                _ => self.output(c),
            }
        }
    }

    fn pick_field<'a>(candidates: &[&'a ClosedField]) -> &'a ClosedField {
        candidates
            .iter()
            .copied()
            .find(|field| !field.is_empty())
            .unwrap_or_else(|| candidates[candidates.len() - 1])
    }

    fn write_diff(&self, path: &str) -> Option<ToolDiff> {
        if self.content.is_empty() {
            return None;
        }
        let lines = self
            .content
            .lines
            .iter()
            .enumerate()
            .map(|(i, text)| DiffLine {
                kind: DiffLineKind::Insert,
                old_no: None,
                new_no: Some((i + 1) as u32),
                text: text.clone(),
            })
            .collect();
        Some(ToolDiff {
            files: vec![ToolFileDiff {
                path: path.to_owned(),
                hunks: vec![DiffHunk {
                    old_start: 0,
                    new_start: 1,
                    lines,
                }],
            }],
            truncated: self.content.truncated,
        })
    }

    fn edit_diff(&self, path: &str) -> Option<ToolDiff> {
        let mut hunks = Vec::new();
        let mut remaining = MAX_PREVIEW_LINES;
        let mut truncated = false;
        for op in &self.edit_ops {
            if remaining == 0 {
                truncated = true;
                break;
            }
            if op.text.truncated {
                truncated = true;
            }
            match op.op {
                "insert" | "replace" => {
                    if op.text.is_empty() {
                        continue;
                    }
                    let base = if op.op == "insert" {
                        op.after.map(|a| a.saturating_add(1))
                    } else {
                        op.from
                    };
                    let mut lines = Vec::new();
                    for (i, text) in op.text.lines.iter().enumerate() {
                        if remaining == 0 {
                            truncated = true;
                            break;
                        }
                        remaining -= 1;
                        lines.push(DiffLine {
                            kind: DiffLineKind::Insert,
                            old_no: None,
                            new_no: base.map(|b| b.saturating_add(i as u32)),
                            text: text.clone(),
                        });
                    }
                    if !lines.is_empty() {
                        hunks.push(DiffHunk {
                            old_start: op.from.or(op.after).unwrap_or(0),
                            new_start: base.unwrap_or(1),
                            lines,
                        });
                    }
                }
                "delete" => {
                    let Some(from) = op.from else {
                        continue;
                    };
                    if !op.closed && op.to.is_none() {
                        continue;
                    }
                    let to = op.to.unwrap_or(from).max(from);
                    let count = to.saturating_sub(from).saturating_add(1);
                    let capped = count.min(MAX_DELETE_LINES_PER_OP).min(remaining as u32);
                    if count > capped {
                        truncated = true;
                    }
                    let mut lines = Vec::with_capacity(capped as usize);
                    for offset in 0..capped {
                        lines.push(DiffLine {
                            kind: DiffLineKind::Delete,
                            old_no: Some(from.saturating_add(offset)),
                            new_no: None,
                            text: String::new(),
                        });
                    }
                    remaining -= lines.len();
                    if !lines.is_empty() {
                        hunks.push(DiffHunk {
                            old_start: from,
                            new_start: from,
                            lines,
                        });
                    }
                }
                _ => {}
            }
        }
        if hunks.is_empty() {
            return None;
        }
        Some(ToolDiff {
            files: vec![ToolFileDiff {
                path: path.to_owned(),
                hunks,
            }],
            truncated,
        })
    }

    fn todos(&self) -> Vec<TodoPhase> {
        if !self.todo_phases.is_empty() {
            return self
                .todo_phases
                .iter()
                .filter(|phase| !phase.items.is_empty())
                .map(|phase| TodoPhase {
                    phase: phase.phase.text().to_owned(),
                    items: phase.items.clone(),
                })
                .collect();
        }
        if !self.todo_root_items.is_empty() {
            return vec![TodoPhase {
                phase: self.todo_root_phase.text().to_owned(),
                items: self.todo_root_items.clone(),
            }];
        }
        Vec::new()
    }

    fn todo_target(&self) -> String {
        let op = self.todo_op.text();
        let effective_op = if !op.is_empty() {
            op
        } else if !self.todo_phases.is_empty() {
            "init"
        } else if !self.todo_root_items.is_empty() && !self.todo_root_phase.is_empty() {
            "append"
        } else if !self.todo_root_items.is_empty() {
            "init"
        } else {
            return String::new();
        };
        let count: usize = if !self.todo_phases.is_empty() {
            self.todo_phases.iter().map(|p| p.items.len()).sum()
        } else {
            self.todo_root_items.len()
        };
        match effective_op {
            "init" if count > 0 => format!("init {count} tasks"),
            "append" => {
                let phase = self.todo_root_phase.text();
                let head = if phase.is_empty() {
                    "append".to_owned()
                } else {
                    format!("append {phase}")
                };
                if count > 0 {
                    format!("{head} · {count} items")
                } else {
                    head
                }
            }
            "rm" => {
                let target = if !self.todo_root_task.is_empty() {
                    self.todo_root_task.text()
                } else {
                    self.todo_root_phase.text()
                };
                if target.is_empty() {
                    "rm".to_owned()
                } else {
                    format!("rm {target}")
                }
            }
            other => other.to_owned(),
        }
    }

    fn entries(&self, name: &str) -> Vec<ToolPreviewEntry> {
        match name {
            "spawn_agent" => {
                if !self.spawn_tasks.is_empty() {
                    self.spawn_tasks
                        .iter()
                        .filter(|task| !task.task.is_empty())
                        .map(|task| ToolPreviewEntry {
                            label: task.title.text().to_owned(),
                            text: task.task.joined(),
                        })
                        .collect()
                } else if !self.single_task.is_empty() {
                    vec![ToolPreviewEntry {
                        label: self.single_title.text().to_owned(),
                        text: self.single_task.joined(),
                    }]
                } else {
                    Vec::new()
                }
            }
            "yield" => {
                if !self.report.is_empty() {
                    vec![ToolPreviewEntry {
                        label: String::new(),
                        text: self.report.joined(),
                    }]
                } else {
                    Vec::new()
                }
            }
            "message_agent" => {
                if !self.message.is_empty() {
                    vec![ToolPreviewEntry {
                        label: String::new(),
                        text: self.message.joined(),
                    }]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn content(&self, name: &str) -> ToolPreviewContent {
        let target_field = match name {
            "read" | "write" | "edit" => Self::pick_field(&[&self.path, &self.subject, &self.cwd]),
            "image_gen" => Self::pick_field(&[&self.path, &self.subject]),
            "bash" | "execute" | "browser_run" => Self::pick_field(&[&self.path, &self.cwd]),
            "grep"
            | "find"
            | "skill"
            | "web_fetch"
            | "todo"
            | "clm_context"
            | "spawn_agent"
            | "wait_agent"
            | "message_agent"
            | "stop_agent"
            | "retry_agent"
            | "ask"
            | "sidekick"
            | "plan"
            | "report"
            | "post_message"
            | "read_board"
            | "create_goal"
            | "browser_snapshot"
            | "browser_screenshot"
            | "browser_pause_for_user" => Self::pick_field(&[&self.subject, &self.path, &self.cwd]),
            _ => Self::pick_field(&[&self.path, &self.subject, &self.cwd]),
        };
        let target = match name {
            "todo" => self.todo_target(),
            "job" => {
                let op = self.todo_op.text();
                let id = self.subject.text();
                if !op.is_empty() && !id.is_empty() && id != op {
                    format!("{op} {id}")
                } else {
                    Self::pick_field(&[&self.todo_op, &self.subject])
                        .text()
                        .to_owned()
                }
            }
            "swarm" => {
                let action = self.action.text();
                let subject = self.subject.text();
                if !action.is_empty() && !subject.is_empty() && subject != action {
                    format!("{action} {subject}")
                } else {
                    Self::pick_field(&[&self.action, &self.subject])
                        .text()
                        .to_owned()
                }
            }
            "update_goal" => self.action.text().to_owned(),
            _ => target_field.text().to_owned(),
        };

        let (body, language, body_truncated) = match name {
            "bash" => (
                self.command.joined(),
                Some("bash".into()),
                self.command.truncated,
            ),
            "execute" | "browser_run" => (
                self.code.joined(),
                Some("javascript".into()),
                self.code.truncated,
            ),
            "write" => (self.content.joined(), None, self.content.truncated),
            // 元数据与结构化内置工具已通过 target/diff/todos/entries 按最小渲染单位投影，
            // 不再回退吐出逐字符变动的 raw JSON（避免单个 read 调用触发数十次全量预览帧）。
            "edit"
            | "read"
            | "grep"
            | "find"
            | "skill"
            | "web_fetch"
            | "todo"
            | "clm_context"
            | "spawn_agent"
            | "wait_agent"
            | "list_agents"
            | "message_agent"
            | "stop_agent"
            | "retry_agent"
            | "ask"
            | "sidekick"
            | "plan"
            | "exit_plan"
            | "yield"
            | "job"
            | "image_gen"
            | "report"
            | "get_goal"
            | "create_goal"
            | "update_goal"
            | "swarm"
            | "read_board"
            | "post_message"
            | "swarm_wait"
            | "browser_snapshot"
            | "browser_screenshot"
            | "browser_pause_for_user"
            | "browser_close" => (String::new(), None, false),
            _ => (self.raw.text(), Some("json".into()), self.raw.truncated),
        };

        let calls = if name == "execute" {
            self.script
                .as_ref()
                .map(|script| script.calls())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let diff = match name {
            "write" => self.write_diff(&target),
            "edit" => self.edit_diff(&target),
            _ => None,
        };
        let todos = if name == "todo" {
            self.todos()
        } else {
            Vec::new()
        };
        let entries = self.entries(name);
        let diff_truncated = diff.as_ref().is_some_and(|d| d.truncated);

        ToolPreviewContent {
            target,
            summary: self.description.text().to_owned(),
            body,
            language,
            truncated: body_truncated
                || diff_truncated
                || target_field.truncated
                || self.description.truncated,
            calls,
            diff,
            todos,
            entries,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_json_chunk_boundaries_and_metadata() {
        let input = r#"{"code":"中文\n\"x\"\\\uD83D\uDE00","description":"说明","path":"a.rs"}"#;
        for split in input.char_indices().map(|(i, _)| i).chain([input.len()]) {
            let mut p = JsonPreview::default();
            p.feed(&input[..split]);
            p.feed(&input[split..]);
            let view = p.content("execute");
            assert_eq!(view.body, "中文\n\"x\"\\😀", "split={split}");
            assert_eq!(view.target, "a.rs");
            assert_eq!(view.summary, "说明");
        }
        let mut p = JsonPreview::default();
        for c in input.chars() {
            p.feed(&c.to_string());
        }
        assert_eq!(p.content("execute").body, "中文\n\"x\"\\😀");
    }

    #[test]
    fn preview_json_holds_incomplete_metadata_and_partial_lines_until_min_unit() {
        let mut p = JsonPreview::default();
        p.feed(r#"{"path":"crates/moc-core/src/"#);
        let mid_read = p.content("read");
        assert_eq!(mid_read.target, "", "未闭合路径不应闪出半截目录名");
        assert_eq!(
            mid_read.body, "",
            "元数据工具未闭合期间不应回退吐出 raw JSON"
        );
        p.feed(r#"lib.rs"}"#);
        let done_read = p.content("read");
        assert_eq!(done_read.target, "crates/moc-core/src/lib.rs");
        assert_eq!(done_read.body, "");

        let mut w = JsonPreview::default();
        w.feed(r#"{"path":"a.rs","content":"fn main() {"#);
        assert!(w.content("write").diff.is_none(), "未满一行不应提前渲染");
        w.feed(r#"\n  println!(\"hi\");"#);
        let mid = w.content("write");
        let lines = &mid.diff.as_ref().unwrap().files[0].hunks[0].lines;
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "fn main() {");
        assert_eq!(lines[0].new_no, Some(1));
        w.feed(r#"\n}"}"#);
        let done = w.content("write");
        let lines = &done.diff.as_ref().unwrap().files[0].hunks[0].lines;
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1].text, "  println!(\"hi\");");
        assert_eq!(lines[2].text, "}");
    }

    #[test]
    fn preview_json_edits_diff_and_bounded_write() {
        let mut p = JsonPreview::default();
        p.feed(r#"{"edits":{"delete":[{"from":2,"to":3}],"insert":[{"after":4,"text":"新行\n第二行\n"}]},"move":{"target_path":"new.rs"},"path":"old.rs"}"#);
        let view = p.content("edit");
        assert_eq!(view.target, "old.rs");
        let diff = view.diff.expect("edit 应产出结构化 diff");
        assert_eq!(diff.files[0].hunks.len(), 2);
        assert_eq!(diff.files[0].hunks[0].lines.len(), 2);
        assert_eq!(diff.files[0].hunks[0].lines[0].kind, DiffLineKind::Delete);
        assert_eq!(diff.files[0].hunks[0].lines[0].old_no, Some(2));
        assert_eq!(diff.files[0].hunks[1].lines[0].kind, DiffLineKind::Insert);
        assert_eq!(diff.files[0].hunks[1].lines[0].new_no, Some(5));
        assert_eq!(diff.files[0].hunks[1].lines[0].text, "新行");
        assert_eq!(diff.files[0].hunks[1].lines[1].text, "第二行");

        let mut p = JsonPreview::default();
        p.feed(r#"{"content":""#);
        for _ in 0..BODY_BYTES {
            p.feed("中");
        }
        p.feed(r#"","path":"late.rs"}"#);
        let view = p.content("write");
        assert!(view.body.len() <= BODY_BYTES);
        assert!(view.truncated);
        assert_eq!(view.target, "late.rs");
    }

    #[test]
    fn preview_json_extracts_tool_targets_incrementally() {
        let cases = [
            ("grep", r#"{"pattern":"anchorTo","path":"src"}"#, "anchorTo"),
            (
                "grep",
                r#"{"literals":["fn(","x{"],"path":"src"}"#,
                "fn( x{",
            ),
            (
                "find",
                r#"{"glob":["*.rs","*.ts"],"path":"crates"}"#,
                "*.rs *.ts",
            ),
            (
                "read",
                r#"{"glob":["*.rs"],"path":"crates/moc-web/src/lib.rs"}"#,
                "crates/moc-web/src/lib.rs",
            ),
            (
                "web_fetch",
                r#"{"urls":["https://example.com/a","https://example.com/b"]}"#,
                "https://example.com/a https://example.com/b",
            ),
            (
                "spawn_agent",
                r#"{"tasks":[{"title":"Inspect"},{"title":"Verify"}]}"#,
                "Inspect · Verify",
            ),
            (
                "message_agent",
                r#"{"message":"hi\nmore","target":"worker-1"}"#,
                "worker-1",
            ),
            (
                "sidekick",
                r#"{"message":"first line\nsecond line"}"#,
                "first line",
            ),
            (
                "ask",
                r#"{"questions":[{"question":"Choose A or B?"},{"question":"Second?"}]}"#,
                "Choose A or B?",
            ),
            (
                "todo",
                r#"{"op":"init","list":[{"phase":"P1","items":["A","B"]}]}"#,
                "init 2 tasks",
            ),
            ("job", r#"{"op":"wait","job_id":"job_1"}"#, "wait job_1"),
            ("job", r#"{"job_id":"job_2","op":"output"}"#, "output job_2"),
            ("job", r#"{"op":"list"}"#, "list"),
            (
                "swarm",
                r#"{"action":"add","name":"verifier","summary":"Run checks"}"#,
                "add verifier",
            ),
            (
                "swarm",
                r#"{"name":"parser","action":"kill"}"#,
                "kill parser",
            ),
            ("swarm", r#"{"action":"status"}"#, "status"),
            (
                "post_message",
                r#"{"channel":"design","text":"hello\nmore"}"#,
                "design",
            ),
            ("read_board", r#"{"channel":"main"}"#, "main"),
            (
                "image_gen",
                r#"{"prompt":"cute cat","output_path":"assets/cat.png"}"#,
                "assets/cat.png",
            ),
            (
                "image_gen",
                r#"{"prompt":"cute cat\nwith hat"}"#,
                "cute cat",
            ),
            (
                "report",
                r#"{"tool":"edit","summary":"bad anchor"}"#,
                "edit",
            ),
            (
                "create_goal",
                r#"{"objective":"Finish migration\nDetails"}"#,
                "Finish migration",
            ),
            (
                "update_goal",
                r#"{"action":"complete","goal_id":"g1"}"#,
                "complete",
            ),
            ("wait_agent", r#"{"agent_ids":["a1","a2"]}"#, "a1 a2"),
        ];
        for (name, input, expected) in cases {
            let mut p = JsonPreview::default();
            p.feed(input);
            assert_eq!(p.content(name).target, expected, "tool={name}");
        }
    }

    #[test]
    fn preview_json_streams_execute_subcalls_todos_and_entries() {
        // execute: 仅在达到最小渲染单位（完整调用或长正文完整行）时产出子调用；注释/字符串/正则不误报。
        let script = r#"
// tools.read({ path: "fake.rs" })
const note = "tools.bash({ command: 'nope' })";
const re = /tools\.grep\("no"\)/g;
const p = "src/lib.rs";
const [a, b] = await Promise.all([
  tools.read({ path: p, offset: 1, limit: 50 }),
  tools.grep({ pattern: "ToolPreview", path: "crates" }),
  tools["mcp__demo__search"]({ query: "hi" }),
]);
await tools.read({ path: "src/" + dynamicName });
await tools.edit({
  path: "src/a.rs",
  edits: { replace: [{ from: 10, to: 11, text: "fn ok() {\n  1\n}\n" }] }
});
"#;
        let payload = serde_json::json!({
            "description": "Inspect and edit",
            "code": script
        })
        .to_string();

        // 半截 read 调用未闭合时不提前露出
        let cut = payload.find("offset").unwrap();
        let mut partial = JsonPreview::default();
        partial.feed(&payload[..cut]);
        assert!(partial.content("execute").calls.is_empty());

        // 全量喂入后提取出全部 5 个真实调用
        let mut full = JsonPreview::default();
        for c in payload.chars() {
            full.feed(&c.to_string());
        }
        let view = full.content("execute");
        assert_eq!(view.summary, "Inspect and edit");
        assert_eq!(view.calls.len(), 5);
        assert_eq!(view.calls[0].name, "read");
        assert_eq!(view.calls[0].target, "src/lib.rs");
        assert!(view.calls[0].arguments.contains("\"offset\":1"));
        assert!(view.calls[0].complete);
        assert_eq!(view.calls[1].name, "grep");
        assert_eq!(view.calls[1].target, "ToolPreview");
        assert_eq!(view.calls[2].name, "mcp__demo__search");
        assert_eq!(view.calls[2].target, "hi");
        // 动态拼接的 path 被丢弃，不展示截断的 "src/"
        assert_eq!(view.calls[3].name, "read");
        assert_eq!(view.calls[3].target, "");
        // 嵌套 edit 携带结构化 diff
        assert_eq!(view.calls[4].name, "edit");
        assert_eq!(view.calls[4].target, "src/a.rs");
        let edit_diff = view.calls[4].diff.as_ref().expect("嵌套 edit 应有 diff");
        assert_eq!(edit_diff.files[0].hunks[0].lines[0].text, "fn ok() {");
        assert_eq!(edit_diff.files[0].hunks[0].lines[0].new_no, Some(10));

        // 长正文子调用（write）在 `)` 闭合前只要写出完整行就立即流式露出
        let mut streaming_write = JsonPreview::default();
        streaming_write.feed(
            r#"{"description":"Write file","code":"await tools.write({ path: \"a.ts\", content: \"const x = 1;\\nconst y = 2;\\npartial"#,
        );
        let sw = streaming_write.content("execute");
        assert_eq!(sw.calls.len(), 1);
        assert!(!sw.calls[0].complete);
        assert_eq!(sw.calls[0].name, "write");
        assert_eq!(sw.calls[0].target, "a.ts");
        let wlines = &sw.calls[0].diff.as_ref().unwrap().files[0].hunks[0].lines;
        assert_eq!(wlines.len(), 2);
        assert_eq!(wlines[0].text, "const x = 1;");
        assert_eq!(wlines[1].text, "const y = 2;");

        // todo 逐条提交完整任务
        let mut todo = JsonPreview::default();
        todo.feed(r#"{"op":"init","list":[{"phase":"Plan","items":["First","Sec"#);
        let t_mid = todo.content("todo");
        assert_eq!(t_mid.todos.len(), 1);
        assert_eq!(t_mid.todos[0].items.len(), 1);
        assert_eq!(t_mid.todos[0].items[0].task, "First");

        // yield / spawn_agent / message_agent 按完整行产出 entries
        let mut y = JsonPreview::default();
        y.feed(r###"{"report":"## Summary\n\nAll good.\nincomplete"###);
        let yv = y.content("yield");
        assert_eq!(yv.entries.len(), 1);
        assert_eq!(yv.entries[0].text, "## Summary\n\nAll good.");
    }
}
