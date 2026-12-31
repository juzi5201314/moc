//! Grill 访谈提醒与决策面包屑短签（1–2 词硬约束）提取、合并与凝练回填。

use moc_protocol::methods::{AskQuestion, AskResult, GrillDecision, GrillIntensity};
use serde::Deserialize;

/// 模型在后续 `ask` 或 `plan` 调用中顺手回填的自定义长答短签。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedDecisionInput {
    pub id: String,
    pub value: String,
}

/// Grill 访谈强度的动态提醒正文；`Off` 返回 `None`，由调用方触发 Retract 回归普通 Plan 要求。
pub fn reminder_text(intensity: GrillIntensity) -> Option<String> {
    const COMMON_RULES: &str = "Rules: explore the codebase instead of asking what code can answer; ask 1 focused question per ask call with a 1-2 word header, recommended option(s), an optional 1-2 word option tag when label is longer, and preview for visual/structural single-select comparisons. If the user's prior answer was long freeform text, condense it to 1-2 words via resolved_decisions on your next ask or plan call.";
    let body = match intensity {
        GrillIntensity::Off => return None,
        GrillIntensity::Quick => format!(
            "Grill interview active (intensity: quick). Before drafting the plan, actively interview the user on every major decision (architecture, tech choices, scope boundaries, irreversible trade-offs, primary UX) until aligned; decide routine implementation details yourself using codebase conventions. {COMMON_RULES} Draft and submit the plan via plan + exit_plan once major decisions are settled."
        ),
        GrillIntensity::Balanced => format!(
            "Grill interview active (intensity: balanced). Walk down each branch of the design tree before drafting the plan, resolving dependencies one by one across major decisions, module responsibilities, interfaces/schemas, data/state flows, key error/edge policies, and core UX; skip only trivial details or facts answerable from the codebase. {COMMON_RULES} Draft and submit the plan via plan + exit_plan once the design tree reaches shared understanding."
        ),
        GrillIntensity::Deep => format!(
            "Grill interview active (intensity: deep). Exhaustively walk every branch of the design tree down to leaf details before drafting the plan: cover architecture, interfaces, field names/semantics, defaults, UX micro-interactions, copy/tone, edge cases, failure/fallback/migration behavior, concurrency/persistence, and test boundaries. Make zero unconfirmed assumptions; let the user decide every detail not already fixed by the codebase. {COMMON_RULES} Draft and submit the plan via plan + exit_plan only after all branches are resolved."
        ),
    };
    Some(body)
}

/// 从 Grill 切回 `Off` 时的撤回说明：不硬禁止提问，回归普通 Plan 默认要求。
pub const RETRACT_REMINDER: &str = "Grill interview intensity is now off: revert to standard Plan mode guidelines (still use ask if blocking ambiguities or major decisions impacting the plan/project remain; otherwise draft and submit the plan using all agreed decisions).";

const MAX_LATIN_WORDS: usize = 2;
const MAX_LATIN_CHARS: usize = 16;
const MAX_CJK_CHARS: usize = 6;

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

fn is_trailing_punct(ch: char) -> bool {
    matches!(
        ch,
        '.' | ',' | ';' | ':' | '!' | '?' | '。' | '，' | '；' | '：' | '！' | '？' | '-' | '_'
    )
}

fn has_sentence_punct(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch,
            '\n' | '\r' | '。' | '，' | '；' | '！' | '？' | '.' | ',' | ';' | '!' | '?'
        )
    })
}

