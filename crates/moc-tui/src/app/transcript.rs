use moc_i18n::t;

use super::App;
use super::trimmable_tail_block;
use crate::transcript::Block;
use crate::transcript::Entry;
use crate::transcript::ToolCallBlock;
use crate::transcript::ToolCallFinish;
use crate::transcript::ToolCallStart;

impl App {
    /// 找到指定调用 ID 的工具块（只读，O(1) 索引）。
    pub fn tool_block(&self, tool_call_id: &str) -> Option<&ToolCallBlock> {
        let index = *self.tool_indices.get(tool_call_id)?;
        match self.blocks.get(index).map(|entry| &entry.block) {
            Some(Block::Tool(tool)) if tool.id == tool_call_id => Some(tool),
            _ => None,
        }
    }

    /// 找到指定调用 ID 的工具条目。
    pub fn tool_entry_mut(&mut self, tool_call_id: &str) -> Option<&mut Entry> {
        let index = *self.tool_indices.get(tool_call_id)?;
        match self.blocks.get(index).map(|entry| &entry.block) {
            Some(Block::Tool(tool)) if tool.id == tool_call_id => self.blocks.get_mut(index),
            _ => None,
        }
    }

    /// 调用 ID 可以跨轮复用。任务进度仍按 ID 定位，但新一轮不能重写旧结果。
    fn pending_tool_mut(&mut self, id: &str, parent: Option<&str>) -> Option<&mut Entry> {
        let replaying = self.replaying_tools;
        self.tool_entry_mut(id).filter(|entry| {
            matches!(&entry.block, Block::Tool(tool) if tool.parent_id.as_deref() == parent
                && (tool.status.is_none() || (replaying && tool.status == Some(moc_protocol::ToolStatus::Cancelled))))
        })
    }

    /// 工具执行开始：把更新里的调用信息落地成转写块。
    ///
    /// 模型直发的调用与 `execute` 沙盒里的嵌套调用共用这里，形状只差 `parent_id`
    /// （嵌套调用据此在滚动区缩进）；批次归属在批次开始时就登记好了。
    pub fn start_tool_block(&mut self, call: ToolCallStart) {
        // 工具调用开始即思考流结束：耗时不能把随后的工具执行算进去。
        self.finish_thinking();
        let ToolCallStart {
            id,
            name,
            parent_id,
            arguments,
        } = call;
        let batch_id = self.tool_batches.remove(&id);
        if let Some(entry) = self.pending_tool_mut(&id, parent_id.as_deref()) {
            if let Block::Tool(tool) = &mut entry.block {
                if tool.status == Some(moc_protocol::methods::ToolStatus::Cancelled) {
                    tool.status = None;
                    tool.result = None;
                    tool.duration_ms = None;
                    tool.images.clear();
                }
                tool.name = name;
                tool.parent_id = parent_id;
                tool.arguments = arguments;
                tool.preview = None;
                tool.running = true;
                if batch_id.is_some() {
                    tool.batch_id = batch_id;
                }
                entry.touch();
            }
            return;
        }
        if let Some(parent) = parent_id.as_deref() {
            self.adopt_or_insert_child(parent, id, name, arguments, batch_id);
            return;
        }
        let index = self.blocks.len();
        self.blocks
            .push(Entry::new(Block::Tool(Box::new(ToolCallBlock {
                batch_id,
                id: id.clone(),
                parent_id,
                name,
                arguments,
                status: None,
                result: None,
                diff: None,
                duration_ms: None,
                running: true,
                progress: None,
                job_id: None,
                live_output: None,
                preview: None,
                images: Vec::new(),
            }))));
        self.tool_indices.insert(id, index);
    }

    /// 登记同一模型响应返回的工具批次。
    pub fn register_tool_batch(
        &mut self,
        batch_id: String,
        calls: impl IntoIterator<Item = String>,
    ) {
        for tool_call_id in calls {
            if let Some(entry) = self.pending_tool_mut(&tool_call_id, None) {
                if let Block::Tool(tool) = &mut entry.block {
                    tool.batch_id = Some(batch_id.clone());
                }
                entry.touch();
            } else {
                self.tool_batches.insert(tool_call_id, batch_id.clone());
            }
        }
    }

