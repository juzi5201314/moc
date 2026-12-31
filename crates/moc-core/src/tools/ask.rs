//! ask 工具：向前端发反向请求，向用户提问。

use std::path::Path;
use std::sync::Arc;

use crate::service::CoreInner;
use crate::service::interactions::InteractionOutcome;
use crate::service::operation::OperationContext;
use futures_util::future::BoxFuture;
use moc_llm::{ContentPart, ImageSource, ToolDef};
use moc_protocol::methods::InteractionAnswer;
use moc_protocol::{AskOption, AskParams, AskQuestion, AskResult, InputPart};
use serde::Deserialize;
use serde_json::Value;

use crate::session::state::SessionState;

use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, ToolOutput, schema};

mod record;
pub(crate) use record::unavailable;

/// `run_ask` 投影 `@` 路径与多模态附件所需的会话上下文。
pub(crate) struct AskRunContext<'a> {
    pub cwd: &'a Path,
    pub anchors: &'a crate::hashline::AnchorStore,
    pub config: &'a crate::ResolvedConfig,
    pub sandbox_grants: &'a parking_lot::RwLock<crate::sandbox::SandboxGrants>,
    pub accepts_image: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskArgs {
    questions: Vec<QuestionInput>,
    #[serde(default)]
    resolved_decisions: Vec<crate::grill::ResolvedDecisionInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuestionInput {
    id: String,
    question: String,
    header: Option<String>,
    multi: Option<bool>,
    #[serde(default)]
    recommended: Vec<u32>,
    options: Vec<OptionInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionInput {
    label: String,
    description: Option<String>,
    preview: Option<String>,
    tag: Option<String>,
}

pub struct AskTool;

impl Tool for AskTool {
    fn name(&self) -> &'static str {
        "ask"
    }
    fn description(&self) -> &'static str {
        "Ask the user decision questions when the answer changes the implementation; mark preferred choices via recommended and use preview for single-select visual options."
    }
    fn tier(&self) -> Tier {
        Tier::Read
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "ask",
            schema(
                serde_json::json!({
                    "questions":{"type":"array","minItems":1,"items":{
                        "type":"object",
                        "properties":{
                            "id":{"type":"string"},
                            "question":{"type":"string"},
                            "header":{"type":"string","description":"Short 1-2 word topic tag (e.g. 'Storage', 'Auth'); required in Plan/Grill interviews."},
                            "multi":{"type":"boolean"},
                            "recommended":{"type":"array","items":{"type":"integer","minimum":0},"uniqueItems":true,"description":"0-based preferred option indexes (at most one for single-select; multiple indexes allowed when multi=true)."},
                            "options":{"type":"array","minItems":2,"items":{
                                "type":"object","properties":{
                                    "label":{"type":"string","description":"1-5 words"},
                                    "description":{"type":"string","description":"What this option means"},
                                    "preview":{"type":"string","description":"Supported only for single-select questions: Markdown monospace preview beside focused option (ASCII layout/code/config; wrap alignment-sensitive ASCII art in ```)."},
                                    "tag":{"type":"string","description":"Optional 1-2 word short label for decision breadcrumbs when label is longer (e.g. 'SQLite', 'JWT')."}
                                },"required":["label"],"additionalProperties":false
                            }}
                        },"required":["id","question","options"],"additionalProperties":false
                    }},
                    "resolved_decisions":{"type":"array","description":"Optional 1-2 word condensed labels for prior custom freeform answers in this interview, keyed by previous question id.","items":{
                        "type":"object",
                        "properties":{
                            "id":{"type":"string"},
                            "value":{"type":"string","description":"1-2 word short label"}
                        },
                        "required":["id","value"],
                        "additionalProperties":false
                    }}
                }),
                &["questions"],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let run_ctx = AskRunContext {
                cwd: &ctx.cwd,
                anchors: &ctx.anchors,
                config: &ctx.config,
                sandbox_grants: &ctx.sandbox_grants,
                accepts_image: ctx.accepts_image,
            };
            run_ask(
                &ctx.core,
                &ctx.state,
                &ctx.op,
                &ctx.prompt_id,
                args,
                false,
                &run_ctx,
            )
            .await
        })
    }
}