/// 硬长度与词数闸门：把任意原始短语收紧为最多 1–2 个词的紧凑决策短签，物理杜绝句子或段落。
pub fn compact_decision_token(raw: &str) -> String {
    let words: Vec<&str> = raw
        .split_whitespace()
        .map(|part| part.trim_matches(is_trailing_punct))
        .filter(|part| !part.is_empty())
        .collect();
    if words.is_empty() {
        return String::new();
    }
    let joined = words
        .into_iter()
        .take(MAX_LATIN_WORDS)
        .collect::<Vec<_>>()
        .join(" ");
    let cjk = joined.chars().any(is_cjk);
    let max_chars = if cjk { MAX_CJK_CHARS } else { MAX_LATIN_CHARS };
    let count = joined.chars().count();
    if count <= max_chars {
        return joined;
    }
    let keep = max_chars.saturating_sub(1).max(1);
    let mut clipped: String = joined.chars().take(keep).collect();
    while clipped
        .chars()
        .last()
        .is_some_and(|ch| ch.is_whitespace() || is_trailing_punct(ch))
    {
        clipped.pop();
    }
    if clipped.is_empty() {
        clipped = joined.chars().take(keep).collect();
    }
    clipped.push('…');
    clipped
}

/// 判断用户手写的自定义输入本身是否已经足够短（1–2 词、非句子）；是则返回短签，否则返回 `None`。
pub fn short_custom_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || has_sentence_punct(trimmed) {
        return None;
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() > MAX_LATIN_WORDS {
        return None;
    }
    let compact = words.join(" ");
    let max_chars = if compact.chars().any(is_cjk) {
        MAX_CJK_CHARS
    } else {
        MAX_LATIN_CHARS
    };
    if compact.chars().count() > max_chars {
        return None;
    }
    let token = compact_decision_token(&compact);
    (!token.is_empty()).then_some(token)
}

/// 从一次已作答的 `ask` 调用提取 1–2 词决策短签列表（未作答的跳过）。
pub fn extract_decisions(questions: &[AskQuestion], result: &AskResult) -> Vec<GrillDecision> {
    let mut out = Vec::new();
    for question in questions {
        let Some(answer) = result.answers.iter().find(|entry| entry.id == question.id) else {
            continue;
        };
        let custom = answer
            .custom
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        if answer.selected.is_empty() && custom.is_none() {
            continue;
        }
        let topic = question
            .header
            .as_deref()
            .map(compact_decision_token)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| {
                let fallback = compact_decision_token(&question.id.replace(['_', '-'], " "));
                if fallback.is_empty() {
                    "Topic".to_owned()
                } else {
                    fallback
                }
            });

        let selected_tags: Vec<String> = answer
            .selected
            .iter()
            .filter_map(|picked| {
                let raw = question
                    .options
                    .iter()
                    .find(|option| option.label == *picked)
                    .and_then(|option| option.tag.as_deref())
                    .map(str::trim)
                    .filter(|tag| !tag.is_empty())
                    .unwrap_or(picked.as_str());
                let token = compact_decision_token(raw);
                (!token.is_empty()).then_some(token)
            })
            .collect();

        let value = match (selected_tags.as_slice(), custom) {
            ([], Some(text)) => short_custom_value(text).unwrap_or_else(|| "Custom".to_owned()),
            ([first], None) => first.clone(),
            ([first, rest @ ..], None) => format!("{first} +{}", rest.len()),
            ([first], Some(_)) => format!("{first}*"),
            ([first, rest @ ..], Some(_)) => format!("{first} +{}*", rest.len()),
            ([], None) => continue,
        };

        let full_answer = match (answer.selected.is_empty(), custom) {
            (true, Some(text)) => text.to_owned(),
            (false, Some(text)) => format!("{} ({text})", answer.selected.join(", ")),
            (false, None) => answer.selected.join(", "),
            (true, None) => String::new(),
        };

        out.push(GrillDecision {
            id: question.id.clone(),
            topic,
            value,
            question: question.question.clone(),
            answer: full_answer,
        });
    }
    out
}

/// 将新提取的决策并入当前列表（同 id 原地更新，新 id 追加）；返回是否发生变化。
pub fn merge_decisions(target: &mut Vec<GrillDecision>, incoming: Vec<GrillDecision>) -> bool {
    let mut changed = false;
    for item in incoming {
        if let Some(existing) = target.iter_mut().find(|entry| entry.id == item.id) {
            if *existing != item {
                *existing = item;
                changed = true;
            }
        } else {
            target.push(item);
            changed = true;
        }
    }
    changed
}

