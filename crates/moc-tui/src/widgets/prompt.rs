//! 输入框状态与编辑逻辑：多行编辑、历史、粘贴 chip 与图片 chip。
//!
//! 大粘贴（≥ 4 行或 1,000 字符）收成 `[paste#N]` 内部占位，显示为 `#N` 胶囊；
//! 图片收成 `[image#N]` 占位，发送时拆成 `InputPart::Image`。占位是普通
//! 文本——光标、选择、发送展开都以纯文本运算，不需要幽灵字符协议。
//!
//! 历史文本保留 `[image#N]` 占位；提交时把被引用的 chip 收进
//! [`PromptState::archived_images`]，召回时按占位 id 换发新 id 挂回。

use moc_i18n::t;
use moc_protocol::ImageSource;
use moc_protocol::methods::InputPart;
use unicode_segmentation::UnicodeSegmentation;

use crate::history::HISTORY_MAX;
use crate::render::wrap::str_width;

/// 粘贴达到该行数时 chip 化，与 Web 保持一致。
const PASTE_CHIP_LINES: usize = 4;
/// 按 Unicode 标量计数，避免中文和 emoji 提前触发阈值。
const PASTE_CHIP_CHARS: usize = 1_000;
/// 已提交图片存档的总字节上限：单张图可上 20 MiB，不限顶会把常驻内存顶爆。
const ARCHIVE_MAX_BYTES: usize = 24 * 1024 * 1024;

/// 把字节偏移吸附到最近的字符边界。
///
/// 光标（[`PromptState::cursor`] 与模态内联输入）恒以字节偏移表示，且必须
/// 落在字符边界：切片、`insert`、`remove` 都按这个不变量取下标。
pub(crate) fn clamp_cursor(text: &str, cursor: usize) -> usize {
    let mut cursor = cursor.min(text.len());
    while cursor > 0 && !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    cursor
}

/// 光标左移一个字符；已在行首时停在 0。
pub(crate) fn cursor_prev(text: &str, cursor: usize) -> usize {
    let cursor = clamp_cursor(text, cursor);
    text[..cursor]
        .char_indices()
        .next_back()
        .map_or(0, |(index, _)| index)
}

/// 光标右移一个字符；已在行尾时停在末尾。
pub(crate) fn cursor_next(text: &str, cursor: usize) -> usize {
    let cursor = clamp_cursor(text, cursor);
    text[cursor..]
        .chars()
        .next()
        .map_or(cursor, |ch| cursor + ch.len_utf8())
}

/// 文本粘贴 chip。
#[derive(Debug, Clone)]
pub(crate) struct PasteChip {
    pub id: u32,
    pub content: std::sync::Arc<str>,
    pub lines: usize,
    pub characters: usize,
}

/// 图片 chip（剪贴板读到的图像）。
#[derive(Debug, Clone)]
pub struct ImageChip {
    pub id: u32,
    pub media_type: String,
    /// base64 载荷。
    pub data: String,
}

/// 输入框状态。
#[derive(Default)]
pub struct PromptState {
    pub text: String,
    /// 光标（字节偏移，恒在字符边界）。
    pub cursor: usize,
    pastes: Vec<PasteChip>,
    pub images: Vec<ImageChip>,
    /// 本会话已提交的图片数；内部 chip id 只用于还原载荷，粘贴文本不占图片编号。
    pub(crate) image_base: usize,
    /// 取回的独立提示不能再次解释为命令、Shell 或 Steer。
    pub independent: bool,
    pub mode: Option<moc_protocol::PromptMode>,
    /// `/plan` 胶囊的预选强度；发送前不修改会话配置。
    pub plan_grill: moc_protocol::GrillIntensity,
    /// 已从队列取回的独立草稿，直到明确提交或清空才删除磁盘副本。
    pub(crate) recovery: Option<std::path::PathBuf>,
    // 远端附件的文件路径、精度及图片源不一定能由本地剪贴板芯片表示。
    references: Vec<(String, InputPart)>,
    /// 已提交消息引用过的图片 chip：历史里的 `[image#N]` 召回时靠它还原。
    /// 以历史正文指纹为键，跨进程载入的同号占位不会错绑到别的图片；
    /// 进程级内存数据，不持久化；重启后载入的旧条目占位仅显示为 `[图片]`。
    archived_images: Vec<(u128, ImageChip)>,
    histories: Vec<crate::history::HistoryText>,
    history_disabled: bool,
    /// 当前浏览的历史位置；`None` = 编辑最新输入。
    history_cursor: Option<usize>,
    /// 浏览历史时暂存的编辑中草稿。
    stash: String,
    next_chip_id: u32,
    /// 最近一次逐字键入后的光标：光标仍停在这里时，覆盖它的引用 token 还在输入中，不成形为控件。
    pub typed_at: Option<usize>,
    /// 当前文本里引用控件的字节范围（升序、不重叠）；光标整体跨过、删除整体删掉。
    /// 由主输入框在处理按键前按最新文本同步（[`crate::refs::prompt_refs`]），文本一变即作废。
    atomic: Vec<std::ops::Range<usize>>,
}

impl PromptState {
    pub fn from_text(text: String) -> Self {
        let cursor = text.len();
        Self {
            text,
            cursor,
            ..Default::default()
        }
    }

    pub fn from_queue(prompt: &moc_protocol::QueuePrompt) -> Option<Self> {
        let mut draft = Self {
            independent: true,
            mode: prompt.mode,
            image_base: prompt
                .input
                .iter()
                .find_map(|part| match part {
                    InputPart::Image { number, .. } => *number,
                    _ => None,
                })
                .unwrap_or(1)
                .saturating_sub(1),
            ..Self::default()
        };
        for part in &prompt.input {
            let label = match part {
                InputPart::Text { text } => {
                    draft.text.push_str(text);
                    continue;
                }
                InputPart::File { name, .. } => format!("file:{name}"),
                InputPart::Image { .. } => "image".to_owned(),
            };
            let marker = format!("[{label}#{}]", draft.chip_id());
            draft.text.push_str(&marker);
            draft.references.push((marker, part.clone()));
        }
        draft.cursor = draft.text.len();
        (draft.preview_parts() == prompt.input).then_some(draft)
    }

