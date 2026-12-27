//! 仅投影最终模型交付。硬预览、终端着色、原始归档与执行状态不随本轮余量变化。
use super::{CallBudget, Delivery, PageGrant, PreparedOutput, Preview, ToolOutput};
use crate::resources::ArtifactStore;
use crate::tools::{ToolControl, ToolOutcome};

impl PreparedOutput {
    fn model_only(&mut self, visible: String) {
        let original = std::mem::replace(&mut self.content, visible);
        self.display.get_or_insert(original);
    }

    pub(crate) async fn project(
        &mut self,
        delivery: &Delivery,
        name: &str,
        outcome: &ToolOutcome,
        artifacts: &ArtifactStore,
    ) -> (bool, Vec<PageGrant>) {
        let budget = delivery.budget;
        if let Some(page) = delivery.take() {
            // 取消、读取硬限制或钩子失败可能已经用错误替换了生成中的页面。
            if outcome.is_error
                && !(name == "edit" && matches!(outcome.content, ToolOutput::Verbatim(_)))
            {
                return (false, Vec::new());
            }
            let Some(mut visible) = page.visible else {
                return (false, page.grants);
            };
            if let Some(preview) = self.preview.as_ref() {
                if budget.fits(&self.content) {
                    return (false, Vec::new());
                }
                visible.push_str(&format!("\n[Full output: {}]", preview.uri));
                self.preview = None;
            }
            self.model_only(visible);
            return (true, page.grants);
        }
        // 终态、写入回执、失败诊断和控制协议不可拆分。进程的状态与诊断在独立后缀，
        // 即使进程失败，日志正文仍可按预算预览。JSON 查询只交付完整值或完整归档地址。
        let file = matches!(outcome.content, ToolOutput::File { .. });
        let query = name == "read"
            && outcome
                .structured_content
                .as_ref()
                .is_some_and(|v| v.is_array());
        let listing =
            matches!(name, "read" | "find") && matches!(outcome.content, ToolOutput::Text(_));
        if outcome.control != ToolControl::Continue
            || outcome.is_error && !file
            || outcome.structured_content.is_some() && !query
            || !(file || query || listing || name == "execute")
            || budget.fits(&self.content)
        {
            return (false, Vec::new());
        }
        let Some(uri) = self.archive_uri(Some(&outcome.content), artifacts).await else {
            return (false, Vec::new());
        };
        let json = query
            || (name == "execute"
                && matches!(&outcome.content, ToolOutput::Text(text)
            if text.starts_with(['{', '[']) && serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()));
        if json {
            let visible = format!(
                "[JSON result exceeds the context budget; read the complete result at {uri}]"
            );
            self.preview = Some(Preview {
                gap: 0..visible.len(),
                uri,
            });
            self.model_only(visible);
        } else if listing {
            // 路径不能切半；若首条都放不下，仅交付可直接续读的归档地址。
            let marker = format!("\n[… full listing: {uri}]");
            let room = budget.tokens.saturating_sub(budget.counter.count(&marker));
            let prefix = budget
                .counter
                .prefix_within_tokens(self.visible_parts()[0], room);
            let lines = prefix.rsplit_once('\n').map_or("", |(lines, _)| lines);
            let visible = format!("{lines}{marker}");
            self.preview = Some(Preview {
                gap: lines.len()..visible.len(),
                uri,
            });
            self.model_only(visible);
        } else {
            let suffix = match &outcome.content {
                ToolOutput::File { suffix, .. } => suffix.as_str(),
                _ => "",
            };
            self.shorten(budget, uri, suffix, outcome.is_error);
        }
        (true, Vec::new())
    }

    pub(crate) async fn shorten_combined(
        &mut self,
        budget: CallBudget,
        artifacts: &ArtifactStore,
    ) -> bool {
        if budget.fits(&self.content) {
            return false;
        }
        let Some(uri) = self.archive_uri(None, artifacts).await else {
            return false;
        };
        self.shorten(budget, uri, "", false);
        true
    }

    async fn archive_uri(
        &self,
        source: Option<&ToolOutput>,
        artifacts: &ArtifactStore,
    ) -> Option<String> {
        if let Some(preview) = &self.preview {
            return Some(preview.uri.clone());
        }
        let result = match source {
            Some(ToolOutput::File { path, .. }) => artifacts.uri_for_path(path),
            _ => artifacts.archive_text(&self.content).await,
        };
        // 新增的软预览不能把已交付的成功结果变为归档错误。
        result
            .inspect_err(|error| tracing::warn!(%error, "软预览无法归档，保留原工具结果"))
            .ok()
    }

    /// 在已有硬预览的两侧分别取样，绝不跨过省略区。错误日志偏向尾部，保留最后的诊断。
    fn shorten(&mut self, budget: CallBudget, uri: String, suffix: &str, failed: bool) {
        let body = &self.content[..self.content.len() - suffix.len()];
        let marker = format!("\n[… full output: {uri}]\n");
        let counter = budget.counter;
        let room = budget
            .tokens
            .saturating_sub(counter.count(&marker) + counter.count(suffix));
        let head_source = self.preview.as_ref().map_or(body, |p| &body[..p.gap.start]);
        let head = counter.prefix_within_tokens(head_source, room / if failed { 3 } else { 2 });
        let tail_source = &body[self.preview.as_ref().map_or(head.len(), |p| p.gap.end)..];
        let tail_room = room.saturating_sub(counter.count(head));
        let tail = counter.suffix_within_tokens(
            tail_source,
            if failed { tail_room.max(16) } else { tail_room },
        );
        let visible = format!("{head}{marker}{tail}{suffix}");
        self.preview = Some(Preview {
            gap: head.len()..head.len() + marker.len(),
            uri,
        });
        self.model_only(visible);
    }
}
