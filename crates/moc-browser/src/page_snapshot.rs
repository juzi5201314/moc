//! 跨帧 ARIA 合并与按页签的行级快照差异。
use super::frames::FrameContext;
use super::*;

impl BrowserSession {
    pub(super) async fn snapshot_tab(
        &self,
        target_id: &str,
        mut opts: Value,
    ) -> Result<Value, BrowserError> {
        self.refresh_tab_meta(target_id).await;
        let mut frame = self.root_frame(target_id).await?;
        if let Some(reference) = opts.get("ref").and_then(Value::as_str).map(str::to_owned) {
            let parts: Vec<&str> = reference.split('.').collect();
            for part in &parts[..parts.len() - 1] {
                frame = self.enter_frame(&frame, json!(part), false).await?;
            }
            opts["ref"] = json!(parts.last().unwrap());
        }
        let limit = opts
            .get("maxChars")
            .and_then(Value::as_u64)
            .unwrap_or(24000)
            .min(100000) as usize;
        let mut remaining = limit;
        let mut result = self.snapshot_frame(frame, opts, 0, &mut remaining).await?;
        if let Some(yaml) = result["yaml"].as_str()
            && yaml.chars().count() > limit
        {
            result["yaml"] = json!(yaml.chars().take(limit).collect::<String>());
            result["truncated"] = json!(true);
        }
        Ok(result)
    }

    fn snapshot_frame<'a>(
        &'a self,
        frame: FrameContext,
        mut opts: Value,
        depth: usize,
        remaining: &'a mut usize,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, BrowserError>> + Send + 'a>>
    {
        Box::pin(async move {
            opts["refPrefix"] = json!(frame.prefix);
            opts["maxChars"] = json!(*remaining);
            let mut result = self
                .call_agent_on_context(
                    &frame.sid,
                    frame.context_id,
                    "snapshot",
                    json!([opts]),
                    false,
                    None,
                )
                .await?;
            let yaml = result["yaml"].as_str().unwrap_or_default().to_owned();
            *remaining = remaining.saturating_sub(yaml.chars().count());
            let mut lines: Vec<String> = yaml.lines().map(str::to_owned).collect();
            let children = result["oopifs"].as_array().cloned().unwrap_or_default();
            // 反向插入保持 page_agent 提供的原始行号不变。
            for child in children.iter().rev() {
                let index = child["lineIndex"].as_u64().unwrap_or(0) as usize + 1;
                if depth >= 8 || *remaining == 0 {
                    result["truncated"] = json!(true);
                    continue;
                }
                let child_result = async {
                    let context = self
                        .enter_frame(&frame, child["frameId"].clone(), false)
                        .await?;
                    self.snapshot_frame(
                        context,
                        json!({"maxDepth": opts.get("maxDepth").cloned().unwrap_or(json!(14))}),
                        depth + 1,
                        remaining,
                    )
                    .await
                }
                .await;
                let indent = "  ".repeat(child["depth"].as_u64().unwrap_or(1) as usize);
                match child_result {
                    Ok(value) => {
                        let text = value["yaml"].as_str().unwrap_or_default();
                        lines.splice(
                            index..index,
                            text.lines().map(|line| format!("{indent}{line}")),
                        );
                        if value["truncated"] == true {
                            result["truncated"] = json!(true);
                        }
                    }
                    Err(error) => {
                        // 页面导航时帧可能脱离；显式标注未获取，避免把不完整快照伪装为完整。
                        lines.insert(
                            index,
                            format!("{indent}- [frame unavailable: {}]", error.code()),
                        );
                        result["truncated"] = json!(true);
                    }
                }
            }
            let merged = lines.join("\n");
            result["yaml"] = json!(merged);
            result.as_object_mut().map(|object| object.remove("oopifs"));
            Ok(result)
        })
    }