    /// 排队或编辑草稿时如果另有图片先提交，只平移当前草稿中的图片引用。
    pub(crate) fn set_image_base(&mut self, base: usize) {
        let old = std::mem::replace(&mut self.image_base, base);
        if old == base || !self.text.contains("[image#") {
            return;
        }
        let count = crate::refs::placeholders(&self.text)
            .into_iter()
            .filter(|(_, kind, id)| {
                *kind == crate::refs::RefKind::Image && self.has_image_marker(*id)
            })
            .count();
        let moved = |n: usize| (n > old && n - old <= count).then(|| base + (n - old));
        let before = moc_shared::attach::remap_image_refs(&self.text[..self.cursor], moved);
        self.text = moc_shared::attach::remap_image_refs(&self.text, moved);
        self.cursor = self.text.floor_char_boundary(before.len());
        for (_, part) in &mut self.references {
            if let InputPart::Image {
                number: Some(n), ..
            } = part
                && let Some(next) = moved(*n)
            {
                *n = next;
            }
        }
        self.break_history_browse();
    }

    /// 与引用控件一致：只认行首完整命令，仍在键入的命令名不算胶囊。
    pub fn has_plan_chip(&self) -> bool {
        let head = self.text.trim_start();
        let Some(rest) = head.strip_prefix("/plan") else {
            return false;
        };
        let range = self.text.len() - head.len()..=self.text.len() - rest.len();
        !self.independent
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
            && !(self.typed_at == Some(self.cursor) && range.contains(&self.cursor))
    }

    /// 检查展开后的首字符，不复制长粘贴正文，避免 `!!` 被送入 steering。
    pub fn is_bash_command(&self) -> bool {
        if self.independent {
            return false;
        }
        if self.text.starts_with('!') {
            return true;
        }
        self.text
            .strip_prefix("[paste#")
            .and_then(|rest| rest.split_once(']'))
            .and_then(|(id, _)| id.parse::<u32>().ok())
            .and_then(|id| self.pastes.iter().find(|paste| paste.id == id))
            .is_some_and(|paste| paste.content.starts_with('!'))
    }

    /// 只读展开文本粘贴；命令分流必须早于任何输入历史写入。
    ///
    /// 转写展示使用会话图片序号，不暴露输入框内部的占位 ID。
    pub fn expanded_text(&self) -> String {
        let mut text = self.text.clone();
        let mut number = self.image_base;
        let mut replacements = Vec::new();
        for (range, kind, id) in crate::refs::placeholders(&text) {
            if kind == crate::refs::RefKind::Image && self.has_image_marker(id) {
                number += 1;
                replacements.push((range, number));
            }
        }
        for (range, number) in replacements.into_iter().rev() {
            text.replace_range(range, &format!("[image#{number}]"));
        }
        self.expand_all_chips(&text)
    }

    pub(crate) fn has_image_marker(&self, id: u32) -> bool {
        self.images.iter().any(|chip| chip.id == id)
            || self.references.iter().any(|(marker, part)| {
                matches!(part, InputPart::Image { .. }) && *marker == format!("[image#{id}]")
            })
    }

    /// 移出当前草稿而不复制图片，也不带走输入历史。
    pub fn take_draft(&mut self) -> Self {
        self.break_history_browse();
        Self {
            text: std::mem::take(&mut self.text),
            cursor: std::mem::take(&mut self.cursor),
            pastes: std::mem::take(&mut self.pastes),
            images: std::mem::take(&mut self.images),
            independent: std::mem::take(&mut self.independent),
            mode: self.mode.take(),
            plan_grill: std::mem::take(&mut self.plan_grill),
            recovery: self.recovery.take(),
            references: std::mem::take(&mut self.references),
            next_chip_id: self.next_chip_id,
            image_base: self.image_base,
            history_disabled: self.history_disabled,
            ..Default::default()
        }
    }

    /// 提交输入：把可复用的最终文本记入历史，再把草稿移交给调用方。
    ///
    /// 历史留在输入框自身（[`Self::take_draft`] 不带走历史）：草稿发送后即被丢弃，
    /// 在草稿上记历史等于没记。返回的文本是写入历史的那条，供调用方持久化；
    /// 连续重复或空输入返回 `None`。
    pub fn take_submitted_draft(&mut self) -> (Self, Option<String>) {
        let recorded = self.record_history();
        (self.take_draft(), recorded)
    }

    pub fn restore_draft(&mut self, mut draft: Self) {
        draft.history_disabled = self.history_disabled;
        std::mem::swap(&mut self.histories, &mut draft.histories);
        std::mem::swap(&mut self.archived_images, &mut draft.archived_images);
        // 草稿挂出期间本框可能又发过新 chip：计数器取大者，保证 chip id 全局不回放，
        // 否则历史占位会还原到同号的另一张图上。
        draft.next_chip_id = draft.next_chip_id.max(self.next_chip_id);
        draft.set_image_base(self.image_base);
        *self = draft;
    }

