//! 选择压缩后保留的连续历史；不拆开一次工具调用与其返回结果。

use std::sync::Arc;

use moc_llm::{ContentPart, Message, Role, ToolCall};

use super::{archive, input, replay};
use crate::session::state::SessionState;

pub(super) fn retained_start(history: &[Message], budget: u64) -> usize {
    let costs: Vec<u64> = history.iter().map(super::message_tokens).collect();
    retained_start_with_costs(history, &costs, budget)
}

pub(super) fn retained_start_with_costs(history: &[Message], costs: &[u64], budget: u64) -> usize {
    debug_assert_eq!(history.len(), costs.len());
    // 冷路径上的顺序分组：组数随消息数增长，Vec 保存有序边界；pending 由工具调用 ID 点查。
    let mut groups: Vec<(usize, u64)> = Vec::new();
    let mut pending = std::collections::HashSet::new();
    for (index, (message, &cost)) in history.iter().zip(costs).enumerate() {
        // 运行时提醒（Role::Custom）依附在相邻前组上，不能在末尾单独占掉“最新原子组”席位，
        // 否则紧前的真实工作组一旦超出预算就会被整段裁掉，只剩一条孤立提醒。
        if groups.is_empty()
            || (pending.is_empty() && !matches!(message.role, Role::Tool | Role::Custom))
        {
            groups.push((index, 0));
        }
        for id in message.content.tool_call_ids() {
            pending.insert(id);
        }
        for id in message.content.tool_result_ids() {
            pending.remove(id);
        }
        groups.last_mut().expect("每条消息都有所属组").1 =
            groups.last().expect("每条消息都有所属组").1.saturating_add(cost);
    }
    // 纯摘要仍不能吞掉尚待执行的工具调用，否则之后的结果会失去请求所有者。
    if budget == 0 && pending.is_empty() {
        return history.len();
    }
    let mut start = history.len();
    let mut retained = 0u64;
    for (index, cost) in groups.into_iter().rev() {
        if start < history.len() && retained.saturating_add(cost) > budget {
            break;
        }
        // 最新原子组不可拆；它单独超预算是唯一例外，不扩展到整个用户回合。
        start = index;
        retained = retained.saturating_add(cost);
    }
    if start == 0 && retained <= budget && pending.is_empty() {
        // 整段都能保留时手动压缩仍应生成摘要，而不是把全部正文和重复摘要叠加。
        history.len()
    } else {
        start
    }
}

