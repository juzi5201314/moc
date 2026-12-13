//! 三条摘要管线共用的容量拒绝后拟合。较早的轮次整体让位，最后一轮优先保留用户请求与最新工作组。

use moc_llm::{ContentPart, Message, Role};

use crate::compact::{TokenCounter, tail};

#[cfg(test)]
use crate::compact::messages_tokens;

#[cfg(test)]
fn fit_conversation_to_budget(messages: Vec<Message>, budget: u64) -> Vec<Message> {
    fit(&[], &messages, budget, TokenCounter::default()).0
}

/// 旧检查点与计划属于合成前缀，不能把里面的用户载体当作真实分轮点。
pub(crate) fn fit(
    prefix: &[Message],
    history: &[Message],
    budget: u64,
    counter: TokenCounter,
) -> (Vec<Message>, usize) {
    let mut view = prefix.to_vec();
    let mut remaining = budget.saturating_sub(counter.messages_tokens(prefix));
    let mut end = history.len();
    while end > 0 {
        let start = history[..end]
            .iter()
            .rposition(|m| m.role == Role::User)
            .unwrap_or(0);
        let round = &history[start..end];
        let cost = counter.messages_tokens(round);
        if cost > remaining {
            if end == history.len() {
                let selected = shrink_round(round, remaining, counter);
                if !selected.is_empty() {
                    view.extend(selected);
                    return (view, prompts(&history[..start]));
                }
            }
            break;
        }
        remaining -= cost;
        end = start;
    }
    view.extend_from_slice(&history[end..]);
    (view, prompts(&history[..end]))
}

fn prompts(messages: &[Message]) -> usize {
    messages.iter().filter(|m| m.role == Role::User).count()
}

fn shrink_round(round: &[Message], budget: u64, counter: TokenCounter) -> Vec<Message> {
    let user = round.first().filter(|m| m.role == Role::User);
    let user_cost = user.map_or(0, |m| counter.message_tokens(m));
    let rest = &round[usize::from(user.is_some())..];
    let room = budget.saturating_sub(user_cost);
    if room > 0 && !rest.is_empty() {
        let costs: Vec<_> = rest.iter().map(|m| counter.message_tokens(m)).collect();
        let start = tail::retained_start_with_costs(rest, &costs, room);
        if start < rest.len() {
            let mut selected: Vec<_> = user.into_iter().cloned().collect();
            selected.extend_from_slice(&rest[start..]);
            // 最近的一组单独超预算，只缩结果正文，不拆工具调用与回执。
            let results = selected.iter().filter(|m| m.role == Role::Tool).count();
            if results > 0 && counter.messages_tokens(&selected) > budget {
                let overhead = selected
                    .iter()
                    .filter(|m| m.role != Role::Tool)
                    .map(|m| counter.message_tokens(m))
                    .sum::<u64>();
                let share = (budget.saturating_sub(overhead) / results as u64)
                    .saturating_sub(crate::compact::MESSAGE_TOKEN_OVERHEAD + 8);
                for msg in selected.iter_mut().filter(|m| m.role == Role::Tool) {
                    for part in &mut msg.content {
                        if let ContentPart::ToolResult(result) = part {
                            result.content = excerpt(&result.content, share, counter);
                        }
                    }
                }
            }
            if selected.first().is_some_and(|m| m.role != Role::Tool)
                && rest[start].role != Role::Tool
                && counter.messages_tokens(&selected) <= budget
            {
                return selected;
            }
        }
    }
    // 连一个原子组也放不下时，退到请求与最近回复的文本摘录，绝不序列化思维链或图片。
    let request = user.map(Message::text).unwrap_or_default();
    let answer = rest
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .map(Message::text)
        .unwrap_or_default();
    let text = if answer.is_empty() {
        request
    } else {
        format!("{request}\nAssistant: {answer}")
    };
    let wrap =
        |text: &str| Message::user_text(format!("<oversized-prompt>\n{text}\n</oversized-prompt>"));
    let available = budget.saturating_sub(counter.message_tokens(&wrap("")) + 2);
    if available == 0 || text.is_empty() {
        return Vec::new();
    }
    let message = wrap(&excerpt(&text, available, counter));
    if counter.message_tokens(&message) <= budget {
        vec![message]
    } else {
        Vec::new()
    }
}

pub(crate) fn excerpt(text: &str, budget: u64, counter: TokenCounter) -> String {
    if counter.count(text) <= budget {
        return text.to_owned();
    }
    let mark = "\n[…]\n";
    let available = budget.saturating_sub(counter.count(mark) + 2);
    let head = counter.prefix_within_tokens(text, available / 2);
    let tail = counter.suffix_within_tokens(&text[head.len()..], available / 2);
    format!("{head}{mark}{tail}")
}

#[cfg(test)]
mod tests {
    use moc_llm::ToolCall;

    use super::*;

    fn text_tokens(chars: usize) -> String {
        "a".repeat(chars * 4)
    }

    #[test]
    fn whole_rounds_are_dropped_and_tool_pairs_stay_together() {
        let round_one = vec![
            Message::user_text(text_tokens(100)),
            Message {
                role: Role::Assistant,
                content: moc_llm::message_content![ContentPart::ToolCall(ToolCall::new(
                    "c1",
                    "read",
                    r#"{"path":"a"}"#,
                ))],
            },
            Message::tool_result("c1", text_tokens(100), false),
        ];
        let round_two = vec![Message::user_text("第二轮")];
        let mut messages = round_one;
        messages.extend(round_two);

        let fitted = fit_conversation_to_budget(messages.clone(), 50);
        assert_eq!(
            fitted,
            vec![Message::user_text("第二轮")],
            "只保留最新完整轮次"
        );

        let fitted = fit_conversation_to_budget(messages, 1_000);
        assert_eq!(fitted.len(), 4, "预算足够时整轮保留");
        assert!(fitted.iter().any(|message| message.role == Role::Tool));
    }

    #[test]
    fn oversized_newest_round_keeps_request_owner_and_truncated_results() {
        let prompt = Message::user_text(text_tokens(50));
        let owner = Message {
            role: Role::Assistant,
            content: moc_llm::message_content![ContentPart::ToolCall(ToolCall::new(
                "c1",
                "read",
                r#"{"path":"a"}"#,
            ))],
        };
        let messages = vec![
            prompt.clone(),
            owner.clone(),
            Message::tool_result("c1", text_tokens(4_000), false),
        ];
        let fitted = fit_conversation_to_budget(messages, 400);
        assert_eq!(fitted.len(), 3, "{fitted:?}");
        assert_eq!(fitted[0], prompt, "这一轮的用户请求必须保留");
        assert_eq!(fitted[1], owner);
        assert_eq!(fitted[2].role, Role::Tool, "工具结果必须与调用配对");
        assert!(
            messages_tokens(&fitted) <= 400,
            "裁剪后应有界：{}",
            messages_tokens(&fitted)
        );

        let fitted = fit_conversation_to_budget(vec![Message::user_text(text_tokens(4_000))], 100);
        assert_eq!(fitted.len(), 1);
        assert!(
            messages_tokens(&fitted) <= 140,
            "{}",
            messages_tokens(&fitted)
        );
    }
}
