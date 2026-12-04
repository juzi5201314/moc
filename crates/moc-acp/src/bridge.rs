//! moc → ACP 方向的胶合：会话更新转发，以及 Core 统一交互到 ACP 客户端的桥接。

use std::collections::BTreeMap;
use std::sync::Arc;

use agent_client_protocol::schema::v1::{
    CreateElicitationRequest, ElicitationAcceptAction, ElicitationAction, ElicitationContentValue,
    ElicitationFormMode, ElicitationMode, ElicitationPropertySchema, ElicitationSchema,
    ElicitationSessionScope, EnumOption, MultiSelectPropertySchema,
    PermissionOption as AcpPermissionOption, PermissionOptionKind as AcpPermissionKind,
    RequestPermissionOutcome, RequestPermissionRequest, StringPropertySchema, ToolCallUpdate,
    ToolCallUpdateFields,
};
use moc_protocol::ClientBuilder;
use moc_protocol::methods::{
    AskAnswer, AskParams, AskQuestion, AskResult, ClientCapabilities, ClientInfo,
    InteractionAnswer, InteractionPayload, InteractionResolution, PendingInteraction,
    PermissionOptionKind as MocPermissionKind, PermissionRequestParams, PermissionResult,
    SessionInteractionReply, SessionInteractionReplyParams, SessionUpdate as MocUpdate,
    SessionUpdateMethod, SessionUpdateParams,
};

use crate::backend::Backend;
use crate::{Bridge, translate};

impl<B: Backend> Bridge<B> {
    /// 进程内 core 客户端：注册 2.0 会话更新通知处理器。
    ///
    /// 初始能力保守声明 `ask_requests: false`，待 ACP `initialize` 协商完成后通过
    /// `client/update_capabilities` 同步客户端真实的 form elicitation 能力。
    pub(crate) fn moc_client_builder(self: &Arc<Self>) -> ClientBuilder {
        let update_bridge = self.clone();
        ClientBuilder::new(ClientInfo {
            name: "moc-acp".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            frontend: "acp".into(),
        })
        .capabilities(ClientCapabilities {
            permission_requests: true,
            ask_requests: false,
        })
        .on_notification::<SessionUpdateMethod, _, _>(move |params, _ctx| {
            update_bridge.forward_update(params);
            std::future::ready(())
        })
    }

    /// `session/update` 通知 → 0..n 条 ACP `session/update` 通知或交互桥接。
    ///
    /// 同步处理：更新只排队进 ACP 的出站通道，交互请求交给独立任务，不占住 moc 侧 dispatch。
    fn forward_update(self: &Arc<Self>, params: SessionUpdateParams) {
        match params.update {
            MocUpdate::InteractionRequested { interaction } => {
                self.handle_interaction_requested(*interaction);
                return;
            }
            MocUpdate::InteractionResolved { interaction_id, .. } => {
                self.take_interaction_cancel(&interaction_id);
                return;
            }
            _ => {}
        }
        let updates = self.translate_update(&params.session_id, &params.update);
        self.emit(&params.session_id, updates);
    }

    /// 把 Core 托管的待决交互桥接到 ACP 客户端，并经 `session/interaction_reply` 提交结构化结算。
    fn handle_interaction_requested(self: &Arc<Self>, interaction: PendingInteraction) {
        let Some(moc) = self.moc() else { return };
        let bridge = Arc::clone(self);
        let interaction_id = interaction.interaction_id.clone();
        let session_id = interaction.session_id.clone();
        let operation_id = interaction.operation_id.clone();
        let cancel_rx = self.register_interaction_cancel(interaction_id.clone());
        tokio::spawn(async move {
            let resolution = match interaction.payload {
                InteractionPayload::Permission { params } => {
                    bridge.resolve_permission(params, cancel_rx).await
                }
                InteractionPayload::Ask { params } => bridge.resolve_ask(params, cancel_rx).await,
                InteractionPayload::WorkflowApproval { .. } => {
                    Some(InteractionResolution::Unavailable {
                        reason: Some("ACP client does not support workflow approvals".into()),
                    })
                }
            };
            bridge.finish_interaction(&interaction_id);
            let Some(resolution) = resolution else {
                // Core 已通过 InteractionResolved 提前结算或取消，不再回发冗余回复。
                return;
            };
            let _ = moc
                .call::<SessionInteractionReply>(SessionInteractionReplyParams {
                    session_id,
                    operation_id: Some(operation_id),
                    interaction_id,
                    resolution,
                })
                .await;
        });
    }