    /// Steering 回执到达之前保留原草稿，失败或提示已结束时仍可编辑、排队。
    pub fn preview_parts(&self) -> Vec<InputPart> {
        Self {
            text: self.text.clone(),
            cursor: self.cursor,
            pastes: self.pastes.clone(),
            images: self.images.clone(),
            independent: self.independent,
            mode: self.mode,
            references: self.references.clone(),
            next_chip_id: self.next_chip_id,
            image_base: self.image_base,
            history_disabled: true,
            ..Default::default()
        }
        .build_input_parts()
    }
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && !self.has_attached_images()
    }

    /// 当前文本里真正带着图片占位：`images` 可能留有占位已被删掉的 chip。
    pub fn has_attached_images(&self) -> bool {
        self.images
            .iter()
            .any(|chip| self.text.contains(&format!("[image#{}]", chip.id)))
    }

    fn chip_id(&mut self) -> u32 {
        self.next_chip_id += 1;
        self.next_chip_id
    }

    /// 插入一个字符。
    pub fn insert_char(&mut self, ch: char) {
        self.text.insert(self.cursor, ch);
        self.cursor += ch.len_utf8();
        self.break_history_browse();
        self.typed_at = Some(self.cursor);
    }

    /// 同步引用控件范围（按当前文本计算）；同步后光标不允许停在控件内部——
    /// 异步校验到达时，光标下的 token 可能恰好成形，按较近边界吸附与显示层保持一致。
    pub fn set_atomic(&mut self, ranges: Vec<std::ops::Range<usize>>) {
        debug_assert!(ranges.windows(2).all(|pair| pair[0].end <= pair[1].start));
        self.atomic = ranges;
        self.cursor = self.snap_nearest(self.cursor);
    }

    /// 同步引用控件范围，并沿移动方向把落在控件内部的光标推出到外侧边界。
    pub fn set_atomic_directed(&mut self, ranges: Vec<std::ops::Range<usize>>, forward: bool) {
        debug_assert!(ranges.windows(2).all(|pair| pair[0].end <= pair[1].start));
        self.atomic = ranges;
        self.cursor = self.snap(self.cursor, forward);
    }

    /// 当前历史浏览游标（用于判断上下翻历史是否切换了条目）。
    pub fn history_cursor(&self) -> Option<usize> {
        self.history_cursor
    }

    /// `[paste#id]` 占位对应正文的行数；占位已失效时返回 `None`。
    pub fn paste_lines(&self, id: u32) -> Option<usize> {
        self.pastes
            .iter()
            .find(|chip| chip.id == id)
            .map(|chip| chip.lines)
    }

    /// 删除占位后立即从预览消失，草稿切换时仍保留载荷。
    pub(crate) fn attached_pastes(&self) -> impl Iterator<Item = &PasteChip> {
        self.pastes
            .iter()
            .filter(|chip| self.text.contains(&format!("[paste#{}]", chip.id)))
    }

    fn atomic_ending_at(&self, position: usize) -> Option<std::ops::Range<usize>> {
        self.atomic
            .iter()
            .find(|range| range.end == position)
            .cloned()
    }

    fn atomic_starting_at(&self, position: usize) -> Option<std::ops::Range<usize>> {
        self.atomic
            .iter()
            .find(|range| range.start == position)
            .cloned()
    }

    /// 落在控件内部的位置吸附到控件边界：`forward` 吸到末尾，否则吸到开头。
    fn snap(&self, position: usize, forward: bool) -> usize {
        self.atomic
            .iter()
            .find(|range| range.start < position && position < range.end)
            .map_or(
                position,
                |range| if forward { range.end } else { range.start },
            )
    }

    /// 落在控件内部的位置吸附到较近边界（与 [`crate::refs::RefMap::to_display`] 同口径）。
    fn snap_nearest(&self, position: usize) -> usize {
        self.atomic
            .iter()
            .find(|range| range.start < position && position < range.end)
            .map_or(position, |range| {
                if position - range.start <= range.end - position {
                    range.start
                } else {
                    range.end
                }
            })
    }

    /// 插入一段文本（bracketed paste 的文本分支在此判定 chip 化）。
    pub fn insert_text(&mut self, content: &str) {
        let mut lines = 1;
        let mut characters = 0;
        let mut previous = '\0';
        for ch in content.chars() {
            characters += 1;
            if ch == '\r' || (ch == '\n' && previous != '\r') {
                lines += 1;
            }
            previous = ch;
        }
        if lines >= PASTE_CHIP_LINES || characters >= PASTE_CHIP_CHARS {
            let id = self.chip_id();
            self.pastes.push(PasteChip {
                id,
                content: content.into(),
                lines,
                characters,
            });
            self.insert_str_raw(&format!("[paste#{id}]"));
        } else {
            self.insert_str_raw(&content.replace("\r\n", "\n").replace('\r', "\n"));
        }
    }

    /// 注册一张剪贴板图片并插入占位。
    pub fn insert_image(&mut self, media_type: String, base64_data: String) {
        let id = self.chip_id();
        self.images.push(ImageChip {
            id,
            media_type,
            data: base64_data,
        });
        let placeholder = format!("[image#{id}]");
        self.insert_str_raw(&placeholder);
    }

    #[doc(hidden)]
    pub fn insert_str_raw(&mut self, content: &str) {
        self.text.insert_str(self.cursor, content);
        self.cursor += content.len();
        self.break_history_browse();
    }
    /// 用补全候选给出的范围替换文本；URI namespace 不会提前插入空格。
    pub fn replace_range(
        &mut self,
        range: std::ops::Range<usize>,
        replacement: &str,
        append_space: bool,
    ) {
        self.text.replace_range(range.clone(), replacement);
        self.cursor = range.start + replacement.len();
        if append_space
            && (self.cursor == self.text.len()
                || self.text.as_bytes().get(self.cursor) != Some(&b' '))
        {
            self.text.insert(self.cursor, ' ');
            self.cursor += 1;
        }
        self.break_history_browse();
        // 目录或 URI 命名空间等不补空格的补全仍处于继续输入中，不立即塌缩成控件。
        if !append_space {
            self.typed_at = Some(self.cursor);
        }
    }

    /// 光标移到当前逻辑行行首。
    pub fn move_line_start(&mut self) {
        let line_start = self.text[..self.cursor]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        self.cursor = line_start;
    }

    /// 光标移到当前逻辑行行尾。
    pub fn move_line_end(&mut self) {
        let line_end = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |index| self.cursor + index);
        self.cursor = line_end;
    }

    /// 删除光标前一个字符；光标前恰是 chip 占位时删除整个占位。
    pub fn backspace(&mut self) {
        let Some(start) = self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map(|(index, _)| index)
        else {
            return;
        };
        let mut delete_start = start;
        let mut deleted_chip = false;
        if let Some(range) = self.atomic_ending_at(self.cursor) {
            delete_start = range.start;
            deleted_chip = true;
        } else if let Some(chip_end) = self.chip_ending_at(self.cursor) {
            delete_start = chip_end.0;
            deleted_chip = true;
        }
        // 删除普通字符且前后不紧贴已成形控件时保留键入态，避免 `@src/m` 退成 `@src/` 或
        // `/help1` 退成 `/help` 时突然塌缩成原子控件；紧贴已有控件时不得让原控件解体。
        let abuts_atomic = !deleted_chip
            && (self.atomic_ending_at(delete_start).is_some()
                || self.atomic_starting_at(self.cursor).is_some());
        self.text.replace_range(delete_start..self.cursor, "");
        self.cursor = delete_start;
        self.break_history_browse();
        if !deleted_chip && !abuts_atomic {
            self.typed_at = Some(self.cursor);
        }
    }

    /// 删除光标处字符。
    pub fn delete(&mut self) {
        if let Some(range) = self.atomic_starting_at(self.cursor) {
            self.text.replace_range(range, "");
            self.break_history_browse();
        } else if self.cursor < self.text.len() {
            let end = self.text[self.cursor..]
                .char_indices()
                .nth(1)
                .map(|(index, _)| self.cursor + index)
                .unwrap_or(self.text.len());
            let abuts_atomic = self.atomic_ending_at(self.cursor).is_some()
                || self.atomic_starting_at(end).is_some();
            self.text.replace_range(self.cursor..end, "");
            self.break_history_browse();
            if !abuts_atomic {
                self.typed_at = Some(self.cursor);
            }
        }
    }

    /// 光标前是否恰好结束一个 chip 占位；返回 (start, end)。
    fn chip_ending_at(&self, cursor: usize) -> Option<(usize, usize)> {
        let prefix = &self.text[..cursor];
        for marker in ["[paste#", "[image#"] {
            let Some(index) = prefix.rfind(marker) else {
                continue;
            };
            let rest = &prefix[index..];
            let valid = rest
                .strip_prefix(marker)
                .and_then(|value| value.strip_suffix(']'))
                .is_some_and(|id| !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit()));
            if valid && rest.ends_with(']') {
                return Some((index, cursor));
            }
        }
        None
    }

    pub fn left(&mut self) {
        self.cursor = match self.atomic_ending_at(self.cursor) {
            Some(range) => range.start,
            None => self.snap(cursor_prev(&self.text, self.cursor), false),
        };
    }

    pub fn right(&mut self) {
        self.cursor = match self.atomic_starting_at(self.cursor) {
            Some(range) => range.end,
            None => self.snap(cursor_next(&self.text, self.cursor), true),
        };
    }

    /// 光标按词向前跳转（跳到前一个词的首部）；控件算作一个词。
    pub fn move_word_back(&mut self) {
        self.word_back();
        self.cursor = self.snap(self.cursor, false);
    }

    fn word_back(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prefix = &self.text[..self.cursor];
        let indices = prefix.char_indices().rev();
        let mut target = 0;
        // 先跳过连续空白
        let mut saw_word = false;
        let mut word_alnum = false;
        for (idx, ch) in indices {
            if ch.is_whitespace() {
                if saw_word {
                    target = idx + ch.len_utf8();
                    self.cursor = target;
                    return;
                }
            } else {
                let is_alnum = ch.is_alphanumeric() || ch == '_';
                if !saw_word {
                    saw_word = true;
                    word_alnum = is_alnum;
                    target = idx;
                } else if is_alnum != word_alnum {
                    target = idx + ch.len_utf8();
                    self.cursor = target;
                    return;
                } else {
                    target = idx;
                }
            }
        }
        self.cursor = target;
    }

    /// 光标按词向后跳转（跳到下一个词的尾部/下一个词首）；控件算作一个词。
    pub fn move_word_forward(&mut self) {
        self.word_forward();
        self.cursor = self.snap(self.cursor, true);
    }

    fn word_forward(&mut self) {
        if self.cursor >= self.text.len() {
            return;
        }
        let rest = &self.text[self.cursor..];
        let chars = rest.char_indices();
        let mut saw_word = false;
        let mut word_alnum = false;
        let mut target = self.text.len();
        for (idx, ch) in chars {
            let abs_idx = self.cursor + idx;
            if ch.is_whitespace() {
                if saw_word {
                    target = abs_idx;
                    self.cursor = target;
                    return;
                }
            } else {
                let is_alnum = ch.is_alphanumeric() || ch == '_';
                if !saw_word {
                    saw_word = true;
                    word_alnum = is_alnum;
                } else if is_alnum != word_alnum {
                    target = abs_idx;
                    self.cursor = target;
                    return;
                }
            }
        }
        self.cursor = target;
    }

    /// 光标所在的逻辑行号。
    fn cursor_line(&self) -> usize {
        self.text[..self.cursor].matches('\n').count()
    }

    fn line_count(&self) -> usize {
        self.text.matches('\n').count() + 1
    }

    /// 上：单行输入首按即翻历史；多行时在首行且已在开头时翻历史，否则在行首或向上移动。
    pub fn up(&mut self) -> bool {
        if self.line_count() == 1 {
            return self.history_up();
        }
        if self.cursor_line() == 0 {
            if self.cursor == 0 {
                return self.history_up();
            }
            self.cursor = 0;
            return true;
        }
        self.move_line(-1);
        true
    }

    /// 下：单行输入首按即翻历史；多行时在末行且已在末尾时翻历史，否则在行尾或向下移动。
    pub fn down(&mut self) -> bool {
        if self.line_count() == 1 {
            return self.history_down();
        }
        if self.cursor_line() + 1 == self.line_count() {
            if self.cursor == self.text.len() {
                return self.history_down();
            }
            self.cursor = self.text.len();
            return true;
        }
        self.move_line(1);
        true
    }

    /// 在文本内按行移动光标（按终端单元格显示列宽对齐）。
    fn move_line(&mut self, delta: i32) {
        let line = self.cursor_line();
        let target = line as i32 + delta;
        if target < 0 || target as usize >= self.line_count() {
            return;
        }
        let current_line_text = self.text[..self.cursor]
            .rsplit('\n')
            .next()
            .unwrap_or_default();
        let current_cell_width = str_width(current_line_text);

        let lines: Vec<&str> = self.text.split('\n').collect();
        let target_line = lines[target as usize];
        let mut target_offset = 0;
        let mut accumulated_width = 0;
        for grapheme in target_line.graphemes(true) {
            let w = str_width(grapheme);
            if accumulated_width + w > current_cell_width {
                break;
            }
            accumulated_width += w;
            target_offset += grapheme.len();
        }
        let line_start: usize = lines[..target as usize].iter().map(|l| l.len() + 1).sum();
        self.cursor = self.snap(line_start + target_offset.min(target_line.len()), delta > 0);
    }

    /// 历史：上一条。
    pub fn history_up(&mut self) -> bool {
        if self.histories.is_empty() {
            return false;
        }
        let next = match self.history_cursor {
            None => {
                self.stash = self.text.clone();
                0
            }
            Some(index) if index + 1 < self.histories.len() => index + 1,
            Some(_) => return false,
        };
        let entry = self.histories[next].clone();
        let text = match entry.read() {
            Ok(text) => text,
            Err(error) => {
                tracing::warn!(%error, "读取输入历史失败");
                return false;
            }
        };
        self.history_cursor = Some(next);
        self.plan_grill = Default::default();
        self.text = self.adopt_history(text, entry.fingerprint());
        self.cursor = self.text.len();
        self.atomic.clear();
        self.typed_at = None;
        true
    }

    /// 历史：下一条；回到编辑位置。
    pub fn history_down(&mut self) -> bool {
        let Some(index) = self.history_cursor else {
            return false;
        };
        self.history_cursor = if index == 0 {
            self.text = self.stash.clone();
            None
        } else {
            let entry = self.histories[index - 1].clone();
            self.text = match entry.read() {
                Ok(text) => self.adopt_history(text, entry.fingerprint()),
                Err(error) => {
                    tracing::warn!(%error, "读取输入历史失败");
                    return false;
                }
            };
            Some(index - 1)
        };
        self.cursor = self.text.len();
        self.atomic.clear();
        self.typed_at = None;
        true
    }

    /// 历史正文回填：可解析的 `[image#N]` 占位按本条历史指纹下的存档 chip
    /// 换发新 id 挂回 `self.images`（不与当前草稿的 chip 撞号）；存档里没有的
    /// 占位（持久化旧条目、已被字节上限淘汰的图）改写成 `[图片]` 普通文本，
    /// 避免把 `[image#N]` 字面量发给模型。
    fn adopt_history(&mut self, text: String, entry_fingerprint: u128) -> String {
        if !text.contains("[image#") {
            return text;
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(index) = rest.find("[image#") {
            out.push_str(&rest[..index]);
            let tail = &rest[index + "[image#".len()..];
            let token = tail
                .find(']')
                .and_then(|end| tail[..end].parse::<u32>().ok().map(|id| (end, id)));
            let Some((end, id)) = token else {
                // 不是合法占位：按普通文本原样保留，继续向后扫描。
                out.push_str("[image#");
                rest = tail;
                continue;
            };
            rest = &tail[end + 1..];
            let chip = self
                .archived_images
                .iter()
                .find(|(fingerprint, chip)| *fingerprint == entry_fingerprint && chip.id == id)
                .map(|(_, chip)| (chip.media_type.clone(), chip.data.clone()));
            let Some((media_type, data)) = chip else {
                out.push_str(&t!("tui.steer.image_placeholder"));
                continue;
            };
            let new_id = self.chip_id();
            self.images.push(ImageChip {
                id: new_id,
                media_type,
                data,
            });
            out.push_str(&format!("[image#{new_id}]"));
        }
        out.push_str(rest);
        out
    }

    /// 文本变更的公共收尾：退出历史浏览，作废引用控件范围与键入位置。
    fn break_history_browse(&mut self) {
        self.atomic.clear();
        self.typed_at = None;
        if self.plan_grill.is_active() && !self.has_plan_chip() {
            self.plan_grill = Default::default();
        }
        if self.history_cursor.is_some() {
            self.history_cursor = None;
            self.stash.clear();
        }
    }

    /// 提交时把历史正文引用到的图片 chip 收进存档：召回靠「正文指纹 + 占位 id」
    /// 找到它。存档按总字节封顶；超限丢最旧的，最新一条始终可召回。
    fn archive_images_for(&mut self, history: &str) {
        if !history.contains("[image#") {
            return;
        }
        let fingerprint = xxhash_rust::xxh3::xxh3_128(history.as_bytes());
        for chip in &self.images {
            if history.contains(&format!("[image#{}]", chip.id)) {
                self.archived_images.push((fingerprint, chip.clone()));
            }
        }
        let mut total: usize = self
            .archived_images
            .iter()
            .map(|(_, chip)| chip.data.len())
            .sum();
        while self.archived_images.len() > 1 && total > ARCHIVE_MAX_BYTES {
            total -= self.archived_images.remove(0).1.data.len();
        }
    }

    /// 记入历史，返回本次需要持久化的正文。关闭时不展开粘贴，也不存档图片。
    fn record_history(&mut self) -> Option<String> {
        if self.history_disabled || self.independent {
            return None;
        }
        let text = self.expand_all_chips(&self.text);
        self.archive_images_for(&text);
        if text.trim().is_empty()
            || self
                .histories
                .first()
                .is_some_and(|entry| entry.matches(&text))
        {
            return None;
        }
        self.histories.insert(0, text.clone().into());
        self.histories.truncate(HISTORY_MAX);
        Some(text)
    }

    /// 用持久化历史重建内存历史（最新在前）；切换展示范围或会话后调用。
    pub fn seed_history(&mut self, entries: Vec<String>) {
        self.seed_history_handles(entries.into_iter().map(Into::into).collect(), false);
    }

    pub(crate) fn bind_history(&mut self, text: &str, entry: crate::history::HistoryText) {
        if let Some(recent) = self.histories.first_mut()
            && recent.matches(text)
        {
            *recent = entry;
        }
    }

    pub(crate) fn seed_history_handles(
        &mut self,
        entries: Vec<crate::history::HistoryText>,
        disabled: bool,
    ) {
        if self.history_cursor.is_some() {
            self.text = std::mem::take(&mut self.stash);
            self.cursor = self.text.len();
        }
        self.history_disabled = disabled;
        if disabled {
            self.archived_images.clear();
        }
        self.histories = entries;
        self.histories.truncate(HISTORY_MAX);
        self.break_history_browse();
    }

    /// 发送：把当前输入压入历史并清空，返回展开后的文本与本次新增的历史条目。
    pub fn take_committed_text(&mut self) -> (String, Option<String>) {
        let recorded = self.record_history();
        let text = std::mem::take(&mut self.text);
        self.cursor = 0;
        self.break_history_browse();
        (self.expand_all_chips(&text), recorded)
    }

    /// 只扫描草稿占位一次；原文中的标记不再展开。
    fn expand_all_chips(&self, text: &str) -> String {
        let mut expanded = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("[paste#") {
            expanded.push_str(&rest[..start]);
            rest = &rest[start..];
            let Some(end) = rest.find(']') else { break };
            let marker = &rest[..=end];
            let paste = rest[7..end].parse::<u32>().ok().and_then(|id| {
                self.pastes
                    .iter()
                    .find(|chip| chip.id == id && marker == format!("[paste#{id}]"))
            });
            expanded.push_str(paste.map_or(marker, |chip| chip.content.as_ref()));
            rest = &rest[end + 1..];
        }
        expanded.push_str(rest);
        expanded
    }

    /// 构造发送的 `InputPart` 序列：文本按图片占位切分。
    pub fn build_input_parts(&mut self) -> Vec<InputPart> {
        self.record_history();
        let references = std::mem::take(&mut self.references);
        let text = std::mem::take(&mut self.text);
        self.cursor = 0;
        self.break_history_browse();
        let mut parts = Vec::new();
        let mut image_number = self.image_base;
        let mut plain = String::new();
        let mut rest = text.as_str();
        while let Some(index) = rest.find("[image#") {
            let Some(end) = rest[index..].find(']') else {
                break;
            };
            let marker = &rest[index..index + end + 1];
            let id: Option<u32> = marker
                .trim_start_matches("[image#")
                .trim_end_matches(']')
                .parse()
                .ok();
            if let Some(id) = id
                && let Some(chip) = self.images.iter().find(|chip| chip.id == id)
            {
                plain.push_str(&rest[..index]);
                if !plain.trim().is_empty() {
                    parts.push(InputPart::Text {
                        text: self.expand_all_chips(&std::mem::take(&mut plain)),
                    });
                }
                image_number += 1;
                parts.push(InputPart::Image {
                    number: Some(image_number),
                    source: ImageSource::Base64 {
                        media_type: chip.media_type.clone(),
                        data: chip.data.clone(),
                    },
                    detail: None,
                });
                rest = &rest[index + end + 1..];
                continue;
            }
            plain.push_str(&rest[..index + end + 1]);
            rest = &rest[index + end + 1..];
        }

        plain.push_str(rest);
        if !plain.trim().is_empty() || parts.is_empty() {
            parts.push(InputPart::Text {
                text: self.expand_all_chips(&plain),
            });
        }
        self.images.clear();
        self.pastes.clear();
        if references.is_empty() {
            return parts;
        }
        // 先沿用原有粘贴和新图片拆分，再按出现顺序恢复远端附件。
        let mut result = Vec::new();
        for part in parts {
            let InputPart::Text { text } = part else {
                result.push(part);
                continue;
            };
            let mut rest = text.as_str();
            while let Some((pos, marker, part)) = references
                .iter()
                .filter_map(|(m, p)| rest.find(m).map(|pos| (pos, m, p)))
                .min_by_key(|(pos, ..)| *pos)
            {
                if pos > 0 {
                    result.push(InputPart::Text {
                        text: rest[..pos].to_owned(),
                    });
                }
                result.push(part.clone());
                rest = &rest[pos + marker.len()..];
            }
            if !rest.is_empty() {
                result.push(InputPart::Text {
                    text: rest.to_owned(),
                });
            }
        }
        result
    }

    /// 清空全部输入（双 Esc）。
    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.pastes.clear();
        self.images.clear();
        self.references.clear();
        self.independent = false;
        self.mode = None;
        if let Some(path) = self.recovery.take() {
            let _ = std::fs::remove_file(path);
        }
        self.break_history_browse();
    }

    pub fn clear_line_to_end(&mut self) {
        let end = self.text[self.cursor..]
            .find('\n')
            .map(|index| self.cursor + index)
            .unwrap_or(self.text.len());
        self.text.replace_range(self.cursor..end, "");
        self.break_history_browse();
    }

    pub fn delete_word_back(&mut self) {
        // 回退到上一个空白边界（仅按 ASCII 空白分词，够用于编辑辅助）
        let bytes = self.text.as_bytes();
        let mut position = self.cursor;
        while position > 0 && bytes[position - 1].is_ascii_whitespace() {
            position -= 1;
        }
        while position > 0 && !bytes[position - 1].is_ascii_whitespace() {
            position -= 1;
        }
        let position = self.snap(position, false);
        self.text.replace_range(position..self.cursor, "");
        self.cursor = position;
        self.break_history_browse();
    }
}