    /// 工具执行结束：回填终态。
    ///
    /// `name` / `parent_id` / `arguments` 只在调用块缺席时用得上：批次中断或前端中途
    /// 接入时更新里没有配对的 `ToolStarted`，这时用它们（以及本地已登记的批次）补建一个
    /// 与正常路径同形的终态块，而不是把结果丢掉。
    pub fn finish_tool_block(&mut self, finish: ToolCallFinish) {
        let ToolCallFinish {
            id,
            name,
            parent_id,
            arguments,
            status,
            result,
            duration_ms,
            diff,
        } = finish;
        if let Some(entry) = self.pending_tool_mut(&id, parent_id.as_deref()) {
            if let Block::Tool(tool) = &mut entry.block {
                tool.name = name;
                tool.arguments = arguments;
                tool.parent_id = parent_id;
            }
            entry.finish_tool(status, result, duration_ms, diff);
        } else {
            // 前端中途接入时没有配对的开始更新：补建终态块前同样先定稿思考流。
            self.finish_thinking();
            let batch_id = self.tool_batches.remove(&id);
            if let Some(parent) = parent_id.as_deref() {
                self.adopt_or_insert_child(parent, id.clone(), name, arguments, batch_id);
                if let Some(entry) = self.tool_entry_mut(&id) {
                    entry.finish_tool(status, result, duration_ms, diff);
                }
            } else {
                let index = self.blocks.len();
                self.blocks
                    .push(Entry::new(Block::Tool(Box::new(ToolCallBlock {
                        batch_id,
                        id: id.clone(),
                        parent_id,
                        name,
                        arguments,
                        status: Some(status),
                        result: Some(result.content),
                        diff,
                        duration_ms,
                        running: false,
                        progress: None,
                        job_id: None,
                        live_output: None,
                        preview: None,
                        // 正常路径在 `Entry::finish_tool` 填充；补建分支同样保留图片。
                        images: crate::transcript::ToolImage::from_sources(result.images),
                    }))));
                self.tool_indices.insert(id.clone(), index);
            }
        }
        // 父调用结束时清理所有未触发执行的计划子调用（如条件分支未走到的调用）。
        self.prune_planned_children_of(&id);
    }

    /// 预览按临时身份更新；正式身份只在确认后替换。
    pub fn preview_tool(
        &mut self,
        id: String,
        name: Option<String>,
        content: moc_protocol::ToolPreviewContent,
    ) {
        if self
            .tool_block(&id)
            .is_none_or(|tool| tool.status.is_some())
        {
            self.start_tool_block(ToolCallStart {
                id: id.clone(),
                name: name
                    .clone()
                    .unwrap_or_else(|| t!("tui.tool.fallback_name").into_owned()),
                parent_id: None,
                arguments: String::new(),
            });
        }
        let mut sync_calls: Option<Vec<moc_protocol::ToolPreviewCall>> = None;
        if let Some(entry) = self.tool_entry_mut(&id) {
            if let Block::Tool(tool) = &mut entry.block {
                if let Some(name) = name {
                    tool.name = name;
                }
                if tool.name == "execute" {
                    sync_calls = Some(content.calls.clone());
                }
                tool.running = false;
                tool.preview = Some(crate::transcript::ToolPreview {
                    content,
                    queued: false,
                    planned: false,
                });
            }
            entry.touch();
        }
        if let Some(calls) = sync_calls {
            self.sync_planned_children(&id, &calls);
        }
    }

    /// 空映射撤销全部未执行预览；执行中的卡片不受影响。
    pub fn resolve_tool_previews(&mut self, calls: Vec<moc_protocol::ToolPreviewResolution>) {
        let clear_all = calls.is_empty();
        let mapping: std::collections::HashMap<_, _> = calls
            .into_iter()
            .map(|call| (call.preview_id, call.tool_call_id))
            .collect();
        let mut old_index = 0;
        let mut removed_before_generation = 0;
        let before = self.blocks.len();
        self.blocks.retain_mut(|entry| {
            let keep = if let Block::Tool(tool) = &mut entry.block {
                if let Some(preview) = &mut tool.preview {
                    if preview.planned {
                        if clear_all {
                            false
                        } else if let Some(resolved_parent) =
                            tool.parent_id.as_deref().and_then(|pid| mapping.get(pid))
                        {
                            tool.parent_id = Some(resolved_parent.clone());
                            preview.queued = true;
                            entry.touch();
                            true
                        } else {
                            false
                        }
                    } else if let Some(id) = mapping.get(&tool.id) {
                        tool.id.clone_from(id);
                        preview.queued = true;
                        entry.touch();
                        true
                    } else {
                        false
                    }
                } else {
                    true
                }
            } else {
                true
            };
            if !keep && self.generation_start.is_some_and(|start| old_index < start) {
                removed_before_generation += 1;
            }
            old_index += 1;
            keep
        });
        if let Some(start) = &mut self.generation_start {
            *start -= removed_before_generation;
        }
        self.rebuild_tool_indices();
        if self.blocks.len() != before {
            self.view_gen = self.view_gen.wrapping_add(1);
        }
    }