pub(crate) async fn confirm_roster(ctx: &ToolCtx, description: &str) -> Result<(), ToolError> {
    confirm_choice(ctx, "plan_roster", description).await
}

pub(crate) async fn confirm_choice(
    ctx: &ToolCtx,
    id: &str,
    description: &str,
) -> Result<(), ToolError> {
    let (questions, _) = normalize_ask_args(
        serde_json::json!({"questions":[{"id":id,"question":description,"options":[{"label":"批准"},{"label":"退回"}]}]}),
    )?;
    let params = AskParams {
        session_id: ctx.session_id.clone(),
        prompt_id: ctx.prompt_id.clone(),
        request_id: crate::ids::entry_id(),
        questions: questions.clone(),
    };
    let (result, _) = record::settle(
        &questions,
        ctx.core.request_ask_interaction(&ctx.op, params).await,
    )?;
    if result
        .answers
        .iter()
        .any(|a| a.id == id && a.selected == ["批准"])
    {
        Ok(())
    } else {
        Err(ToolError::new("E_MODE", "Request was not approved"))
    }
}
/// ask 执行体：规范化 → 自主程度检查 → Core 交互协调器 → 格式化答案。
/// `session/reask` 重放历史调用时复用同一入口；`prompt_id` 只是给前端
/// 标记请求归属的展示字段，重放时传独立的 reask 标记。`force` 跳过
/// Don't Ask 自动代答——用户主动点的「重新作答」就是要亲手回答。
pub(crate) async fn run_ask(
    core: &CoreInner,
    state: &Arc<tokio::sync::Mutex<SessionState>>,
    op: &OperationContext,
    prompt_id: &str,
    args: Value,
    force: bool,
    run_ctx: &AskRunContext<'_>,
) -> Result<ToolOutcome, ToolError> {
    let (questions, resolved_decisions) = normalize_ask_args(args)?;
    if !resolved_decisions.is_empty() {
        apply_and_emit_resolved_decisions(core, state, &op.session_id, &resolved_decisions).await;
    }
    // Don't Ask 及以上：常规模式下不打扰用户（有推荐项选推荐项，否则交回模型）；
    // 但当 Grill 访谈激活时用户明确要求逐枝对齐，绕过自动代答。
    let (autonomy, grill) = {
        let guard = state.lock().await;
        (guard.session.autonomy, guard.grill)
    };
    if !force && grill.is_off() && autonomy >= moc_protocol::SessionAutonomy::DontAsk {
        return Ok(record::automatic(&questions));
    }
    let caps = core
        .effective_session_capabilities(&op.session_id, &op.capabilities)
        .await;
    if !caps.ask_requests {
        return Err(record::unavailable_error(
            ToolError::new(
                "E_ASK_UNAVAILABLE",
                "The frontend does not support ask interactions.",
            ),
            &questions,
        ));
    }
    let params = AskParams {
        session_id: op.session_id.clone(),
        prompt_id: prompt_id.to_owned(),
        request_id: crate::ids::entry_id(),
        questions: questions.clone(),
    };
    // 不设超时：用户不作答就一直等，问题在 Core 交互投影中持久挂起直到任意控制端回答、
    // 跳过、取消或 Core 关闭；单个前端断连不会终止等待。
    let (result, evidence) =
        record::settle(&questions, core.request_ask_interaction(op, params).await)?;
    let extracted = crate::grill::extract_decisions(&questions, &result);
    if !extracted.is_empty() {
        let updated = {
            let guard = state.lock().await;
            if guard.plan_active {
                let mut next = guard.grill_decisions.clone();
                crate::grill::merge_decisions(&mut next, extracted).then_some(next)
            } else {
                None
            }
        };
        if let Some(decisions) = updated {
            if let Err(error) = core
                .sessions
                .set_grill_decisions(&op.session_id, decisions.clone())
                .await
            {
                tracing::warn!(session_id = %op.session_id, %error, "写入 grill 决策面包屑失败");
            } else {
                crate::service::mode::emit_grill_decisions(core, &op.session_id, decisions);
            }
        }
    }
    let mut outcome = format_ask_answers(&questions, &result, run_ctx).await;
    if !outcome.is_error {
        outcome.evidence = Some(evidence);
    }
    if !outcome.images.is_empty() {
        let images = std::mem::take(&mut outcome.images);
        let results = core
            .client
            .validate_images(images.clone())
            .await
            .map_err(|error| ToolError::new("E_INTERNAL", error.to_string()))?;
        let mut kept = Vec::with_capacity(images.len());
        let mut invalid = Vec::new();
        for (idx, (image, res)) in images.into_iter().zip(results).enumerate() {
            match res {
                Ok(()) => kept.push(image),
                Err(err) => invalid.push(format!("Image #{}: {err}", idx + 1)),
            }
        }
        outcome.images = kept;
        if !invalid.is_empty()
            && let ToolOutput::Text(ref mut text) = outcome.content
        {
            text.push_str("\n\nInvalid image attachments skipped:\n");
            for msg in invalid {
                text.push_str("- ");
                text.push_str(&msg);
                text.push('\n');
            }
        }
    }
    Ok(outcome)
}

