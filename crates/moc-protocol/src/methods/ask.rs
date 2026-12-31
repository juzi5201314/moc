//! 结构化提问 DTO（经 `session/update` 广播与 `session/interaction_reply` 结算）。

use serde::{Deserialize, Serialize};

use crate::methods::InputPart;

/// 一次或多次用户提问。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AskParams {
    pub session_id: String,
    pub prompt_id: String,
    pub request_id: String,
    pub questions: Vec<AskQuestion>,
}

/// 一个问题及其候选答案。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AskQuestion {
    pub id: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub multi: bool,
    /// 模型推荐的选项下标；空集合表示没有推荐项。下标必须落在选项范围内且
    /// 不得重复，单选问题最多一个，多选问题可包含多个。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommended: Vec<u32>,
    pub options: Vec<AskOption>,
}

/// 一个用户可选答案。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AskOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 聚焦该项时展示的预览内容（markdown，等宽框内渲染），用于
    /// ASCII 示意图、代码片段等需要肉眼对比的候选；仅单选问题支持。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// 可选 1–2 词短签（如 `"SQLite"`、`"JWT"`），供决策面包屑展示；`label` 本身已很短时可省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

/// 前端为问题返回的答案集合。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AskResult {
    pub answers: Vec<AskAnswer>,
}

/// 一个问题对应的选择或自定义输入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AskAnswer {
    pub id: String,
    pub selected: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<String>,
    /// 自定义补充附带的多模态片段（图片与按路径引用的文件；正文文本仍放 `custom`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<InputPart>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ask_request_and_answer_shapes() {
        let params = AskParams {
            session_id: "ses_1".into(),
            prompt_id: "prompt_2".into(),
            request_id: "ask_3".into(),
            questions: vec![AskQuestion {
                id: "choice".into(),
                question: "选哪个？".into(),
                header: Some("方案".into()),
                multi: false,
                recommended: vec![1],
                options: vec![AskOption {
                    label: "A".into(),
                    description: Some("首选".into()),
                    preview: Some("```\n[ A ]\n```".into()),
                    tag: None,
                }],
            }],
        };
        assert_eq!(
            serde_json::to_value(&params).expect("参数可序列化"),
            serde_json::json!({
                "session_id": "ses_1", "prompt_id": "prompt_2", "request_id": "ask_3",
                "questions": [{
                    "id": "choice", "question": "选哪个？", "header": "方案",
                    "multi": false, "recommended": [1],
                    "options": [{
                        "label": "A", "description": "首选", "preview": "```\n[ A ]\n```"
                    }]
                }]
            })
        );
        assert_eq!(
            serde_json::to_value(AskOption {
                label: "无预览".into(),
                description: None,
                preview: None,
                tag: None,
            })
            .expect("选项可序列化"),
            serde_json::json!({ "label": "无预览" })
        );
        let result = AskResult {
            answers: vec![AskAnswer {
                id: "choice".into(),
                selected: vec!["A".into()],
                custom: None,
                attachments: Vec::new(),
            }],
        };
        assert_eq!(
            serde_json::to_value(&result).expect("答案可序列化"),
            serde_json::json!({ "answers": [{ "id": "choice", "selected": ["A"] }] })
        );
        // 旧格式缺省 attachments 时应平滑反序列化为空列表；带附件时完整往返。
        let legacy: AskResult = serde_json::from_value(serde_json::json!({
            "answers": [{ "id": "choice", "selected": ["A"] }]
        }))
        .expect("旧格式答案可反序列化");
        assert_eq!(legacy, result);

        let rich = AskResult {
            answers: vec![AskAnswer {
                id: "choice".into(),
                selected: Vec::new(),
                custom: Some("看下 #1 和 #spec.md".into()),
                attachments: vec![
                    InputPart::Image {
                        number: None,
                        source: crate::ImageSource::Url("https://example.com/a.png".into()),
                        detail: None,
                    },
                    InputPart::File {
                        path: "/tmp/spec.md".into(),
                        name: "spec.md".into(),
                    },
                ],
            }],
        };
        let encoded = serde_json::to_value(&rich).expect("带附件答案可序列化");
        assert_eq!(
            serde_json::from_value::<AskResult>(encoded).expect("带附件答案可反序列化"),
            rich
        );
    }
}