    /// Core 权限交互 → ACP `session/request_permission`；收到取消信号时返回 `None`。
    async fn resolve_permission(
        &self,
        params: PermissionRequestParams,
        mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
    ) -> Option<InteractionResolution> {
        let Some(cx) = self.acp() else {
            return Some(InteractionResolution::Unavailable {
                reason: Some("ACP connection is not attached".into()),
            });
        };
        let mut content = Vec::new();
        if let Some(body) = &params.body {
            content.push(agent_client_protocol::schema::v1::ToolCallContent::Content(
                agent_client_protocol::schema::v1::Content::new(
                    agent_client_protocol::schema::v1::ContentBlock::Text(
                        agent_client_protocol::schema::v1::TextContent::new(body.clone()),
                    ),
                ),
            ));
        }
        if let Some(diff) = &params.diff {
            content.extend(translate::diff_content(diff));
        }
        let tool_call = ToolCallUpdate::new(
            params.tool_call_id.clone(),
            ToolCallUpdateFields::new()
                .title(params.title.clone())
                .content(content),
        );
        let options = params
            .options
            .iter()
            .map(|o| {
                AcpPermissionOption::new(
                    o.id.clone(),
                    o.label.clone(),
                    match o.kind {
                        MocPermissionKind::AllowOnce => AcpPermissionKind::AllowOnce,
                        MocPermissionKind::AllowSession => AcpPermissionKind::AllowAlways,
                        MocPermissionKind::RejectOnce => AcpPermissionKind::RejectOnce,
                    },
                )
            })
            .collect();
        let request = RequestPermissionRequest::new(params.session_id.clone(), tool_call, options);
        let response = tokio::select! {
            biased;
            _ = &mut cancel_rx => return None,
            response = cx.send_request(request).block_task() => response,
        };
        let resolution = match response {
            Ok(response) => match response.outcome {
                RequestPermissionOutcome::Selected(selected) => InteractionResolution::Answered {
                    answer: InteractionAnswer::Permission {
                        result: PermissionResult {
                            option_id: selected.option_id.0.to_string(),
                        },
                    },
                },
                _ => InteractionResolution::Cancelled,
            },
            Err(error) => InteractionResolution::Unavailable {
                reason: Some(error.message),
            },
        };
        Some(resolution)
    }

    /// Core ask 交互 → ACP `elicit`；客户端不支持 form elicitation 时明确回 `Unavailable`。
    async fn resolve_ask(
        &self,
        params: AskParams,
        mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
    ) -> Option<InteractionResolution> {
        let form_supported = self
            .client_caps()
            .elicitation
            .and_then(|e| e.form)
            .is_some();
        if !form_supported {
            return Some(InteractionResolution::Unavailable {
                reason: Some("ACP client does not support form elicitation".into()),
            });
        }
        let Some(cx) = self.acp() else {
            return Some(InteractionResolution::Unavailable {
                reason: Some("ACP connection is not attached".into()),
            });
        };
        let (message, schema) = ask_elicitation(&params.questions);
        let request = CreateElicitationRequest::new(
            ElicitationMode::Form(ElicitationFormMode::new(
                ElicitationSessionScope::new(params.session_id.clone()),
                schema,
            )),
            message,
        );
        let response = tokio::select! {
            biased;
            _ = &mut cancel_rx => return None,
            response = cx.send_request(request).block_task() => response,
        };
        let resolution = match response {
            Ok(response) => match response.action {
                ElicitationAction::Accept(ElicitationAcceptAction { content, .. }) => {
                    InteractionResolution::Answered {
                        answer: InteractionAnswer::Ask {
                            result: ask_result(&params.questions, content.as_ref()),
                        },
                    }
                }
                _ => InteractionResolution::Dismissed,
            },
            Err(error) => InteractionResolution::Unavailable {
                reason: Some(error.message),
            },
        };
        Some(resolution)
    }
}

