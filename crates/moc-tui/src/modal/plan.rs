use super::PlanAnnotationDraft;
use super::PlanAnnotationEditor;
use super::PlanReviewState;
use super::truncate_chars;
use moc_i18n::t;

pub(crate) fn review_label(phase: moc_protocol::PlanReviewPhase) -> std::borrow::Cow<'static, str> {
    use moc_protocol::PlanReviewPhase::*;
    match phase {
        Reviewing => t!("tui.plan.review_reviewing"),
        Revising => t!("tui.plan.review_revising"),
        Verifying => t!("tui.plan.review_verifying"),
        CheckingImpossibility => t!("tui.plan.review_checkingimpossibility"),
        Passed => t!("tui.plan.review_passed"),
        Cancelled => t!("tui.plan.review_cancelled"),
        Failed => t!("tui.plan.review_failed"),
        Suspended => t!("tui.plan.review_suspended"),
        Arbitrating => t!("tui.plan.arbitration"),
        Impossible => t!("tui.plan.impossible"),
    }
}

impl PlanReviewState {
    pub fn new(
        plan: moc_protocol::methods::PlanInfo,
        execution_engine: moc_protocol::SessionEngine,
    ) -> Self {
        // 有上一版时优先让用户看「改了什么」，没有才看正文。
        let tab = if plan.previous_plan_id.is_some() {
            super::PlanTab::Diff
        } else {
            super::PlanTab::Plan
        };
        Self {
            plan_id: plan.plan_id,
            title: plan.title,
            path: plan.path,
            markdown: plan.markdown,
            status: plan.status,
            version: plan.version,
            previous_plan_id: plan.previous_plan_id,
            submitted: plan.annotations,
            drafts: Vec::new(),
            next_annotation_id: 1,
            tab,
            audits: Vec::new(),
            review_focus: None,
            review_model: None,
            review_history: false,
            review_index: 0,
            review_busy: false,
            audit_request: 0,
            diff_pair: None,
            cursor: 0,
            anchor: None,
            editor: None,
            focus: super::PlanControl::Run,
            engine_menu: None,
            hover_block: None,
            dragging: false,
            drag_start: None,
            scroll_grab: None,
            scroll_offset: 0,
            execution_engine,
            execution_model: None,
            submitting: false,
            error: None,
            diff: None,
            diff_loading: false,
            diff_error: None,
        }
    }

    /// 动作区焦点环（存在的项按显示顺序：芯片在前，按钮在后）。
    pub fn focus_ring(&self) -> Vec<super::PlanControl> {
        use super::PlanControl;
        let mut ring = vec![
            PlanControl::Model,
            PlanControl::NewModel,
            PlanControl::Engine,
            PlanControl::Resume,
        ];
        if !self.drafts.is_empty() {
            ring.push(PlanControl::Submit);
        }
        ring.extend([
            PlanControl::RunNew,
            PlanControl::RunCompacted,
            PlanControl::Run,
        ]);
        ring
    }

    /// 焦点环前移/后移一格（循环）。
    pub fn focus_move(&mut self, delta: isize) {
        let ring = self.focus_ring();
        if ring.is_empty() {
            return;
        }
        let index = ring
            .iter()
            .position(|item| *item == self.focus)
            .unwrap_or(0);
        let len = isize::try_from(ring.len()).unwrap_or(isize::MAX);
        let next = (isize::try_from(index).unwrap_or(0) + delta).rem_euclid(len);
        self.focus = ring[usize::try_from(next).unwrap_or(0)];
    }

    /// 把选区置为 1-based 闭区间对应的源码行（块点击/拖选用）。
    pub fn select_lines(&mut self, start: usize, end: usize) {
        self.anchor = Some(start.saturating_sub(1));
        self.cursor = end.saturating_sub(1);
    }

    /// 是否有可见的选区（计划标签块选择或源码标签选行）。
    pub fn has_selection(&self) -> bool {
        self.anchor.is_some()
    }

    /// 计划源码行（0-based）。
    pub fn source_lines(&self) -> Vec<&str> {
        self.markdown.lines().collect()
    }

