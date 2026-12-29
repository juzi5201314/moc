//! 在展示格式化、附件展开和插件改写之前记录每题实际发生的交互。

use super::{
    AskQuestion, AskResult, InputPart, InteractionOutcome, ToolError, ToolOutcome, ask_settled,
};
use crate::session::entries::{AskRecord, AskSource, ToolEvidence};

fn blank(question: &AskQuestion, source: AskSource) -> AskRecord {
    AskRecord {
        id: question.id.clone(),
        question: question.question.clone(),
        source,
        selected: Vec::new(),
        custom: None,
        attachments: Vec::new(),
    }
}

fn unavailable_records(questions: &[AskQuestion]) -> Box<ToolEvidence> {
    Box::new(ToolEvidence::Ask(
        questions
            .iter()
            .map(|q| blank(q, AskSource::Unavailable))
            .collect(),
    ))
}

pub(crate) fn unavailable(arguments: &str) -> Option<Box<ToolEvidence>> {
    let (questions, _) = super::normalize_ask_args(serde_json::from_str(arguments).ok()?).ok()?;
    Some(unavailable_records(&questions))
}

pub(super) fn unavailable_error(mut error: ToolError, questions: &[AskQuestion]) -> ToolError {
    error.evidence = Some(unavailable_records(questions));
    error
}

pub(super) fn settle(
    questions: &[AskQuestion],
    interaction: InteractionOutcome,
) -> Result<(AskResult, Box<ToolEvidence>), ToolError> {
    let missing = if matches!(interaction, InteractionOutcome::Cancelled) {
        AskSource::Cancelled
    } else {
        AskSource::Skipped
    };
    let result = ask_settled(interaction).map_err(|err| unavailable_error(err, questions))?;
    let records = questions
        .iter()
        .map(|question| {
            let mut record = blank(question, missing);
            let Some(answer) = result.answers.iter().find(|a| a.id == question.id) else {
                return record;
            };
            let mut image = 0;
            for part in &answer.attachments {
                match part {
                    InputPart::Image { .. } => {
                        image += 1;
                        record.attachments.push(format!("#{image}"));
                    }
                    InputPart::File { name, .. } => record.attachments.push(format!("#{name}")),
                    InputPart::Text { .. } => {}
                }
            }
            if answer.selected.iter().any(|s| !s.trim().is_empty())
                || answer
                    .custom
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                || !record.attachments.is_empty()
            {
                record.source = AskSource::User;
                record.selected = answer.selected.clone();
                record.custom = answer.custom.clone();
            }
            record
        })
        .collect();
    Ok((result, Box::new(ToolEvidence::Ask(records))))
}

/// 自动选择推荐项或交回模型。展示文本和记录取自同一组选项。
pub(super) fn automatic(questions: &[AskQuestion]) -> ToolOutcome {
    let mut records = Vec::with_capacity(questions.len());
    let mut text = if questions.len() == 1 {
        String::new()
    } else {
        String::from("Auto-answers (the user was not involved):\n")
    };
    for question in questions {
        let mut record = blank(question, AskSource::Delegated);
        if questions.len() > 1 {
            text.push_str(&question.id);
            text.push_str(": ");
        }
        if question.recommended.is_empty() {
            text.push_str("The user is unavailable; decide yourself using best judgment and state the choice you made.");
        } else {
            record.source = AskSource::Recommended;
            record.selected = question
                .recommended
                .iter()
                .map(|&index| question.options[index as usize].label.clone())
                .collect();
            text.push_str(&record.selected.join(", "));
            text.push_str(" (auto-selected recommended option; the user was not involved)");
        }
        if questions.len() > 1 {
            text.push('\n');
        }
        records.push(record);
    }
    let mut outcome = ToolOutcome::success(text);
    outcome.evidence = Some(Box::new(ToolEvidence::Ask(records)));
    outcome
}