/// 在原始预算选出的尾部中折叠已落盘的大正文，不用腾出的额度回填更旧的批量数据。
/// 读取后紧接的写入可能是在转换或核对数据；保留两侧，即使输入输出路径不同。
/// 只在生成或重放完整检查点时构造稀疏替换表，后续每轮不再解析写入参数。
pub(crate) fn projected_writes(state: &SessionState) -> Arc<[(usize, Message)]> {
    if !matches!(&state.summary, Some((method, _)) if method == "soft")
        || !state
            .summary_reminder
            .as_deref()
            .is_some_and(|s| s.contains(archive::INDEX_URI))
    {
        return Arc::default();
    }
    let mut projected = Vec::new();
    let mut after_read = false;
    let mut pending = std::collections::HashSet::new();
    for (index, entry) in replay::context_entries(state, state.context_start..state.compact_end) {
        let message = &entry.message;
        if matches!(message.role, Role::Custom | Role::Tool) {
            continue;
        }
        let paired = std::mem::take(&mut after_read);
        if message.role != Role::Assistant || message.content.tool_call_ids().next().is_none() {
            continue;
        }
        message.content.with_parts(|parts| {
            after_read = parts.iter().any(|p| {
                matches!(p, ContentPart::ToolCall(c) if c.name == "read")
            });
            let large_write = |part: &ContentPart| {
                matches!(part, ContentPart::ToolCall(c) if c.name == "write" && c.arguments.len() > 1024)
            };
            if paired || after_read || !parts.iter().any(large_write) {
                return;
            }
            // 只认本组成功的回执，不能跨组复用同名调用 ID，也不能修改在途组。
            pending.clear();
            pending.extend(message.content.tool_call_ids());
            for (_, result) in replay::context_entries(state, index + 1..state.compact_end)
                .take_while(|(_, e)| matches!(e.message.role, Role::Tool | Role::Custom))
            {
                for (id, status) in replay::tool_outcomes(result) {
                    if status == moc_protocol::ToolStatus::Completed {
                        pending.remove(id);
                    }
                }
            }
            if !pending.is_empty() {
                return;
            }
            let content = replay::project_parts(parts, |part| {
                let ContentPart::ToolCall(call) = part else { return None };
                if call.name != "write" {
                    return None;
                }
                let args = input::omit_body(call, archive::INDEX_URI, &entry.id)?;
                Some(ContentPart::ToolCall(ToolCall::new(&call.id, &call.name, args)))
            });
            if let Some(content) = content {
                projected.push((index, Message { role: Role::Assistant, content }));
            }
        });
    }
    debug_assert!(projected.windows(2).all(|w| w[0].0 < w[1].0));
    projected.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_llm::{ContentPart, ToolCall};

    fn call(id: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: moc_llm::message_content![ContentPart::ToolCall(ToolCall::new(
                id,
                "read",
                r#"{"path":"a.rs"}"#,
            ))],
        }
    }

    #[test]
    fn long_user_turn_keeps_recent_complete_tool_groups() {
        let history = vec![
            Message::user_text("物品不要写死，应兼容 XML mod"),
            call("old"),
            Message::tool_result("old", "旧代码".repeat(50_000), false),
            call("new"),
            Message::tool_result("new", "当前迁移尚未验证", false),
        ];
        let budget = super::super::messages_tokens(&history[3..]);
        assert_eq!(retained_start(&history, budget), 3);
    }

    #[test]
    fn newest_atomic_group_is_the_only_budget_exception() {
        let history = vec![
            Message::user_text("要求"),
            call("a"),
            Message::tool_result("a", "x".repeat(1000), false),
        ];
        assert_eq!(retained_start(&history, 10), 1);
        assert_eq!(retained_start(&history, 0), history.len(), "零预算是纯摘要");
    }

    #[test]
    fn only_atomic_group_is_retained_when_it_exceeds_the_budget() {
        let history = vec![
            call("a"),
            Message::tool_result("a", "x".repeat(1000), false),
        ];
        assert_eq!(retained_start(&history, 10), 0);
        assert_eq!(retained_start(&history, 1000), history.len());
    }

    #[test]
    fn pending_tool_call_survives_even_zero_budget() {
        let history = vec![Message::user_text("执行读取"), call("pending")];
        assert_eq!(retained_start(&history, 0), 1);
    }

    #[test]
    fn parallel_results_and_injected_messages_keep_their_owner() {
        let mut owner = call("a");
        owner
            .content
            .push(ContentPart::ToolCall(ToolCall::new("b", "read", "{}")));
        let history = vec![
            Message::user_text("旧任务"),
            owner,
            Message::tool_result("b", "b", false),
            Message::custom("运行时提醒"),
            Message::tool_result("a", "a", false),
            Message::assistant_text("当前结论"),
        ];
        let budget = super::super::messages_tokens(&history[2..]);
        assert_eq!(
            retained_start(&history, budget),
            5,
            "整组放不下时不能保留孤立结果"
        );
        assert_eq!(
            retained_start(&history, super::super::messages_tokens(&history[1..])),
            1
        );
    }

    #[test]
    fn trailing_custom_reminder_does_not_evict_latest_work_group() {
        let history = vec![
            Message::user_text("纠正目录"),
            call("a"),
            Message::tool_result("a", "x".repeat(4_000), false),
            Message::custom("<system-reminder>3 todo items open.</system-reminder>"),
        ];
        // 即使最新真实工具组单独超过预算，末尾的系统提醒也不能顶掉它导致只剩提醒。
        assert_eq!(retained_start(&history, 100), 1);
    }
}