/// 组装最终返回给模型的答案文本与附带图片：
/// 纯选项 / 普通文本保持紧凑原格式；携带附件或 `@path` 引用时复用 `project_input`
/// 投影文件内容、按路径文件读授权与图片列表，附属上下文单独置尾，避免污染问答摘要行。
async fn format_ask_answers(
    questions: &[AskQuestion],
    result: &AskResult,
    run_ctx: &AskRunContext<'_>,
) -> ToolOutcome {
    if result.answers.is_empty() {
        return ToolOutcome::success("The user did not answer.");
    }
    let mut answers = Vec::with_capacity(questions.len());
    let mut all_images: Vec<ImageSource> = Vec::new();
    let mut attached_sections: Vec<String> = Vec::new();

    for question in questions {
        let Some(answer) = result
            .answers
            .iter()
            .find(|answer| answer.id == question.id)
        else {
            answers.push("The user did not answer.".into());
            continue;
        };
        let selected = answer.selected.join(", ");
        let custom = answer
            .custom
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());

        // 快路径：无多模态附件且正文不含 `@` 引用时保持逐字节原格式。
        if answer.attachments.is_empty() && !custom.is_some_and(|text| text.contains('@')) {
            answers.push(combine_answer(&selected, custom));
            continue;
        }

        let mut parts =
            Vec::with_capacity(answer.attachments.len() + usize::from(custom.is_some()));
        if let Some(text) = custom {
            parts.push(InputPart::Text {
                text: text.to_owned(),
            });
        }
        parts.extend(answer.attachments.iter().cloned());

        match crate::service::prompt::request::project_input(
            0,
            parts,
            crate::ModelCapabilities {
                image: run_ctx.accepts_image,
                ..Default::default()
            },
            run_ctx.cwd,
            run_ctx.anchors,
            run_ctx.config,
        )
        .await
        {
            Ok(message) => {
                crate::service::prompt::request::grant_referenced_files(
                    &message,
                    run_ctx.sandbox_grants,
                );
                let mut plain_parts = Vec::new();
                let mut blocks = Vec::new();
                let mut file_refs = Vec::new();
                let mut image_indices = Vec::new();

                for part in message.content.iter() {
                    match part {
                        ContentPart::Image { source, .. } => {
                            all_images.push(source.clone());
                            image_indices.push(all_images.len());
                        }
                        ContentPart::Text(text) => {
                            if let Some(attachment) =
                                crate::resources::attach::parse_attachment(text)
                            {
                                if attachment.kind == "image" {
                                    continue;
                                }
                                if let Some(reference) = attachment.reference {
                                    file_refs.push(reference.to_owned());
                                }
                                blocks.push(text.clone());
                            } else {
                                plain_parts.push(text.as_str());
                            }
                        }
                        _ => {}
                    }
                }

                let mut note_parts = Vec::new();
                let plain = plain_parts.concat();
                let plain = plain.trim();
                if !plain.is_empty() {
                    note_parts.push(plain.to_owned());
                }
                if !image_indices.is_empty() {
                    let marker = if image_indices.len() == 1 {
                        format!("[Image #{}]", image_indices[0])
                    } else {
                        let list = image_indices
                            .iter()
                            .map(|idx| format!("#{idx}"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("[Images {list}]")
                    };
                    note_parts.push(marker);
                }
                if note_parts.is_empty() && !file_refs.is_empty() {
                    note_parts.push(file_refs.join(", "));
                }

                let note = note_parts.join(" ");
                answers.push(combine_answer(
                    &selected,
                    (!note.is_empty()).then_some(note.as_str()),
                ));

                // 多题场景下若本题图片全局序号相对本地 `#1..` 发生偏移，显式标注映射。
                if questions.len() > 1
                    && image_indices
                        .iter()
                        .enumerate()
                        .any(|(local, global)| *global != local + 1)
                {
                    let mapping = image_indices
                        .iter()
                        .enumerate()
                        .map(|(local, global)| {
                            format!("#{} -> tool result image #{global}", local + 1)
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    blocks.push(format!(
                        "[Image references for \"{}\": {mapping}]",
                        question.id
                    ));
                }

                if !blocks.is_empty() {
                    let joined = blocks.join("\n\n");
                    if questions.len() == 1 {
                        attached_sections.push(joined);
                    } else {
                        attached_sections.push(format!("[{}]\n{joined}", question.id));
                    }
                }
            }
            Err(error @ crate::CoreError::UnsupportedImageInput) => {
                return ToolError::new("E_IMAGE_UNSUPPORTED", error.to_string()).into_outcome();
            }
            Err(error) => {
                let note = match custom {
                    Some(text) => format!("{text} [Attachment error: {error}]"),
                    None => format!("[Attachment error: {error}]"),
                };
                answers.push(combine_answer(&selected, Some(note.as_str())));
            }
        }
    }

    let mut output = if answers.len() == 1 {
        answers[0].clone()
    } else {
        let mut output = String::from("User answers:\n");
        for (question, answer) in questions.iter().zip(answers) {
            output.push_str(&format!("{}: {}\n", question.id, answer));
        }
        output
    };
    if !attached_sections.is_empty() {
        let sep = if output.ends_with('\n') { "\n" } else { "\n\n" };
        output.push_str(sep);
        output.push_str("Attached context:\n");
        output.push_str(&attached_sections.join("\n\n"));
    }

    let mut outcome = ToolOutcome::success(output);
    outcome.images = all_images;
    outcome
}

pub(crate) fn combine_answer(selected: &str, note: Option<&str>) -> String {
    match (selected.is_empty(), note) {
        (_, Some(note)) if !note.is_empty() && selected.is_empty() => note.to_owned(),
        (_, Some(note)) if !note.is_empty() => format!("{selected} ({note})"),
        (false, _) => selected.to_owned(),
        _ => "The user did not answer.".into(),
    }
}

/// 规范化预览文本：没提供或只有空白都算没有预览，免得前端为空内容切到并排布局；
/// 首尾的空白和空行在这里去掉。
fn preview_text(preview: &Option<String>) -> Option<String> {
    preview
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// 反向请求的收场映射：用户取消（本地取消或前端回 `-32001`）按「未回答」
/// 成功收场——空答案在 `run` 里输出统一的未回答文本；其余错误才是前端故障。
pub(crate) fn ask_settled(outcome: InteractionOutcome) -> Result<AskResult, ToolError> {
    match outcome {
        InteractionOutcome::Answered(InteractionAnswer::Ask { result }) => Ok(result),
        InteractionOutcome::Dismissed | InteractionOutcome::Cancelled => Ok(AskResult {
            answers: Vec::new(),
        }),
        InteractionOutcome::Unavailable(reason) => Err(ToolError::new(
            "E_ASK_UNAVAILABLE",
            format!(
                "The frontend could not handle the ask request: {}",
                reason.as_deref().unwrap_or("unavailable")
            ),
        )),
        InteractionOutcome::Answered(_) => Err(ToolError::new(
            "E_ASK_UNAVAILABLE",
            "The frontend returned an unexpected interaction answer kind.",
        )),
    }
}

/// 将模型顺手回填的 1–2 词自定义答案短签落库并广播。
async fn apply_and_emit_resolved_decisions(
    core: &CoreInner,
    state: &Arc<tokio::sync::Mutex<SessionState>>,
    session_id: &str,
    resolved: &[crate::grill::ResolvedDecisionInput],
) {
    let updated = {
        let guard = state.lock().await;
        if guard.plan_active {
            let mut next = guard.grill_decisions.clone();
            crate::grill::apply_resolved_decisions(&mut next, resolved).then_some(next)
        } else {
            None
        }
    };
    if let Some(decisions) = updated {
        if let Err(error) = core
            .sessions
            .set_grill_decisions(session_id, decisions.clone())
            .await
        {
            tracing::warn!(session_id = %session_id, %error, "写入 grill 决策回填失败");
        } else {
            crate::service::mode::emit_grill_decisions(core, session_id, decisions);
        }
    }
}

/// 解析并校验 ask 参数：逐题检查必填项、保留标签、「预览只用于单选」与推荐
/// 下标的限制，再把选项转成协议结构。
fn normalize_ask_args(
    args: Value,
) -> Result<(Vec<AskQuestion>, Vec<crate::grill::ResolvedDecisionInput>), ToolError> {
    let args: AskArgs = serde_json::from_value(args)
        .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
    if args.questions.is_empty() {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "questions must not be empty",
        ));
    }
    let mut questions = Vec::with_capacity(args.questions.len());
    for input in args.questions {
        if input.id.trim().is_empty() || input.question.trim().is_empty() || input.options.len() < 2
        {
            return Err(ToolError::new(
                "E_BAD_PAYLOAD",
                "each question requires id, question, and at least two options",
            ));
        }
        if input
            .options
            .iter()
            .any(|option| option.label == "Other (type your own)")
        {
            return Err(ToolError::new(
                "E_BAD_PAYLOAD",
                "Other (type your own) is a reserved option label",
            ));
        }
        let multi = input.multi.unwrap_or(false);
        if multi
            && input
                .options
                .iter()
                .any(|option| preview_text(&option.preview).is_some())
        {
            return Err(ToolError::new(
                "E_BAD_PAYLOAD",
                "preview supports single-select questions only (multi=false); multi-select has no focused option for side-by-side preview",
            ));
        }
        if input
            .recommended
            .iter()
            .any(|&index| index as usize >= input.options.len())
        {
            return Err(ToolError::new(
                "E_BAD_PAYLOAD",
                "recommended must point to existing options",
            ));
        }
        // 推荐下标不得重复：重复项会让前端的默认选中出现重复标签。
        let mut seen = vec![false; input.options.len()];
        for &index in &input.recommended {
            let slot = &mut seen[index as usize];
            if *slot {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "recommended must not repeat an option index",
                ));
            }
            *slot = true;
        }
        if !multi && input.recommended.len() > 1 {
            return Err(ToolError::new(
                "E_BAD_PAYLOAD",
                "single-select questions accept at most one recommended index",
            ));
        }
        questions.push(AskQuestion {
            id: input.id,
            question: input.question,
            header: input.header,
            multi,
            recommended: input.recommended,
            options: input
                .options
                .into_iter()
                .map(|option| AskOption {
                    label: option.label,
                    description: option.description,
                    preview: preview_text(&option.preview),
                    tag: option
                        .tag
                        .as_deref()
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        .map(str::to_owned),
                })
                .collect(),
        });
    }
    Ok((questions, args.resolved_decisions))
}