    /// 当前选区（0-based，含端点）；没有选区时是光标所在单行。
    pub fn selection(&self) -> (usize, usize) {
        let cursor = self.cursor;
        let anchor = self.anchor.unwrap_or(cursor);
        (cursor.min(anchor), cursor.max(anchor))
    }

    /// 当前版本是否还能批注（只有待审阅的计划可以）。
    pub fn can_annotate(&self) -> bool {
        self.status == moc_protocol::methods::PlanStatus::Submitted && !self.review_busy
    }

    pub fn review_base(&self) -> Option<&str> {
        self.audits
            .iter()
            .rev()
            .find(|r| {
                r.summary.plan_id.as_ref() == Some(&self.plan_id)
                    && r.summary
                        .base_plan_id
                        .as_ref()
                        .is_some_and(|id| id != &self.plan_id)
            })
            .and_then(|r| r.summary.base_plan_id.as_deref())
    }

    pub fn review_text(&self) -> String {
        use std::fmt::Write;
        let mut text = String::new();
        if let Some(focus) = &self.review_focus {
            let _ = writeln!(text, "**{}** {focus}▏\n", t!("tui.plan.review_focus"));
        }
        if self.audits.is_empty() {
            text.push_str(&t!("tui.plan.review_empty"));
        }
        for (index, review) in self.audits.iter().rev().enumerate() {
            let s = &review.summary;
            let usage = if s.tokens > 0 {
                let cost = s
                    .cost_microusd
                    .map(|n| format!(" · ${:.4}", n as f64 / 1e6))
                    .unwrap_or_default();
                format!("{} tokens{cost}", s.tokens)
            } else if s.phase.running() {
                t!("tui.plan.review_usage_pending").into_owned()
            } else {
                t!("tui.plan.review_usage_unknown").into_owned()
            };
            let _ = writeln!(
                text,
                "### {} · {} · #{} · {}s · {usage}\n",
                review_label(s.phase),
                s.model,
                s.round,
                s.elapsed_ms / 1000,
            );
            if let Some(activity) = &s.activity {
                let _ = writeln!(text, "{activity}\n");
            }
            let _ = writeln!(
                text,
                "{} {} · {} {} · {} {}\n\n{}\n",
                t!("tui.plan.review_open"),
                s.open,
                t!("tui.plan.review_resolved"),
                s.resolved,
                t!("tui.plan.review_optional"),
                s.suggestions,
                s.detail
            );
            if let Some(focus) = &review.focus {
                let _ = writeln!(text, "**{}** {focus}\n", t!("tui.plan.review_focus"));
            }
            for (offset, r) in review.rounds.iter().rev().enumerate() {
                if !self.review_history && (index != 0 || offset != self.review_index) {
                    continue;
                }
                let kind = if r.arbitration {
                    t!("tui.plan.arbitration")
                } else {
                    t!("tui.plan.tab_review")
                };
                let _ = writeln!(
                    text,
                    "#### {kind} #{} · {}\n\n{}\n",
                    r.round,
                    r.plan_id.as_deref().unwrap_or_default(),
                    r.summary
                );
                for item in &r.findings {
                    let _ = writeln!(
                        text,
                        "**{:?} {} · {} · {}**",
                        item.severity,
                        item.id,
                        match item.disposition {
                            moc_protocol::PlanDisposition::Open => t!("tui.plan.review_open"),
                            moc_protocol::PlanDisposition::Suggested =>
                                t!("tui.plan.review_optional"),
                            moc_protocol::PlanDisposition::Resolved =>
                                t!("tui.plan.review_resolved"),
                            moc_protocol::PlanDisposition::Dismissed =>
                                t!("tui.plan.review_dismissed"),
                        },
                        item.title
                    );
                    if let Some(start) = item.start_line {
                        let _ = writeln!(text, "Plan L{start}–{}", item.end_line.unwrap_or(start));
                    }
                    if let Some(source) = &item.source {
                        let _ = writeln!(text, "`{source}` L{}", item.source_line.unwrap_or(1));
                    }
                    let _ = writeln!(
                        text,
                        "\n{}\n\n{}\n\n{}\n\n{}\n",
                        item.problem, item.evidence, item.impact, item.recommendation
                    );
                }
                for limitation in &r.limitations {
                    let _ = writeln!(text, "> {limitation}\n");
                }
                if let Some(response) = &r.response {
                    let _ = writeln!(text, "**{}** {response}\n", t!("tui.plan.response"));
                }
            }
        }
        text
    }