/// 应用模型在后续 `ask` / `plan` 调用中顺手回填的 1–2 词短签；返回是否发生变化。
pub fn apply_resolved_decisions(
    target: &mut [GrillDecision],
    updates: &[ResolvedDecisionInput],
) -> bool {
    let mut changed = false;
    for update in updates {
        let token = compact_decision_token(&update.value);
        if token.is_empty() {
            continue;
        }
        if let Some(existing) = target.iter_mut().find(|entry| entry.id == update.id)
            && existing.value != token
        {
            existing.value = token;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_protocol::methods::{AskAnswer, AskOption};

    #[test]
    fn compact_token_enforces_two_word_and_length_bounds() {
        assert_eq!(compact_decision_token("SQLite"), "SQLite");
        assert_eq!(compact_decision_token("Redis Session"), "Redis Session");
        assert_eq!(
            compact_decision_token("Use SQLite with WAL mode enabled"),
            "Use SQLite"
        );
        assert_eq!(compact_decision_token("存储方案："), "存储方案");
        assert_eq!(
            compact_decision_token("非常长的中文决策方案描述"),
            "非常长的中…"
        );
    }

    #[test]
    fn extract_decisions_uses_tags_and_never_leaks_long_custom_sentences() {
        let questions = vec![
            AskQuestion {
                id: "storage".into(),
                question: "Which database should we use?".into(),
                header: Some("Storage".into()),
                multi: false,
                recommended: vec![0],
                options: vec![
                    AskOption {
                        label: "Use SQLite with WAL mode".into(),
                        description: None,
                        preview: None,
                        tag: Some("SQLite".into()),
                    },
                    AskOption {
                        label: "PostgreSQL".into(),
                        description: None,
                        preview: None,
                        tag: None,
                    },
                ],
            },
            AskQuestion {
                id: "auth".into(),
                question: "How should users authenticate?".into(),
                header: Some("Auth".into()),
                multi: false,
                recommended: vec![],
                options: vec![
                    AskOption {
                        label: "JWT".into(),
                        description: None,
                        preview: None,
                        tag: None,
                    },
                    AskOption {
                        label: "Cookie".into(),
                        description: None,
                        preview: None,
                        tag: None,
                    },
                ],
            },
        ];
        let result = AskResult {
            answers: vec![
                AskAnswer {
                    id: "storage".into(),
                    selected: vec!["Use SQLite with WAL mode".into()],
                    custom: None,
                    attachments: Vec::new(),
                },
                AskAnswer {
                    id: "auth".into(),
                    selected: Vec::new(),
                    custom: Some(
                        "I do not want JWT; please store server sessions in Redis with HttpOnly cookies."
                            .into(),
                    ),
                    attachments: Vec::new(),
                },
            ],
        };
        let mut decisions = extract_decisions(&questions, &result);
        assert_eq!(decisions.len(), 2);
        assert_eq!(decisions[0].topic, "Storage");
        assert_eq!(decisions[0].value, "SQLite");
        assert_eq!(decisions[1].topic, "Auth");
        assert_eq!(decisions[1].value, "Custom");
        assert!(decisions[1].answer.contains("Redis"));

        // 下一轮模型顺手凝练回填 1-2 词短签。
        let updated = apply_resolved_decisions(
            &mut decisions,
            &[ResolvedDecisionInput {
                id: "auth".into(),
                value: "Redis Session".into(),
            }],
        );
        assert!(updated);
        assert_eq!(decisions[1].value, "Redis Session");
    }

    #[test]
    fn short_custom_answer_is_shown_directly_without_waiting() {
        assert_eq!(
            short_custom_value("PostgreSQL").as_deref(),
            Some("PostgreSQL")
        );
        assert_eq!(short_custom_value("本地文件").as_deref(), Some("本地文件"));
        assert_eq!(short_custom_value("Use postgres, and add pooling."), None);
        assert_eq!(short_custom_value("one two three"), None);
    }
}