/// moc ask 问题集 → ACP form elicitation（单问题消息=问题正文，多问题拼接）。
fn ask_elicitation(questions: &[AskQuestion]) -> (String, ElicitationSchema) {
    let message = if questions.len() == 1 {
        questions[0].question.clone()
    } else {
        questions
            .iter()
            .map(|q| q.question.clone())
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let mut schema = ElicitationSchema::new();
    for q in questions {
        let property = if q.multi {
            let p = if q.options.iter().any(|o| o.description.is_some()) {
                MultiSelectPropertySchema::titled(
                    q.options
                        .iter()
                        .map(|o| {
                            let option = EnumOption::new(o.label.clone(), o.label.clone());
                            match &o.description {
                                Some(d) => option.description(d.clone()),
                                None => option,
                            }
                        })
                        .collect(),
                )
            } else {
                MultiSelectPropertySchema::new(q.options.iter().map(|o| o.label.clone()).collect())
            };
            let recommended: Vec<String> = q
                .recommended
                .iter()
                .filter_map(|i| q.options.get(*i as usize))
                .map(|o| o.label.clone())
                .collect();
            let p = p.title(q.question.clone());
            let p = if recommended.is_empty() {
                p
            } else {
                p.default_value(recommended)
            };
            ElicitationPropertySchema::Array(p)
        } else {
            let p = StringPropertySchema::new().title(q.question.clone());
            if q.options.is_empty() {
                ElicitationPropertySchema::String(p)
            } else {
                let p = p.one_of(
                    q.options
                        .iter()
                        .map(|o| {
                            let option = EnumOption::new(o.label.clone(), o.label.clone());
                            match &o.description {
                                Some(d) => option.description(d.clone()),
                                None => option,
                            }
                        })
                        .collect::<Vec<_>>(),
                );
                let p = match q
                    .recommended
                    .first()
                    .and_then(|i| q.options.get(*i as usize))
                {
                    Some(o) => p.default_value(o.label.clone()),
                    None => p,
                };
                ElicitationPropertySchema::String(p)
            }
        };
        schema = schema.property(q.id.clone(), property, true);
    }
    (message, schema)
}

/// elicitation 表单内容 → `AskResult`：单选且值是选项之一 → `selected`；其余进 `custom`。
fn ask_result(
    questions: &[AskQuestion],
    content: Option<&BTreeMap<String, ElicitationContentValue>>,
) -> AskResult {
    AskResult {
        answers: questions
            .iter()
            .map(|q| {
                let value = content.and_then(|c| c.get(&q.id));
                let labels: Vec<&str> = q.options.iter().map(|o| o.label.as_str()).collect();
                match value {
                    Some(ElicitationContentValue::StringArray(selected)) => AskAnswer {
                        id: q.id.clone(),
                        selected: selected.clone(),
                        custom: None,
                        attachments: Vec::new(),
                    },
                    Some(ElicitationContentValue::String(value))
                        if labels.contains(&value.as_str()) =>
                    {
                        AskAnswer {
                            id: q.id.clone(),
                            selected: vec![value.clone()],
                            custom: None,
                            attachments: Vec::new(),
                        }
                    }
                    Some(value) => AskAnswer {
                        id: q.id.clone(),
                        selected: Vec::new(),
                        custom: Some(match value {
                            ElicitationContentValue::String(s) => s.clone(),
                            ElicitationContentValue::Integer(i) => i.to_string(),
                            ElicitationContentValue::Number(n) => n.to_string(),
                            ElicitationContentValue::Boolean(b) => b.to_string(),
                            ElicitationContentValue::StringArray(v) => v.join(", "),
                            _ => String::new(),
                        }),
                        attachments: Vec::new(),
                    },
                    None => AskAnswer {
                        id: q.id.clone(),
                        selected: Vec::new(),
                        custom: None,
                        attachments: Vec::new(),
                    },
                }
            })
            .collect(),
    }
}