    pub async fn snapshot_output(
        &self,
        opts: Value,
        mode: SnapshotRequestMode,
    ) -> Result<SnapshotOutput, BrowserError> {
        let tab = self.resolve_tab(None)?;
        let scoped = opts.get("selector").is_some() || opts.get("ref").is_some();
        let value = self.snapshot_tab(&tab.target_id, opts).await?;
        let url = value["url"].as_str().unwrap_or_default().to_owned();
        let title = value["title"].as_str().unwrap_or_default().to_owned();
        let yaml = value["yaml"].as_str().unwrap_or_default().to_owned();
        let truncated = value["truncated"].as_bool().unwrap_or(false);
        let (rendered, render_mode) = if scoped {
            (yaml.clone(), SnapshotRenderMode::Full)
        } else {
            let mut baselines = self.last_snapshots.lock();
            let rendered = match baselines.get(&tab.target_id).filter(|last| last.url == url) {
                Some(last) if mode != SnapshotRequestMode::Full => {
                    render_diff(&last.yaml, &yaml, mode)
                }
                _ => (yaml.clone(), SnapshotRenderMode::Full),
            };
            baselines.insert(
                tab.target_id,
                LastSnapshot {
                    url: url.clone(),
                    yaml,
                },
            );
            rendered
        };
        Ok(SnapshotOutput {
            url,
            title,
            yaml: rendered,
            truncated,
            mode: render_mode,
        })
    }
}

/// 单个连续变更区间，复杂度 O(n)，额外空间 O(n)；变化分散导致差异更长时自动输出全量。
fn render_diff(old: &str, new: &str, mode: SnapshotRequestMode) -> (String, SnapshotRenderMode) {
    if old == new {
        return (
            "[unchanged since previous snapshot]".into(),
            SnapshotRenderMode::Unchanged,
        );
    }
    let before: Vec<&str> = old.lines().collect();
    let after: Vec<&str> = new.lines().collect();
    let prefix = before
        .iter()
        .zip(&after)
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = before[prefix..]
        .iter()
        .rev()
        .zip(after[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let start = prefix.saturating_sub(2);
    let end_old = (before.len() - suffix + 2).min(before.len());
    let end_new = (after.len() - suffix + 2).min(after.len());
    let mut out = format!(
        "@@ -{},{} +{},{} @@\n",
        start + 1,
        end_old - start,
        start + 1,
        end_new - start
    );
    for line in &before[start..prefix] {
        out.push_str(&format!(" {line}\n"));
    }
    for line in &before[prefix..before.len() - suffix] {
        out.push_str(&format!("-{line}\n"));
    }
    for line in &after[prefix..after.len() - suffix] {
        out.push_str(&format!("+{line}\n"));
    }
    for line in &after[after.len() - suffix..end_new] {
        out.push_str(&format!(" {line}\n"));
    }
    if mode == SnapshotRequestMode::Auto && out.len() >= new.len() {
        (new.into(), SnapshotRenderMode::Full)
    } else {
        (out, SnapshotRenderMode::Diff)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diff_reports_insert_delete_and_unchanged() {
        let (diff, mode) = render_diff("a\nb\nc", "a\nx\nc", SnapshotRequestMode::Diff);
        assert_eq!(mode, SnapshotRenderMode::Diff);
        assert_eq!(diff, "@@ -1,3 +1,3 @@\n a\n-b\n+x\n c\n");
        assert_eq!(
            render_diff("a", "a", SnapshotRequestMode::Auto).1,
            SnapshotRenderMode::Unchanged
        );
        assert!(
            render_diff("a\nb", "a", SnapshotRequestMode::Diff)
                .0
                .contains("-b")
        );
        assert!(
            render_diff("", "a", SnapshotRequestMode::Diff)
                .0
                .contains("+a")
        );
        assert_eq!(
            render_diff("a", "b", SnapshotRequestMode::Auto).1,
            SnapshotRenderMode::Full
        );
    }
}