    /// 与选区重叠的第一条草稿。
    pub fn draft_at_cursor(&self) -> Option<usize> {
        let (start, end) = self.selection();
        let (start, end) = (start + 1, end + 1);
        self.drafts
            .iter()
            .position(|draft| draft.start_line <= end && draft.end_line >= start)
    }

    /// 打开编辑器：选区落在已有草稿上就编辑它，否则新建一条。
    pub fn open_editor(&mut self) {
        if !self.can_annotate() {
            self.error = Some(t!("tui.plan.not_annotatable").into_owned());
            return;
        }
        let lines = self.source_lines();
        if lines.is_empty() {
            return;
        }
        let (start, end) = self.selection();
        let editing = self.draft_at_cursor();
        let (start_line, end_line, quote, body) = match editing {
            Some(index) => {
                let draft = &self.drafts[index];
                (
                    draft.start_line,
                    draft.end_line,
                    draft.quote.clone(),
                    draft.body.clone(),
                )
            }
            None => (
                start + 1,
                end + 1,
                lines[start..=end].join("\n"),
                String::new(),
            ),
        };
        self.error = None;
        self.editor = Some(PlanAnnotationEditor {
            editing,
            start_line,
            end_line,
            quote,
            body: crate::widgets::prompt::PromptState::from_text(body),
        });
    }

    /// 保存编辑器里的批注；正文为空时不落草稿。
    pub fn save_editor(&mut self) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let body = editor.body.text.trim_end().to_owned();
        if body.trim().is_empty() {
            self.error = Some(t!("tui.plan.annotation_empty").into_owned());
            return;
        }
        let draft = PlanAnnotationDraft {
            id: format!("a{}", self.next_annotation_id),
            start_line: editor.start_line,
            end_line: editor.end_line,
            quote: truncate_chars(&editor.quote, 4096),
            body,
        };
        let editing = editor.editing;
        self.next_annotation_id += 1;
        self.editor = None;
        self.error = None;
        match editing {
            Some(index) if index < self.drafts.len() => self.drafts[index] = draft,
            _ => self.drafts.push(draft),
        }
    }

    /// 删除光标/选区上的草稿。
    pub fn remove_draft_at_cursor(&mut self) {
        if let Some(index) = self.draft_at_cursor() {
            self.drafts.remove(index);
        }
    }

    /// 移动光标；`select` 为真时同步推进选区端点。
    pub fn move_cursor(&mut self, delta: isize, select: bool) {
        let lines = self.source_lines().len();
        if lines == 0 {
            return;
        }
        let next = self
            .cursor
            .saturating_add_signed(delta)
            .min(lines.saturating_sub(1));
        self.cursor = next;
        if !select {
            self.anchor = None;
        } else if self.anchor.is_none() {
            self.anchor = Some(next);
        }
    }

    /// 让光标落在给定视口高度内。
    pub fn ensure_cursor_visible(&mut self, height: usize) {
        if height == 0 {
            return;
        }
        if self.cursor < self.scroll_offset {
            self.scroll_offset = self.cursor;
        } else if self.cursor >= self.scroll_offset.saturating_add(height) {
            self.scroll_offset = self.cursor + 1 - height;
        }
    }

    /// 提交用的批注列表。
    pub fn annotations(&self) -> Vec<moc_protocol::methods::PlanAnnotation> {
        self.drafts
            .iter()
            .map(|draft| moc_protocol::methods::PlanAnnotation {
                id: draft.id.clone(),
                start_line: u32::try_from(draft.start_line).unwrap_or(u32::MAX),
                end_line: u32::try_from(draft.end_line).unwrap_or(u32::MAX),
                quote: draft.quote.clone(),
                body: draft.body.clone(),
            })
            .collect()
    }
}