/// 模态/弹窗内编辑多行输入时的按键映射。
///
/// 与主输入框共用同一套光标语义（字节偏移、可跨行），只是把回车换成「插入
/// 换行」：提交与取消由调用方按自己的规则处理。
pub(crate) fn edit_input(
    input: &mut PromptState,
    mods: crossterm::event::KeyModifiers,
    code: crossterm::event::KeyCode,
) {
    use crossterm::event::{KeyCode, KeyModifiers};
    match (code, mods) {
        (KeyCode::Enter, _) => input.insert_char('\n'),
        (KeyCode::Backspace, _) | (KeyCode::Char('h'), KeyModifiers::CONTROL) => input.backspace(),
        (KeyCode::Delete, _) | (KeyCode::Char('d'), KeyModifiers::CONTROL) => input.delete(),
        (KeyCode::Left, KeyModifiers::ALT)
        | (KeyCode::Left, KeyModifiers::CONTROL)
        | (KeyCode::Char('b'), KeyModifiers::ALT) => input.move_word_back(),
        (KeyCode::Right, KeyModifiers::ALT)
        | (KeyCode::Right, KeyModifiers::CONTROL)
        | (KeyCode::Char('f'), KeyModifiers::ALT) => input.move_word_forward(),
        (KeyCode::Left, _) => input.left(),
        (KeyCode::Right, _) => input.right(),
        (KeyCode::Up, _) => {
            input.up();
        }
        (KeyCode::Down, _) => {
            input.down();
        }
        (KeyCode::Home, _) | (KeyCode::Char('a'), KeyModifiers::CONTROL) => input.move_line_start(),
        (KeyCode::End, _) | (KeyCode::Char('e'), KeyModifiers::CONTROL) => input.move_line_end(),
        (KeyCode::Char('k'), KeyModifiers::CONTROL) => input.clear_line_to_end(),
        (KeyCode::Char('u'), KeyModifiers::CONTROL) => input.clear(),
        (KeyCode::Char('w'), KeyModifiers::CONTROL) => input.delete_word_back(),
        (KeyCode::Char(character), KeyModifiers::NONE | KeyModifiers::SHIFT)
            if !character.is_control() =>
        {
            input.insert_char(character)
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::PromptState;

    #[test]
    fn queue_retrieval_preserves_web_attachments_and_ask_even_for_shell_text() {
        use moc_protocol::{ImageDetail, ImageSource, InputPart, PromptMode, QueuePrompt};
        let prompt = QueuePrompt {
            mode: Some(PromptMode::Ask),
            input: vec![
                InputPart::Text {
                    text: "!!echo #示例 ".into(),
                },
                InputPart::File {
                    path: "/tmp/uploads/abc.txt".into(),
                    name: "示例".into(),
                },
                InputPart::Text {
                    text: "\n图：".into(),
                },
                InputPart::Image {
                    number: None,
                    source: ImageSource::Url("https://example.com/image.png".into()),
                    detail: Some(ImageDetail::High),
                },
            ],
        };
        let mut draft = PromptState::from_queue(&prompt).unwrap();
        assert!(!draft.is_bash_command());
        assert_eq!(draft.mode, prompt.mode);
        assert_eq!(draft.build_input_parts(), prompt.input);
    }
    #[test]
    fn image_numbers_follow_the_session_not_paste_chips() {
        let mut prompt = PromptState {
            image_base: 2,
            ..Default::default()
        };
        prompt.insert_text("甲\n乙\n丙\n丁");
        prompt.insert_image("image/png".into(), "AAAA".into());
        prompt.insert_image("image/png".into(), "BBBB".into());
        assert!(prompt.expanded_text().ends_with("[image#3][image#4]"));
        prompt.insert_str_raw("比较 #1 和 #4");
        prompt.set_image_base(9);
        assert!(
            prompt
                .expanded_text()
                .ends_with("[image#10][image#11]比较 #1 和 #11")
        );
        assert!(matches!(
            prompt.preview_parts().as_slice(),
            [
                _,
                moc_protocol::InputPart::Image {
                    number: Some(10),
                    ..
                },
                moc_protocol::InputPart::Image {
                    number: Some(11),
                    ..
                },
                moc_protocol::InputPart::Text { .. }
            ]
        ));
    }
    #[test]
    fn large_pastes_preserve_original_text_and_do_not_expand_nested_markers() {
        let mut prompt = PromptState::default();
        let original = "  第一行\r\n第二行\r第三行 [paste#2] [image#3]\n末尾  ";
        prompt.insert_text(original);
        prompt.insert_text("甲\n乙\n丙\n丁");
        prompt.insert_image("image/png".into(), "AAAA".into());
        assert_eq!(prompt.text, "[paste#1][paste#2][image#3]");
        assert_eq!(prompt.attached_pastes().count(), 2);
        let parts = prompt.build_input_parts();
        assert!(
            matches!(&parts[0], moc_protocol::methods::InputPart::Text { text } if text == &format!("{original}甲\n乙\n丙\n丁"))
        );
        assert!(matches!(
            &parts[1],
            moc_protocol::methods::InputPart::Image { .. }
        ));
        assert_eq!(parts.len(), 2);
        assert_eq!(prompt.attached_pastes().count(), 0);
    }

    #[test]
    fn large_pastes_use_character_threshold_and_repeat_as_separate_chips() {
        let mut prompt = PromptState::default();
        prompt.insert_text(&"中".repeat(999));
        assert_eq!(prompt.text, "中".repeat(999));
        prompt.clear();
        let original = "😀".repeat(1_000);
        prompt.insert_text(&original);
        prompt.insert_text(&original);
        assert_eq!(prompt.text, "[paste#1][paste#2]");
        prompt.backspace();
        assert_eq!(prompt.attached_pastes().count(), 1);
        let mut draft = prompt.take_draft();
        assert_eq!(draft.take_committed_text().0, original);
    }

    #[test]
    fn vertical_movement_preserves_grapheme_column() {
        assert_eq!(crate::render::wrap::str_width("👩‍💻ab"), 4);
        assert_eq!(crate::render::wrap::str_width("a\n\t\r\u{1b}\u{7f}b"), 2);
        assert_eq!(crate::render::wrap::str_width(""), 0);
        let mut prompt = PromptState::default();
        prompt.insert_str_raw("👩‍💻ab\nabcdef");
        prompt.cursor = "👩‍💻ab".len();
        prompt.down();
        assert_eq!(prompt.cursor, "👩‍💻ab\nabcd".len());
        prompt.up();
        assert_eq!(prompt.cursor, "👩‍💻ab".len());
        prompt.cursor = "👩‍💻ab\na".len();
        prompt.up();
        assert_eq!(prompt.cursor, 0);
        let mut prompt = PromptState::default();
        prompt.up();
        prompt.down();
        assert_eq!(prompt.cursor, 0);
    }

    #[test]
    fn resource_completion_replaces_token_without_space_or_multiline_loss() {
        let mut prompt = PromptState::default();
        prompt.insert_str_raw("前 local:/\n保留内容");
        let start = "前 ".len();
        let end = "前 local:/".len();
        prompt.cursor = end;
        prompt.replace_range(start..end, "local://plan_1.md", false);
        assert_eq!(prompt.text, "前 local://plan_1.md\n保留内容");
        assert_eq!(prompt.cursor, start + "local://plan_1.md".len());
    }

    #[test]
    fn submitting_prompt_records_reusable_history_text() {
        let mut prompt = PromptState::default();
        prompt.insert_image("image/png".into(), "AAAA".into());
        prompt.insert_str_raw("看这个 ");
        prompt.insert_text("第一行\n第二行\n第三行\n第四行");
        assert_eq!(prompt.text, "[image#1]看这个 [paste#2]");

        let (draft, history) = prompt.take_submitted_draft();
        assert_eq!(draft.images.len(), 1, "图片随草稿走");
        assert_eq!(draft.pastes.len(), 1, "粘贴随草稿走");
        assert_eq!(
            history.as_deref(),
            Some("[image#1]看这个 第一行\n第二行\n第三行\n第四行"),
            "历史保留图片占位，粘贴展开为原文"
        );
        assert!(prompt.history_up());
        assert_eq!(
            prompt.text, "[image#3]看这个 第一行\n第二行\n第三行\n第四行",
            "图片占位按存档 chip 换发新 id 召回"
        );
        assert!(prompt.has_attached_images(), "召回的图片要真能再发");
        let parts = prompt.build_input_parts();
        assert!(
            parts
                .iter()
                .any(|part| matches!(part, moc_protocol::methods::InputPart::Image { .. })),
            "召回的图片占位要能拆回图片块"
        );
    }

    #[test]
    fn history_recall_drops_placeholders_without_archived_chip() {
        let mut prompt = PromptState::default();
        prompt.insert_str_raw("先提交");
        let _ = prompt.take_submitted_draft();
        // 模拟重启后载入的持久化历史：占位没有对应存档 chip。
        prompt.seed_history(vec!["[image#9]配个图 [image#bad] 手打的".into()]);
        assert!(prompt.history_up());
        assert_eq!(
            prompt.text, "[image]配个图 [image#bad] 手打的",
            "无图占位显示为普通文本，非法占位原样保留"
        );
        assert!(!prompt.has_attached_images());
    }

    #[test]
    fn stashing_draft_keeps_it_out_of_history() {
        let mut prompt = PromptState::default();
        prompt.insert_str_raw("未发送的草稿");
        assert_eq!(prompt.take_draft().text, "未发送的草稿");
        assert!(!prompt.history_up(), "暂存不是提交，不能进历史");
    }

    #[test]
    fn deleting_image_placeholder_detaches_the_chip() {
        let mut prompt = PromptState::default();
        prompt.insert_image("image/png".into(), "AAAA".into());
        assert!(prompt.has_attached_images());
        assert!(!prompt.is_empty());

        prompt.backspace();
        assert!(prompt.text.is_empty());
        assert!(!prompt.has_attached_images(), "占位删掉后 chip 不算附件");
        assert!(prompt.is_empty(), "只剩陈旧 chip 的输入框算空");
    }

    /// 引用控件是原子单位：光标落在内部被吸出、移动整体跨过、删除整体删掉。
    #[test]
    fn atomic_ranges_edit_and_traverse_as_one() {
        let single = |range: std::ops::Range<usize>| std::iter::once(range).collect();
        let mut prompt = PromptState::default();
        prompt.insert_str_raw("see @a.rs end");
        prompt.set_atomic(single(4..9));
        prompt.cursor = 9;
        prompt.backspace();
        assert_eq!(prompt.text, "see  end");
        assert_eq!(prompt.cursor, 4);

        prompt.clear();
        prompt.insert_str_raw("see @a.rs end");
        prompt.set_atomic(single(4..9));
        for expected in [12usize, 11, 10, 9, 4] {
            prompt.left();
            assert_eq!(prompt.cursor, expected, "逐格左移到控件前");
        }
        prompt.right();
        assert_eq!(prompt.cursor, 9, "右移整体跨过控件");
        prompt.left();
        assert_eq!(prompt.cursor, 4, "左移从控件尾直接到首");
        prompt.delete();
        assert_eq!(prompt.text, "see  end");
        assert_eq!(prompt.cursor, 4);

        // `set_atomic` 与显示层采用同一套就近吸附口径：前半段吸左缘、后半段吸右缘。
        prompt.clear();
        prompt.insert_str_raw("open @src/main.rs");
        prompt.cursor = 7;
        prompt.set_atomic(single(5..17));
        assert_eq!(prompt.cursor, 5, "前半段就近吸到控件左边界");
        prompt.cursor = 15;
        prompt.set_atomic(single(5..17));
        assert_eq!(prompt.cursor, 17, "后半段就近吸到控件右边界");

        // 退格编辑普通词时保留 `typed_at` 防中途塌缩；删空格紧贴已成形控件时不解体。
        prompt.clear();
        prompt.insert_str_raw("/help1");
        prompt.backspace();
        assert_eq!(prompt.text, "/help");
        assert_eq!(prompt.typed_at, Some(5));

        prompt.clear();
        prompt.insert_str_raw("open @a.rs ");
        prompt.set_atomic(single(5..10));
        prompt.backspace();
        assert_eq!(prompt.text, "open @a.rs");
        assert_eq!(prompt.typed_at, None, "删掉控件后空格不得让原控件解体");

        // 目录补全（append_space = false）保持编辑态，文件补全（true）立即成形。
        prompt.clear();
        prompt.insert_str_raw("@sr");
        prompt.replace_range(0..3, "@src/", false);
        assert_eq!(prompt.typed_at, Some(5));
        prompt.replace_range(0..5, "@src/main.rs", true);
        assert_eq!(prompt.typed_at, None);
    }
}