#[cfg(test)]
fn normalize_questions(args: Value) -> Result<Vec<AskQuestion>, ToolError> {
    normalize_ask_args(args).map(|(questions, _)| questions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 用户取消或关闭按未回答收场，其余前端不可用错误才是故障。
    #[test]
    fn cancellation_settles_as_unanswered_and_other_errors_fail() {
        let cancelled = ask_settled(InteractionOutcome::Cancelled).expect("本地取消不算失败");
        assert!(cancelled.answers.is_empty());

        let dismissed =
            ask_settled(InteractionOutcome::Dismissed).expect("前端主动关闭同样按未回答收场");
        assert!(dismissed.answers.is_empty());

        let error = ask_settled(InteractionOutcome::Unavailable(Some(
            "client disconnected".into(),
        )))
        .expect_err("前端无法处理才是故障");
        assert_eq!(error.code, "E_ASK_UNAVAILABLE");

        use crate::session::entries::{AskSource, ToolEvidence};
        let questions = normalize_questions(json!({"questions":[{
            "id":"mode", "question":"怎么选？", "options":[{"label":"甲"},{"label":"乙"}]
        }]}))
        .unwrap();
        for (interaction, source) in [
            (InteractionOutcome::Cancelled, AskSource::Cancelled),
            (InteractionOutcome::Dismissed, AskSource::Skipped),
            (
                InteractionOutcome::Unavailable(None),
                AskSource::Unavailable,
            ),
        ] {
            let evidence = match record::settle(&questions, interaction) {
                Ok((_, evidence)) => evidence,
                Err(error) => error.into_outcome().evidence.unwrap(),
            };
            let ToolEvidence::Ask(records) = *evidence else {
                panic!()
            };
            assert_eq!(records[0].source, source);
            assert!(records[0].selected.is_empty() && records[0].custom.is_none());
        }
    }

    /// 单选问题的预览原样透传给前端，空白预览被剥成「无预览」。
    #[test]
    fn preview_survives_normalization_and_blank_is_dropped() {
        let questions = normalize_questions(json!({
            "questions": [{
                "id": "layout",
                "question": "选哪个布局？",
                "options": [
                    {"label": "上中下", "preview": "\n```\n+---+\n| A |\n+---+\n```\n"},
                    {"label": "左右", "preview": "   \n"}
                ]
            }]
        }))
        .expect("载荷可归一化");

        assert_eq!(questions.len(), 1);
        assert_eq!(
            questions[0].options[0].preview.as_deref(),
            Some("```\n+---+\n| A |\n+---+\n```")
        );
        assert_eq!(questions[0].options[1].preview, None);
        assert!(!questions[0].multi);
    }

    /// 多选问题没有聚焦项，带预览直接拒绝并指明原因。
    #[test]
    fn multi_select_rejects_preview() {
        let error = normalize_questions(json!({
            "questions": [{
                "id": "features",
                "question": "开启哪些特性？",
                "multi": true,
                "options": [
                    {"label": "A", "preview": "```\nx\n```"},
                    {"label": "B"}
                ]
            }]
        }))
        .expect_err("多选带预览应被拒绝");

        assert_eq!(error.code, "E_BAD_PAYLOAD");
        assert!(
            error
                .message
                .contains("preview supports single-select questions"),
            "{}",
            error.message
        );
    }

    /// 多选问题的多个推荐下标会原样透传给协议层。
    #[test]
    fn multiple_recommendations_survive_normalization() {
        let questions = normalize_questions(json!({
            "questions": [{
                "id": "features",
                "question": "开启哪些特性？",
                "multi": true,
                "recommended": [0, 2],
                "options": [
                    {"label": "缓存"},
                    {"label": "日志"},
                    {"label": "监控"}
                ]
            }]
        }))
        .expect("载荷可归一化");

        assert_eq!(questions[0].recommended, vec![0, 2]);
    }

    /// 推荐下标越界时拒绝整个 ask 载荷。
    #[test]
    fn recommendations_reject_out_of_range_index() {
        let error = normalize_questions(json!({
            "questions": [{
                "id": "choice",
                "question": "选哪个？",
                "multi": true,
                "recommended": [0, 2],
                "options": [{"label": "A"}, {"label": "B"}]
            }]
        }))
        .expect_err("越界推荐下标应被拒绝");

        assert_eq!(error.code, "E_BAD_PAYLOAD");
        assert!(
            error
                .message
                .contains("recommended must point to existing options")
        );
    }

    /// 单选问题最多一个推荐下标：多个推荐会让前端预选多个答案并整包提交。
    #[test]
    fn single_select_rejects_multiple_recommendations() {
        let error = normalize_questions(json!({
            "questions": [{
                "id": "choice",
                "question": "选哪个？",
                "recommended": [0, 1],
                "options": [{"label": "A"}, {"label": "B"}]
            }]
        }))
        .expect_err("单选问题多个推荐下标应被拒绝");

        assert_eq!(error.code, "E_BAD_PAYLOAD");
        assert!(
            error
                .message
                .contains("single-select questions accept at most one"),
            "{}",
            error.message
        );
    }

    /// 重复的推荐下标会让默认选中出现重复标签，整包拒绝。
    #[test]
    fn recommendations_reject_duplicate_indexes() {
        let error = normalize_questions(json!({
            "questions": [{
                "id": "features",
                "question": "开启哪些特性？",
                "multi": true,
                "recommended": [1, 0, 1],
                "options": [{"label": "A"}, {"label": "B"}]
            }]
        }))
        .expect_err("重复推荐下标应被拒绝");

        assert_eq!(error.code, "E_BAD_PAYLOAD");
        assert!(
            error.message.contains("recommended must not repeat"),
            "{}",
            error.message
        );
    }

    /// Don't Ask 代答：有推荐项选推荐项并注明用户未参与；无推荐项给英文默认指令。
    #[test]
    fn auto_answers_pick_recommended_or_delegate_to_model() {
        let questions = vec![
            AskQuestion {
                id: "choice".into(),
                question: "选哪个？".into(),
                header: None,
                multi: false,
                recommended: vec![1],
                options: vec![
                    AskOption {
                        label: "甲".into(),
                        description: None,
                        preview: None,
                        tag: None,
                    },
                    AskOption {
                        label: "乙".into(),
                        description: None,
                        preview: None,
                        tag: None,
                    },
                ],
            },
            AskQuestion {
                id: "open".into(),
                question: "怎么做？".into(),
                header: None,
                multi: false,
                recommended: Vec::new(),
                options: vec![
                    AskOption {
                        label: "A".into(),
                        description: None,
                        preview: None,
                        tag: None,
                    },
                    AskOption {
                        label: "B".into(),
                        description: None,
                        preview: None,
                        tag: None,
                    },
                ],
            },
        ];
        let ToolOutput::Text(single) = record::automatic(&questions[..1]).content else {
            panic!()
        };
        assert!(single.contains("乙"), "{single}");
        assert!(single.contains("auto-selected"), "{single}");
        let outcome = record::automatic(&questions);
        let ToolOutput::Text(both) = outcome.content else {
            panic!()
        };
        use crate::session::entries::{AskSource, ToolEvidence};
        let Some(ToolEvidence::Ask(records)) = outcome.evidence.as_deref() else {
            panic!()
        };
        assert_eq!(records[0].source, AskSource::Recommended);
        assert_eq!(records[0].selected, ["乙"]);
        assert_eq!(records[1].source, AskSource::Delegated);
        assert!(both.contains("choice: 乙"), "{both}");
        assert!(both.contains("open: The user is unavailable"), "{both}");
        assert!(both.contains("decide yourself"), "{both}");
    }

    /// 工具 schema 暴露推荐下标数组、预览字段及其格式说明。
    #[test]
    fn schema_exposes_recommendations_and_preview_fields() {
        let schema = AskTool.def().parameters;
        let question = &schema["properties"]["questions"]["items"];
        let recommended = &question["properties"]["recommended"];
        assert_eq!(recommended["type"], json!("array"));
        assert_eq!(recommended["items"]["type"], json!("integer"));
        assert_eq!(recommended["uniqueItems"], json!(true));
        assert!(
            recommended["description"]
                .as_str()
                .is_some_and(|text| text.contains("0-based")
                    && text.contains("single-select")
                    && text.contains("multiple indexes"))
        );
        let option = &question["properties"]["options"]["items"];
        assert_eq!(option["properties"]["preview"]["type"], json!("string"));
        assert!(
            option["properties"]["preview"]["description"]
                .as_str()
                .is_some_and(|text| text.contains("Supported only for single-select questions")),
            "{option}"
        );
        assert!(AskTool.description().contains("recommended"));
        assert!(AskTool.description().contains("preview"));
    }

    /// 携带图片与文件引用时：`ToolOutcome.images` 收集全部图片、按路径文件获读授权并写入附属区。
    #[tokio::test]
    async fn format_answers_projects_images_files_and_at_references() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let spec_path = dir.path().join("spec.md");
        std::fs::write(&spec_path, "hello spec\n").expect("写入测试文件");
        let note_path = dir.path().join("note.txt");
        std::fs::write(&note_path, "referenced via at\n").expect("写入 @ 测试文件");

        let config = crate::ResolvedConfig::load(&crate::CoreConfig {
            home: dir.path().to_path_buf(),
            ..crate::CoreConfig::default()
        })
        .expect("加载配置");
        let anchors = crate::hashline::AnchorStore::default();
        let sandbox_grants = parking_lot::RwLock::new(crate::sandbox::SandboxGrants::default());
        let run_ctx = AskRunContext {
            cwd: dir.path(),
            anchors: &anchors,
            config: &config,
            sandbox_grants: &sandbox_grants,
            accepts_image: true,
        };
        let questions = vec![
            AskQuestion {
                id: "q1".into(),
                question: "第一题".into(),
                header: Some("样式".into()),
                multi: false,
                recommended: Vec::new(),
                options: vec![
                    AskOption {
                        label: "A".into(),
                        description: None,
                        preview: None,
                        tag: None,
                    },
                    AskOption {
                        label: "B".into(),
                        description: None,
                        preview: None,
                        tag: None,
                    },
                ],
            },
            AskQuestion {
                id: "q2".into(),
                question: "第二题".into(),
                header: Some("依赖".into()),
                multi: false,
                recommended: Vec::new(),
                options: vec![
                    AskOption {
                        label: "是".into(),
                        description: None,
                        preview: None,
                        tag: None,
                    },
                    AskOption {
                        label: "否".into(),
                        description: None,
                        preview: None,
                        tag: None,
                    },
                ],
            },
        ];
        let img1 = ImageSource::Base64 {
            media_type: "image/png".into(),
            data: "AAAA".into(),
        };
        let img2 = ImageSource::Base64 {
            media_type: "image/png".into(),
            data: "BBBB".into(),
        };
        let result = AskResult {
            answers: vec![
                moc_protocol::AskAnswer {
                    id: "q1".into(),
                    selected: vec!["A".into()],
                    custom: Some("按 #1 与 @note.txt 调整".into()),
                    attachments: vec![InputPart::Image {
                        number: None,
                        source: img1.clone(),
                        detail: None,
                    }],
                },
                moc_protocol::AskAnswer {
                    id: "q2".into(),
                    selected: Vec::new(),
                    custom: Some("看 #1 和 #spec.md".into()),
                    attachments: vec![
                        InputPart::Image {
                            number: None,
                            source: img2.clone(),
                            detail: None,
                        },
                        InputPart::File {
                            path: spec_path.display().to_string(),
                            name: "spec.md".into(),
                        },
                    ],
                },
            ],
        };
        let (result, evidence) = record::settle(
            &questions,
            InteractionOutcome::Answered(InteractionAnswer::Ask { result }),
        )
        .unwrap();
        let crate::session::entries::ToolEvidence::Ask(records) = evidence.as_ref() else {
            panic!()
        };
        assert_eq!(records[0].attachments, ["#1"]);
        assert_eq!(records[1].attachments, ["#1", "#spec.md"]);
        assert!(!serde_json::to_string(&evidence).unwrap().contains("BBBB"));

        let outcome = format_ask_answers(&questions, &result, &run_ctx).await;
        assert_eq!(outcome.images, vec![img1, img2]);
        let crate::tools::ToolOutput::Text(text) = outcome.content else {
            panic!("预期文本输出");
        };
        assert!(
            text.contains("q1: A (按 #1 与 @note.txt 调整 [Image #1])"),
            "{text}"
        );
        assert!(text.contains("q2: 看 #1 和 #spec.md [Image #2]"), "{text}");
        assert!(text.contains("Attached context:"), "{text}");
        assert!(text.contains("referenced via at"), "{text}");
        assert!(text.contains("#spec.md"), "{text}");
        assert!(text.contains("#1 -> tool result image #2"), "{text}");
        // `#spec.md` 应当已获得沙盒读授权。
        let canonical_spec = std::fs::canonicalize(&spec_path).expect("规范路径");
        assert!(
            sandbox_grants.read().read_paths.contains(&canonical_spec),
            "引用文件应获沙盒读授权"
        );
    }
}
