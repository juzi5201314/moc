//! 用户侧技能目录与当前上下文加载状态；查看不触发技能加载。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use moc_llm::{ContentPart, Message, Role};
use moc_protocol::{
    RpcError, RpcErrorCode, SkillCompression, SkillInfo, SkillsListParams, SkillsListResult,
    ToolStatus, TranscriptChildCall,
};

use super::{Core, to_rpc};
use crate::compact::estimate_tokens;
use crate::skills::catalog::uncached_description;

pub(super) async fn list(
    core: &Core,
    ctx: &moc_protocol::RequestContext,
    params: SkillsListParams,
) -> Result<SkillsListResult, RpcError> {
    let (index, loaded) = if let Some(session_id) = params.session_id.as_deref() {
        let (record, _, index) = core.resource_context(ctx, session_id).await?;
        // 从当前上下文重建，覆盖恢复、回退、压缩与 PTC 嵌套调用，不依赖进程内缓存。
        let loaded = {
            let state = record.state.lock().await;
            loaded_names(
                &crate::compact::replay::model_messages(&state, None, None),
                &state.child_calls,
            )
        };
        (index, loaded)
    } else {
        let cwd = params
            .cwd
            .unwrap_or_else(|| core.inner.boot.cwd.to_string_lossy().into_owned());
        let flags = core.inner.builtin_skill_flags(ctx, false);
        (
            core.inner
                .session_skills_async(Path::new(&cwd), flags)
                .await
                .map_err(to_rpc)?,
            HashSet::new(),
        )
    };
    moc_shared::task::spawn_blocking(move || {
        let skills = index
            .list()
            .map(|skill| SkillInfo {
                name: skill.name.clone(),
                description: skill.description.clone(),
                compression: index.hints.get(&skill.name).map(|summary| {
                    let original = uncached_description(skill, index.description_max_chars);
                    SkillCompression {
                        summary: summary.clone(),
                        tokens_before: estimate_tokens(&original),
                        tokens_after: estimate_tokens(summary),
                    }
                }),
                source: skill.source.clone(),
                path: skill.skill_file().to_string_lossy().into_owned(),
                model_invocable: skill.model_invocable,
                loaded: crate::skills::builtin::swarm_skill(skill) || loaded.contains(&skill.name),
            })
            .collect();
        SkillsListResult { skills }
    })
    .await
    .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))
}

fn loaded_names(messages: &[Message], children: &[TranscriptChildCall]) -> HashSet<String> {
    let calls: HashMap<_, _> = messages
        .iter()
        .flat_map(Message::tool_calls)
        .map(|call| (call.id.as_str(), call))
        .collect();
    let results: HashSet<_> = messages
        .iter()
        .flat_map(Message::tool_results)
        .map(|result| result.tool_call_id.as_str())
        .collect();
    let mut loaded = HashSet::new();
    let mut add_call = |name: &str, arguments: &str| {
        if name == "skill"
            && let Ok(args) = serde_json::from_str::<serde_json::Value>(arguments)
            && let Some(name) = args.get("name").and_then(|value| value.as_str())
        {
            loaded.insert(name.to_owned());
        }
    };
    for result in messages.iter().flat_map(Message::tool_results) {
        if !result.is_error
            && let Some(call) = calls.get(result.tool_call_id.as_str())
        {
            add_call(&call.name, &call.arguments);
        }
    }
    for child in children {
        if child.status == ToolStatus::Completed
            && results.contains(child.parent_tool_call_id.as_str())
        {
            add_call(&child.name, &child.arguments);
        }
    }
    // /skill 的用户正文由 core 注入；普通用户引用、助手示例及文件读取不算加载。
    for message in messages.iter().filter(|message| message.role == Role::User) {
        for part in &message.content {
            if let ContentPart::Text(text) = part
                && let Some(rest) =
                    text.strip_prefix("<system-reminder>The user injected this via /skill:")
                && let Some((name, _)) = rest.split_once("; follow it now.</system-reminder>")
            {
                loaded.insert(name.to_owned());
            }
        }
    }
    loaded
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_llm::ToolCall;

    #[test]
    fn loaded_skills_follow_successful_calls_in_current_context() {
        let calls = Message {
            role: Role::Assistant,
            content: vec![
                ContentPart::ToolCall(ToolCall::new("ok", "skill", r#"{"name":"demo"}"#)),
                ContentPart::ToolCall(ToolCall::new("err", "skill", r#"{"name":"failed"}"#)),
                ContentPart::ToolCall(ToolCall::new("ptc", "execute", "{}")),
            ]
            .into(),
        };
        let messages = [
            calls,
            Message::tool_result("ok", "正文", false),
            Message::tool_result("err", "失败", true),
            Message::tool_result("ptc", "执行完成", false),
            Message::user_text(
                "<system-reminder>The user injected this via /skill:manual; follow it now.</system-reminder>\n正文",
            ),
            Message::user_text("<skill_content name=\"quoted\">仅示例</skill_content>"),
        ];
        let children = [TranscriptChildCall {
            id: "child".into(),
            parent_tool_call_id: "ptc".into(),
            name: "skill".into(),
            arguments: r#"{"name":"nested"}"#.into(),
            result: "正文".into(),
            status: ToolStatus::Completed,
            duration_ms: None,
            diff: None,
            display: None,
        }];
        assert_eq!(
            loaded_names(&messages, &children),
            HashSet::from(["demo".into(), "manual".into(), "nested".into()])
        );
        // 父调用移出当前上下文后，持久化子调用不能继续标为已加载。
        assert!(loaded_names(&[], &children).is_empty());
    }
}
