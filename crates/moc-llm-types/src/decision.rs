//! 非生成式决策的共享输入和结果。问题 ID 仅用于关联答案，不作为问题描述。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ImageSource;

/// 同一路径可能使用不同的请求结构，不能根据 URL 推断格式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DecisionDialect {
    #[default]
    SystemOne,
    Sensenova,
    Openrouter,
    Vllm,
    Openai,
    Google,
}

#[derive(Clone)]
pub struct DecisionRequest {
    /// 字符串、对象或数组；仅图片时可为 null。对象中的内容不解释为媒体指令。
    pub input: Value,
    pub images: Vec<ImageSource>,
    pub questions: BTreeMap<String, DecisionQuestion>,
}

#[derive(Clone, Debug)]
pub enum DecisionQuestion {
    Predicate {
        instructions: String,
    },
    Choice {
        instructions: String,
        /// 选项标识 → 描述。
        choices: BTreeMap<String, String>,
    },
    Score {
        instructions: String,
        /// 从低到高排列，首档为 0。
        levels: Vec<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DecisionResponse {
    pub answers: BTreeMap<String, DecisionAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<DecisionUsage>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DecisionUsage {
    pub input_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
}

/// 保留上游置信度；它不一定等于最高概率，不能在不同模型之间直接比较。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecisionAnswer {
    Predicate {
        probability: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    Choice {
        choice: String,
        probabilities: BTreeMap<String, f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    Score {
        score: f64,
        /// 下标与请求中的 levels 一致。
        probabilities: Vec<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    Refusal,
}