    /// 重建工具调用 ID → 块下标的 O(1) 索引。
    fn rebuild_tool_indices(&mut self) {
        self.tool_indices.clear();
        for (index, entry) in self.blocks.iter().enumerate() {
            if let Block::Tool(tool) = &entry.block {
                self.tool_indices.insert(tool.id.clone(), index);
            }
        }
    }

    /// 将 `execute` 预览解析出的子调用列表同步为稳定的计划子块（原地更新，不重排已有条目）。
    fn sync_planned_children(&mut self, parent_id: &str, calls: &[moc_protocol::ToolPreviewCall]) {
        let prev_planned: Vec<usize> = self
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let Block::Tool(tool) = &entry.block else {
                    return None;
                };
                (tool.parent_id.as_deref() == Some(parent_id)
                    && tool.preview.as_ref().is_some_and(|preview| preview.planned))
                .then_some(index)
            })
            .collect();

        let shared = prev_planned.len().min(calls.len());
        for i in 0..shared {
            let entry = &mut self.blocks[prev_planned[i]];
            let call = &calls[i];
            let next_content = preview_call_to_content(call);
            let next_queued = call.complete;
            if let Block::Tool(tool) = &mut entry.block {
                let changed = tool.name != call.name
                    || tool.arguments != call.arguments
                    || tool.preview.as_ref().is_none_or(|preview| {
                        preview.content != next_content || preview.queued != next_queued
                    });
                if changed {
                    tool.name.clone_from(&call.name);
                    tool.arguments.clone_from(&call.arguments);
                    tool.preview = Some(crate::transcript::ToolPreview {
                        content: next_content,
                        queued: next_queued,
                        planned: true,
                    });
                    entry.touch();
                }
            }
        }

        if calls.len() > prev_planned.len() {
            let insert_at = prev_planned
                .last()
                .map(|index| index + 1)
                .or_else(|| {
                    self.blocks
                        .iter()
                        .rposition(|entry| {
                            matches!(
                                &entry.block,
                                Block::Tool(tool) if tool.parent_id.as_deref() == Some(parent_id)
                            )
                        })
                        .map(|index| index + 1)
                })
                .or_else(|| self.tool_indices.get(parent_id).map(|index| index + 1))
                .unwrap_or(self.blocks.len());
            let added = calls.len() - prev_planned.len();
            let new_entries =
                calls[prev_planned.len()..]
                    .iter()
                    .enumerate()
                    .map(|(offset, call)| {
                        let slot_index = prev_planned.len() + offset;
                        Entry::new(Block::Tool(Box::new(ToolCallBlock {
                            batch_id: None,
                            id: format!("{parent_id}:planned:{slot_index}"),
                            parent_id: Some(parent_id.to_owned()),
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                            status: None,
                            result: None,
                            diff: None,
                            duration_ms: None,
                            running: false,
                            progress: None,
                            job_id: None,
                            live_output: None,
                            preview: Some(crate::transcript::ToolPreview {
                                content: preview_call_to_content(call),
                                queued: call.complete,
                                planned: true,
                            }),
                            images: Vec::new(),
                        })))
                    });
            self.blocks.splice(insert_at..insert_at, new_entries);
            if let Some(start) = &mut self.generation_start
                && *start > insert_at
            {
                *start += added;
            }
            self.rebuild_tool_indices();
            self.view_gen = self.view_gen.wrapping_add(1);
        } else if calls.len() < prev_planned.len() {
            let mut removed_before_generation = 0;
            for &index in prev_planned[calls.len()..].iter().rev() {
                if self.generation_start.is_some_and(|start| index < start) {
                    removed_before_generation += 1;
                }
                self.blocks.remove(index);
            }
            if let Some(start) = &mut self.generation_start {
                *start -= removed_before_generation;
            }
            self.rebuild_tool_indices();
            self.view_gen = self.view_gen.wrapping_add(1);
        }
    }

    /// 真实子调用到达时优先原地升级匹配的计划子块；无法匹配时插在剩余计划子块之前。
    fn adopt_or_insert_child(
        &mut self,
        parent_id: &str,
        id: String,
        name: String,
        arguments: String,
        batch_id: Option<String>,
    ) {
        let key = tool_match_key(&name, &arguments, None);
        let planned_indices: Vec<usize> = self
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let Block::Tool(tool) = &entry.block else {
                    return None;
                };
                (tool.parent_id.as_deref() == Some(parent_id)
                    && tool.preview.as_ref().is_some_and(|preview| preview.planned))
                .then_some(index)
            })
            .collect();

        let matched = (!key.is_empty())
            .then(|| {
                planned_indices.iter().copied().find(|&index| {
                    let Block::Tool(tool) = &self.blocks[index].block else {
                        return false;
                    };
                    tool.name == name
                        && tool_match_key(
                            &tool.name,
                            &tool.arguments,
                            tool.preview.as_ref().map(|preview| &preview.content),
                        ) == key
                })
            })
            .flatten()
            .or_else(|| {
                planned_indices.iter().copied().find(|&index| {
                    let Block::Tool(tool) = &self.blocks[index].block else {
                        return false;
                    };
                    tool.name == name
                        && tool_match_key(
                            &tool.name,
                            &tool.arguments,
                            tool.preview.as_ref().map(|preview| &preview.content),
                        )
                        .is_empty()
                })
            })
            .or_else(|| {
                planned_indices.iter().copied().find(|&index| {
                    matches!(&self.blocks[index].block, Block::Tool(tool) if tool.name == name)
                })
            });

        if let Some(matched_index) = matched {
            let entry = &mut self.blocks[matched_index];
            let old_id = if let Block::Tool(tool) = &mut entry.block {
                let old_id = std::mem::replace(&mut tool.id, id.clone());
                tool.name = name;
                tool.parent_id = Some(parent_id.to_owned());
                tool.arguments = arguments;
                tool.preview = None;
                tool.running = true;
                if batch_id.is_some() {
                    tool.batch_id = batch_id;
                }
                entry.touch();
                Some(old_id)
            } else {
                None
            };
            if let Some(old_id) = old_id {
                self.tool_indices.remove(&old_id);
            }
            self.tool_indices.insert(id, matched_index);
            return;
        }

        let new_entry = Entry::new(Block::Tool(Box::new(ToolCallBlock {
            batch_id,
            id: id.clone(),
            parent_id: Some(parent_id.to_owned()),
            name,
            arguments,
            status: None,
            result: None,
            diff: None,
            duration_ms: None,
            running: true,
            progress: None,
            job_id: None,
            live_output: None,
            preview: None,
            images: Vec::new(),
        })));
        if let Some(&insert_at) = planned_indices.first() {
            self.blocks.insert(insert_at, new_entry);
            if let Some(start) = &mut self.generation_start
                && *start > insert_at
            {
                *start += 1;
            }
            self.rebuild_tool_indices();
            self.view_gen = self.view_gen.wrapping_add(1);
        } else {
            let index = self.blocks.len();
            self.blocks.push(new_entry);
            self.tool_indices.insert(id, index);
        }
    }

    /// 清理指定父调用下所有仍处于计划态的子调用。
    fn prune_planned_children_of(&mut self, parent_id: &str) {
        let before = self.blocks.len();
        let mut old_index = 0;
        let mut removed_before_generation = 0;
        self.blocks.retain(|entry| {
            let keep = !matches!(
                &entry.block,
                Block::Tool(tool)
                    if tool.parent_id.as_deref() == Some(parent_id)
                        && tool.preview.as_ref().is_some_and(|preview| preview.planned)
            );
            if !keep && self.generation_start.is_some_and(|start| old_index < start) {
                removed_before_generation += 1;
            }
            old_index += 1;
            keep
        });
        if self.blocks.len() != before {
            if let Some(start) = &mut self.generation_start {
                *start -= removed_before_generation;
            }
            self.rebuild_tool_indices();
            self.view_gen = self.view_gen.wrapping_add(1);
        }
    }

    /// 流式尾部是否已有该类块。
    pub fn has_streaming(&self, matches: impl Fn(&Block) -> bool) -> bool {
        self.generation_start
            .is_none_or(|start| self.blocks.len() > start)
            && self
                .blocks
                .last()
                .is_some_and(|entry| matches(&entry.block))
    }

    /// 追加一条系统提示。
    pub fn push_note(&mut self, text: String, tone: crate::transcript::NoteTone) {
        self.blocks.push(Entry::new(Block::Note { text, tone }));
    }

    /// 原地插入或升级同一波疑似降智便签，避免重复刷屏。
    pub fn upsert_degradation_note(&mut self, wave_id: &str, text: String) {
        if let Some(previous) = self.degradation_notes.get(wave_id)
            && let Some(entry) = self.blocks.iter_mut().rev().find(|entry| {
                matches!(
                    &entry.block,
                    Block::Note {
                        text: existing,
                        tone: crate::transcript::NoteTone::Warn,
                    } if existing == previous
                )
            })
        {
            if let Block::Note { text: slot, .. } = &mut entry.block {
                *slot = text.clone();
            }
            entry.touch();
            self.degradation_notes.insert(wave_id.to_owned(), text);
            self.view_gen += 1;
            return;
        }
        self.push_note(text.clone(), crate::transcript::NoteTone::Warn);
        self.degradation_notes.insert(wave_id.to_owned(), text);
    }

    /// 同步隐藏已被静音的疑似降智便签。
    pub fn dismiss_degradation_note(&mut self, wave_id: &str) {
        let Some(previous) = self.degradation_notes.remove(wave_id) else {
            return;
        };
        if let Some(pos) = self.blocks.iter().rposition(|entry| {
            matches!(
                &entry.block,
                Block::Note {
                    text: existing,
                    tone: crate::transcript::NoteTone::Warn,
                } if existing == &previous
            )
        }) {
            self.blocks.remove(pos);
            self.rebuild_tool_indices();
            self.view_gen += 1;
        }
    }

    /// 隐式 todo 提醒：按工具样式插入一条占位块，让用户知道刚刚注入了一次提醒。
    pub fn push_todo_reminder(&mut self) {
        self.push_block(Block::Tool(Box::new(ToolCallBlock {
            id: format!("todo-reminder-{}", self.blocks.len()),
            batch_id: None,
            parent_id: None,
            name: "TodoReminder".into(),
            arguments: String::new(),
            status: Some(moc_protocol::methods::ToolStatus::Completed),
            result: None,
            diff: None,
            duration_ms: None,
            running: false,
            progress: None,
            job_id: None,
            live_output: None,
            preview: None,
            images: Vec::new(),
        })));
    }

    /// 更新运行中工具的进度行（按 `tool_call_id` 定位）。
    pub fn set_tool_progress(
        &mut self,
        tool_call_id: &str,
        rows: Vec<moc_protocol::methods::ToolProgressRow>,
    ) {
        if let Some(entry) = self.tool_entry_mut(tool_call_id) {
            let Block::Tool(tool) = &mut entry.block else {
                return;
            };
            tool.progress = Some(rows);
            entry.touch();
        }
    }

    /// 统计后台运行中的任务数量。
    pub fn background_job_count(&self) -> usize {
        self.blocks
            .iter()
            .filter(|entry| {
                if let Block::Tool(tool) = &entry.block {
                    tool.job_id.is_some()
                } else {
                    false
                }
            })
            .count()
    }

    /// 追加一条用户消息。
    pub fn push_user(&mut self, text: String) {
        self.blocks.push(Entry::timed(Block::User { text }));
    }

    /// 追加一条实时块（助手正文 / 思维链 / 工具调用）：带落地时刻。
    pub fn push_block(&mut self, block: Block) {
        self.blocks.push(Entry::timed(block));
    }

    pub fn start_generation(&mut self) {
        self.replaying_tools = false;
        self.tool_batches.clear();
        self.mcp_connecting.clear();
        self.provider_wait = None;
        self.resolve_tool_previews(Vec::new());
        // 新一轮生成开始：上一响应若没有正文/工具收尾，思考块在这里定稿。
        self.finish_thinking();
        self.thinking_has_block = false;
        self.generation_start = Some(self.blocks.len());
    }

    pub fn commit_generation(&mut self) {
        self.generation_start = None;
    }

    pub fn discard_generation(&mut self) {
        self.resolve_tool_previews(Vec::new());
        if let Some(start) = self.generation_start.take() {
            // 并行工具与结果已独立保存；请求失败只撤回尚未提交的生成。
            self.blocks
                .extract_if(start.., |entry| {
                    !matches!(entry.block, Block::AgentResult { .. } | Block::Tool(_))
                })
                .for_each(drop);
            self.tool_indices.retain(|_, index| *index < start);
            for (index, entry) in self.blocks.iter().enumerate().skip(start) {
                if let Block::Tool(tool) = &entry.block {
                    self.tool_indices.insert(tool.id.clone(), index);
                }
            }
            self.view_gen = self.view_gen.wrapping_add(1);
        }
        self.thinking_started_at = None;
        self.thinking_has_block = false;
    }

    /// `/retry` 撤回尾部预览。重放工具时保留助手正文和所有已提交的工具结果；
    /// 只有收到对应的 `ToolStarted`，才能确定某个取消占位已被重放。
    pub fn rewind_failed_turn(&mut self, keep_reply: bool) -> bool {
        self.replaying_tools = keep_reply;
        let mut removed = false;
        while self
            .blocks
            .last()
            .is_some_and(|entry| trimmable_tail_block(&entry.block, keep_reply))
        {
            self.blocks.pop();
            removed = true;
        }
        if !removed {
            return false;
        }
        self.generation_start = self.generation_start.map(|_| self.blocks.len());
        self.tool_indices
            .retain(|_, index| *index < self.blocks.len());
        self.thinking_started_at = None;
        self.thinking_has_block = false;
        self.view_gen = self.view_gen.wrapping_add(1);
        true
    }

    /// 开始新的思考块：定稿上一块，并登记计时与 usage 回填目标。
    pub fn start_thinking(&mut self) {
        self.finish_thinking();
        self.thinking_has_block = true;
        self.thinking_started_at = Some(std::time::Instant::now());
        self.push_block(Block::Thinking {
            text: String::new(),
            reasoning_tokens: None,
            duration_ms: None,
        });
    }

    /// 结束当前思考块的流式增量并记录实际思考时长。
    ///
    /// 只在思考流真正结束的边界调用：正文/工具开始、下一轮生成开始、提示收尾。
    pub fn finish_thinking(&mut self) {
        let Some(started_at) = self.thinking_started_at.take() else {
            return;
        };
        let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        if let Some(entry) = self
            .blocks
            .iter_mut()
            .rev()
            .find(|entry| matches!(entry.block, Block::Thinking { .. }))
            && let Block::Thinking { duration_ms, .. } = &mut entry.block
        {
            *duration_ms = Some(elapsed_ms);
            entry.touch();
        }
    }

    /// 提示收尾：把耗时与结束时刻回填到最后一条助手块（`Worked for` 尾注）。
    pub fn finish_prompt(&mut self) {
        self.resolve_tool_previews(Vec::new());
        self.finish_thinking();
        let elapsed = self.prompt_started_at.map(|at| at.elapsed());
        let was_cancel_requested = self.cancel_requested;
        self.reset_prompt_state();
        self.prompt_running = false;
        if was_cancel_requested {
            self.set_notice(t!("tui.event.stopped").into_owned());
        }
        let Some(elapsed) = elapsed else {
            return;
        };
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        if let Some(entry) = self
            .blocks
            .iter_mut()
            .rev()
            .take_while(|entry| !matches!(entry.block, Block::User { .. }))
            .find(|entry| matches!(entry.block, Block::Assistant { .. }))
        {
            entry.stamp_prompt(crate::transcript::now_ms(), elapsed_ms);
        }
    }

    /// 在增量流末尾追加文本：已存在同类流式块则续写，否则由调用方先新建。
    pub fn append_streaming(
        &mut self,
        pick: impl Fn(&mut Block) -> Option<&mut String>,
        delta: &str,
    ) {
        let Some(entry) = self.blocks.last_mut() else {
            return;
        };
        let Some(text) = pick(&mut entry.block) else {
            return;
        };
        text.reserve(delta.len());
        text.push_str(delta);
        // 正文继续增长后表格序号与内容都可能漂移，旧图立刻作废。
        // 旧图的清屏由 graphics::emit 在帧后发现并标记，不在这里猜协议。
        entry.text_appended();
    }

    /// 追加受预算约束的流式文本；用于思考内容，避免单个块吞噬整个会话内存。
    pub fn append_streaming_limited(
        &mut self,
        pick: impl Fn(&mut Block) -> Option<&mut String>,
        delta: &str,
        max_bytes: usize,
        marker: &str,
    ) {
        let Some(entry) = self.blocks.last_mut() else {
            return;
        };
        let Some(text) = pick(&mut entry.block) else {
            return;
        };
        if text.len() >= max_bytes {
            return;
        }
        let remaining = max_bytes - text.len();
        if delta.len() <= remaining {
            text.reserve(delta.len());
            text.push_str(delta);
        } else {
            let mut marker_bytes = marker.len().min(remaining);
            while marker_bytes > 0 && !marker.is_char_boundary(marker_bytes) {
                marker_bytes -= 1;
            }
            let prefix_limit = remaining - marker_bytes;
            let mut prefix = prefix_limit.min(delta.len());
            while prefix > 0 && !delta.is_char_boundary(prefix) {
                prefix -= 1;
            }
            text.reserve(prefix + marker_bytes);
            text.push_str(&delta[..prefix]);
            text.push_str(&marker[..marker_bytes]);
        }
        entry.touch();
    }
}

