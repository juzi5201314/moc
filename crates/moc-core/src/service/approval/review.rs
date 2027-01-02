//! 每次推理都使用空白上游会话。复核只接收直接输入和宿主确认的事实。
use super::{
    evidence::{Material, secret, sensitive},
    policy::POLICY,
    *,
};
use crate::service::prompt::request::{CacheAnchors, build_request};
use moc_llm::{FinishReason, Message, Role};
use moc_protocol::methods::PermissionOptionKind;
use serde_json::{Value, json};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Inspect {
    inspect: Vec<String>,
}

/// 只向模型提供宿主生成的原始会话范围，不接受模型指定的选项 ID、前缀或父目录。
fn session_scope(scope: &Scope<'_>, params: &PermissionRequestParams) -> Option<&'static str> {
    let grant = match scope {
        Scope::Paths(..) => "paths",
        Scope::Directories(_) => "directories",
        Scope::Elevate(SessionPermission::Workspace) => "exact_command",
        Scope::Elevate(_) | Scope::Dangerous | Scope::Rerun(_) => return None,
    };
    let offered = params.options.iter().any(|option| {
        option.kind == PermissionOptionKind::AllowSession
            && option.id == "allow_session"
            && option
                .scopes
                .first()
                .is_some_and(|s| s.id == "allow_session" && s.persist.is_none())
    });
    (offered && !params.dangerous).then_some(grant)
}

impl Review {
    async fn send(
        &self,
        ctx: &ToolCtx,
        model: &crate::ResolvedModel,
        input: &Value,
        usage: &mut ApprovalSummary,
    ) -> Result<String, Verdict> {
        let text = input.to_string();
        let enc = moc_tok::Encoding::for_model(&model.model_id);
        if text.len() > 65536
            || enc.count(&text) > 8192
            || enc.count(&text) + enc.count(POLICY) + 1152 > model.context_window
        {
            return Err(Verdict::Fallback("capacity"));
        }
        let key = format!(
            "approval-v1:{}:{}",
            model.selector,
            self.entry.as_deref().unwrap_or(&self.root)
        );
        let messages = vec![Message::system(POLICY.to_owned()), Message::user_text(text)];
        let mut req = build_request(
            model,
            &self.config,
            messages,
            Vec::new(),
            &key,
            CacheAnchors {
                trailing_reminders: 1,
                ..Default::default()
            },
        );
        req.parallel_tool_calls = None;
        req.max_output_tokens = Some(1024);
        let llm = &model.llm;
        let turn = moc_llm::ResponsesTurn::default();
        let mut permit = ctx
            .core
            .provider_permit(model, &ctx.cancel)
            .await
            .map_err(|_| Verdict::Fallback("provider"))?;
        if !self.valid(ctx) {
            return Err(Verdict::Invalid);
        }
        let response = async {
            let prepared = ctx.core.client.prepare_stream(llm, &req).await?;
            ctx.core
                .client
                .stream_once_in_turn(llm, &req, &prepared, &turn)
                .await?
                .finish()
                .await
        }
        .await
        .map_err(|err| {
            permit.report_llm_error(&err, &llm.retry);
            Verdict::Fallback("provider")
        })?;
        permit.report_success();
        usage.input_tokens += response.usage.input_tokens;
        usage.output_tokens += response.usage.output_tokens;
        if !matches!(
            response.finish_reason,
            FinishReason::Stop | FinishReason::StopSequence
        ) {
            return Err(Verdict::Fallback("invalid_response"));
        }
        Ok(response.message.text())
    }

    async fn context(&self, ctx: &ToolCtx, m: &mut Material) -> Vec<Value> {
        let Ok(record) = ctx.sessions.get(&self.root).await else {
            return vec![];
        };
        let (entries, plan) = {
            let state = record.state.lock().await;
            (
                state.entries.clone(),
                state.executing_plan().map(|(p, _)| p.markdown.clone()),
            )
        };
        if let Some(text) = plan
            && !secret(&text)
            && !sensitive(&text)
        {
            m.evidence.insert("plan".into(),json!({"source":"approved_plan_not_authority","excerpt":text.chars().take(1400).collect::<String>(),"truncated":text.chars().count()>1400}));
        }
        let mut history = Vec::new();
        let action = m.action.to_string();
        let mut results = Vec::new();
        let (mut tools, mut assistants) = (0, 0);
        for e in entries.iter().rev().take(24) {
            if self.entry.as_deref() == Some(e.id()) {
                break;
            }
            let Some(row) = e.message_entry() else {
                continue;
            };
            if let Some(tool) = &row.tool {
                // 只抽取与当前动作关联的调用和有限错误信号，避免重放文件正文、脚本或历史裁决。
                if tool.approval.is_none() {
                    let signal = row.message.tool_results().next().and_then(|r| {
                        [
                            "Permission denied",
                            "Read-only file system",
                            "Operation not permitted",
                            "No such file or directory",
                        ]
                        .into_iter()
                        .find(|s| r.content.contains(s))
                    });
                    results.push((tool.tool_call_id.clone(), tool.status, signal));
                }
            } else if row.message.role == Role::Assistant {
                for call in row.message.tool_calls() {
                    if tools >= 3
                        || !matches!(
                            call.name.as_str(),
                            "bash" | "write" | "edit" | "read" | "grep" | "find"
                        )
                    {
                        continue;
                    }
                    let Some((_, status, signal)) =
                        results.iter().find(|(id, _, _)| *id == call.id)
                    else {
                        continue;
                    };
                    let Ok(args) = serde_json::from_str::<Value>(&call.arguments) else {
                        continue;
                    };
                    let Some(target) = args["path"].as_str().or_else(|| args["command"].as_str())
                    else {
                        continue;
                    };
                    if target.len() > 500
                        || secret(target)
                        || sensitive(target)
                        || !action.contains(target)
                    {
                        continue;
                    }
                    history.push(json!({"source":"prior_tool_not_authority","tool":call.name,"target":target,"status":status,"observed_error":signal}));
                    tools += 1;
                }
                if assistants >= 2 {
                    continue;
                }
                let text = row.message.text();
                if !text.is_empty() && !secret(&text) && !sensitive(&text) {
                    history.push(json!({"source":"assistant_not_authority","excerpt":text.chars().take(500).collect::<String>(),"truncated":text.chars().count()>500}));
                    assistants += 1;
                }
            }
        }
        history.reverse();
        history
    }

    pub(super) async fn evaluate(
        &self,
        ctx: &ToolCtx,
        params: &PermissionRequestParams,
        scope: Scope<'_>,
        usage: &mut ApprovalSummary,
    ) -> Verdict {
        self.try_evaluate(ctx, params, scope, usage)
            .await
            .unwrap_or_else(|v| v)
    }
    async fn try_evaluate(
        &self,
        ctx: &ToolCtx,
        params: &PermissionRequestParams,
        scope: Scope<'_>,
        usage: &mut ApprovalSummary,
    ) -> Result<Verdict, Verdict> {
        use Verdict::*;
        let mut model = self
            .config
            .resolve_model(&self.config.roles.approval)
            .map_err(|_| Fallback("configuration"))?;
        model.llm.extra_body.clear();
        let enc = moc_tok::Encoding::for_model(&model.model_id);
        let user = self
            .user
            .as_deref()
            .filter(|u| !secret(u))
            .ok_or(Fallback("missing_input"))?;
        let mut binding = Binding {
            changed: self.changed.clone(),
            scripts: vec![],
            targets: vec![],
        };
        let offered = session_scope(&scope, params);
        let material = Material::build(ctx, scope, &params.tool_name, &mut binding);
        let ticket = ctx.launch_policy().ok_or(Invalid)?;
        let (first_review, mutable_script) = {
            let mut reviews = ticket.reviews.lock();
            reviews.push(binding);
            (
                reviews.len() == 1,
                reviews.iter().any(|b| !b.scripts.is_empty()),
            )
        };
        let mut m = material.ok_or(Fallback("insufficient"))?;
        // 启动前能检查改写，却无法约束进程启动后的路径重读。脚本内容不能成为自动放行的唯一依据。
        let verify = m.full || m.credentials || mutable_script;
        let history = self.context(ctx, &mut m).await;
        let human = !self.unattended && !m.credentials;
        // 同一调用已触发危险命令确认时，后续的目录或提权申请也只允许单次批准。
        let session = offered.filter(|_| first_review && !verify && !m.opaque);
        let mut facts = json!({
            "direct_user": user,
            "actual_action": m.action,
            "human_available": human,
            "session_scope": session,
        });
        let mut input = facts.clone();
        input["available"] = json!(m.evidence.keys().collect::<Vec<_>>());
        input["untrusted_context"] = json!(history);
        if let Some(j) = ctx.op.approval.args["justification"]
            .as_str()
            .filter(|s| !secret(s))
        {
            input["untrusted_justification"] = json!(j.chars().take(512).collect::<String>());
        }
        if enc.count(&input.to_string()) > 7000 {
            input["untrusted_context"] = Value::Null;
        }
        let mut answer = self.send(ctx, &model, &input, usage).await?;
        let mut used = vec![];
        if let Ok(Inspect { inspect }) = serde_json::from_str(&answer) {
            if inspect.is_empty() || inspect.len() > 3 {
                return Err(Fallback("invalid_response"));
            }
            let mut evidence = serde_json::Map::new();
            for id in inspect {
                let object = m.evidence.remove(&id).ok_or(Fallback("invalid_response"))?;
                evidence.insert(id.clone(), object);
                used.push(id);
            }
            input["available"] = json!([]);
            input["inspected_untrusted"] = Value::Object(evidence);
            answer = self.send(ctx, &model, &input, usage).await?;
        }
        let first = verdict(&answer, human, session.is_some(), &used);
        if !matches!(first, Allow | AllowSession | Verify) {
            return Ok(first);
        }
        if m.opaque || (mutable_script && used.iter().any(|id| id.starts_with("script"))) {
            return Ok(Fallback("insufficient"));
        }
        if first == Verify || verify {
            facts["session_scope"] = Value::Null;
            let second = self.send(ctx, &model, &facts, usage).await?;
            return Ok(match verdict(&second, human, false, &[]) {
                Verify => Allow,
                other => other,
            });
        }
        Ok(first)
    }
}
