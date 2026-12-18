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

/// 行级 Myers Diff 编辑操作（零外部依赖，O(ND)）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

/// Myers 最大编辑步数上限；超过说明整页大改，直接退化为块替换（在 Auto 模式下会回退 Full）。
const MAX_MYERS_D: usize = 256;

fn myers_diff_lines(a: &[&str], b: &[&str]) -> Option<Vec<DiffOp>> {
    let n = a.len();
    let m = b.len();
    let max_d = (n + m).min(MAX_MYERS_D);
    let offset = max_d as isize;
    let width = 2 * max_d + 1;
    let mut v = vec![0isize; width];
    let mut trace: Vec<Vec<isize>> = Vec::new();

    'outer: for d in 0..=max_d {
        trace.push(v.clone());
        let d_i = d as isize;
        let mut k = -d_i;
        while k <= d_i {
            let idx = (k + offset) as usize;
            let mut x = if k == -d_i || (k != d_i && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;
            while (x as usize) < n && (y as usize) < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x as usize >= n && y as usize >= m {
                break 'outer;
            }
            k += 2;
        }
        if d == max_d {
            return None;
        }
    }

    let mut ops = Vec::with_capacity(n + m);
    let mut x = n as isize;
    let mut y = m as isize;
    for d in (1..trace.len()).rev() {
        let prev_v = &trace[d];
        let d_i = d as isize;
        let k = x - y;
        let idx = (k + offset) as usize;
        let prev_k = if k == -d_i || (k != d_i && prev_v[idx - 1] < prev_v[idx + 1]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = prev_v[(prev_k + offset) as usize];
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(DiffOp::Equal(x as usize, y as usize));
        }
        if x == prev_x {
            y -= 1;
            ops.push(DiffOp::Insert(y as usize));
        } else {
            x -= 1;
            ops.push(DiffOp::Delete(x as usize));
        }
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        ops.push(DiffOp::Equal(x as usize, y as usize));
    }
    ops.reverse();
    Some(ops)
}

/// 多块行级 Unified Diff（前后各保留 2 行上下文，相邻块自动合并）；差异更长时 Auto 模式回退全量。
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

    let mid_before = &before[prefix..before.len() - suffix];
    let mid_after = &after[prefix..after.len() - suffix];

    let mut ops = Vec::with_capacity(before.len().max(after.len()) + 16);
    for i in 0..prefix {
        ops.push(DiffOp::Equal(i, i));
    }
    if let Some(mid_ops) = myers_diff_lines(mid_before, mid_after) {
        for op in mid_ops {
            match op {
                DiffOp::Equal(i, j) => ops.push(DiffOp::Equal(prefix + i, prefix + j)),
                DiffOp::Delete(i) => ops.push(DiffOp::Delete(prefix + i)),
                DiffOp::Insert(j) => ops.push(DiffOp::Insert(prefix + j)),
            }
        }
    } else {
        for i in prefix..before.len() - suffix {
            ops.push(DiffOp::Delete(i));
        }
        for j in prefix..after.len() - suffix {
            ops.push(DiffOp::Insert(j));
        }
    }
    let old_tail_start = before.len() - suffix;
    let new_tail_start = after.len() - suffix;
    for k in 0..suffix {
        ops.push(DiffOp::Equal(old_tail_start + k, new_tail_start + k));
    }

    const CONTEXT: usize = 2;
    let mut change_ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < ops.len() {
        if matches!(ops[i], DiffOp::Equal(_, _)) {
            i += 1;
            continue;
        }
        let start = i.saturating_sub(CONTEXT);
        let mut end = i + 1;
        while end < ops.len() && !matches!(ops[end], DiffOp::Equal(_, _)) {
            end += 1;
        }
        let hunk_end = (end + CONTEXT).min(ops.len());
        if let Some(last) = change_ranges.last_mut()
            && start <= last.1
        {
            last.1 = hunk_end;
        } else {
            change_ranges.push((start, hunk_end));
        }
        i = end;
    }

    let mut out = String::new();
    for (h_start, h_end) in change_ranges {
        let slice = &ops[h_start..h_end];
        let old_count = slice
            .iter()
            .filter(|op| matches!(op, DiffOp::Equal(_, _) | DiffOp::Delete(_)))
            .count();
        let new_count = slice
            .iter()
            .filter(|op| matches!(op, DiffOp::Equal(_, _) | DiffOp::Insert(_)))
            .count();
        let old_start = slice
            .iter()
            .find_map(|op| match *op {
                DiffOp::Equal(oi, _) | DiffOp::Delete(oi) => Some(oi + 1),
                DiffOp::Insert(_) => None,
            })
            .unwrap_or(1);
        let new_start = slice
            .iter()
            .find_map(|op| match *op {
                DiffOp::Equal(_, ni) | DiffOp::Insert(ni) => Some(ni + 1),
                DiffOp::Delete(_) => None,
            })
            .unwrap_or(1);
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            old_start, old_count, new_start, new_count
        ));
        for op in slice {
            match *op {
                DiffOp::Equal(oi, _) => {
                    out.push(' ');
                    out.push_str(before[oi]);
                    out.push('\n');
                }
                DiffOp::Delete(oi) => {
                    out.push('-');
                    out.push_str(before[oi]);
                    out.push('\n');
                }
                DiffOp::Insert(ni) => {
                    out.push('+');
                    out.push_str(after[ni]);
                    out.push('\n');
                }
            }
        }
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

    #[test]
    fn myers_diff_produces_separate_hunks_for_distant_changes() {
        let mut old_lines: Vec<String> = (1..=30).map(|i| format!("- item {i}")).collect();
        let mut new_lines = old_lines.clone();
        new_lines[1] = "- item 2 updated".into();
        new_lines[28] = "- item 29 updated".into();
        let old = old_lines.join("\n");
        let new = new_lines.join("\n");
        let (diff, mode) = render_diff(&old, &new, SnapshotRequestMode::Auto);
        assert_eq!(mode, SnapshotRenderMode::Diff);
        assert_eq!(diff.matches("@@ ").count(), 2);
        assert!(diff.contains("- item 2 updated"));
        assert!(diff.contains("- item 29 updated"));
        assert!(!diff.contains("- item 15"));
        let _ = old_lines.pop();
    }
}