fn preview_call_to_content(
    call: &moc_protocol::ToolPreviewCall,
) -> moc_protocol::ToolPreviewContent {
    moc_protocol::ToolPreviewContent {
        target: call.target.clone(),
        summary: call.summary.clone(),
        body: call.body.clone(),
        language: None,
        truncated: false,
        calls: Vec::new(),
        diff: call.diff.clone(),
        todos: call.todos.clone(),
        entries: call.entries.clone(),
    }
}

/// 提取工具匹配键（路径 / 搜索词 / 命令 / 目标等），用于将真实子调用精准匹配到对应计划行。
fn tool_match_key(
    name: &str,
    arguments: &str,
    preview: Option<&moc_protocol::ToolPreviewContent>,
) -> String {
    let args: serde_json::Value = if arguments.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(arguments).unwrap_or(serde_json::Value::Null)
    };
    let arg_str = |key: &str| {
        args.get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned()
    };
    let arg_arr = |key: &str| {
        args.get(key)
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
    };
    let preview_target = preview.map(|p| p.target.trim()).unwrap_or_default();
    let preview_summary = preview.map(|p| p.summary.trim()).unwrap_or_default();
    let preview_body = preview.map(|p| p.body.trim()).unwrap_or_default();
    let first_non_empty = |candidates: &[&str]| {
        candidates
            .iter()
            .copied()
            .find(|s| !s.is_empty())
            .unwrap_or_default()
            .to_owned()
    };
    match name {
        "read" | "write" | "edit" => {
            let p = arg_str("path");
            first_non_empty(&[&p, preview_target])
        }
        "grep" => {
            let p = arg_str("pattern");
            first_non_empty(&[&p, &arg_arr("literals"), preview_target])
        }
        "find" => {
            let g = arg_arr("glob");
            first_non_empty(&[&g, preview_target])
        }
        "bash" => {
            let d = arg_str("description");
            let c = arg_str("command");
            first_non_empty(&[&d, &c, preview_summary, preview_body])
        }
        "web_fetch" => {
            let u = arg_arr("urls");
            first_non_empty(&[&u, preview_target])
        }
        "skill" => {
            let n = arg_str("name");
            first_non_empty(&[&n, preview_target])
        }
        "message_agent" => {
            let t = arg_str("target");
            first_non_empty(&[&t, preview_target])
        }
        "stop_agent" => {
            let a = arg_str("agent_id");
            first_non_empty(&[&a, preview_target])
        }
        _ => {
            let p = arg_str("path");
            let n = arg_str("name");
            let q = arg_str("query");
            first_non_empty(&[preview_target, &p, &n, &q])
        }
    }
}
