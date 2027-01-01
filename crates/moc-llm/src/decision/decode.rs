use std::collections::BTreeMap;

use moc_i18n::t;
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::Value;

use super::{DecisionAnswer, DecisionDialect, DecisionQuestion, DecisionResponse, DecisionUsage};
use crate::LlmError;

#[derive(Deserialize)]
struct Envelope<T> {
    answers: T,
    usage: Option<Value>,
}

/// 先读为键值对再关联问题，避免 JSON 对象里的重复答案被静默覆盖。
struct NamedAnswers(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for NamedAnswers {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Pairs;
        impl<'de> Visitor<'de> for Pairs {
            type Value = NamedAnswers;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("answers")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut pairs = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    pairs.push(entry);
                }
                Ok(NamedAnswers(pairs))
            }
        }
        deserializer.deserialize_map(Pairs)
    }
}

fn invalid() -> LlmError {
    LlmError::Decode {
        message: t!("llm.decision.response").into_owned(),
        body: None,
    }
}

pub(super) fn response(
    dialect: DecisionDialect,
    questions: &BTreeMap<String, DecisionQuestion>,
    bytes: &[u8],
) -> Result<DecisionResponse, LlmError> {
    let openai = dialect == DecisionDialect::Openai;
    let (items, usage) = if openai {
        let data: Envelope<Vec<Value>> = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        let items = data
            .answers
            .into_iter()
            .map(|answer| {
                let name = answer["name"].as_str().ok_or_else(invalid)?.to_owned();
                Ok((name, answer))
            })
            .collect::<Result<Vec<_>, LlmError>>()?;
        (items, data.usage)
    } else {
        let data: Envelope<NamedAnswers> = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        (data.answers.0, data.usage)
    };
    if items.len() != questions.len() {
        return Err(invalid());
    }
    let mut answers = BTreeMap::new();
    for (id, item) in items {
        let question = questions.get(&id).ok_or_else(invalid)?;
        let answer = decode_answer(dialect, question, &item)?;
        if answers.insert(id, answer).is_some() {
            return Err(invalid());
        }
    }
    Ok(DecisionResponse {
        answers,
        usage: usage.and_then(usage_tokens),
    })
}

fn usage_tokens(u: Value) -> Option<DecisionUsage> {
    let tokens = |keys: &[&str]| keys.iter().find_map(|key| u.get(*key));
    let input_tokens =
        tokens(&["input_tokens", "total_input_tokens", "prompt_tokens"])?.as_u64()?;
    let output_tokens = match tokens(&["output_tokens", "total_output_tokens", "completion_tokens"])
    {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_u64()?),
    };
    input_tokens.checked_add(output_tokens.unwrap_or_default())?;
    Some(DecisionUsage {
        input_tokens,
        output_tokens,
    })
}

/// 只在答案解码失败时重读独立的用量字段，不能用 Value 覆盖重复的命名答案。
pub(super) fn usage_only(bytes: &[u8]) -> Option<DecisionUsage> {
    #[derive(Deserialize)]
    struct UsageOnly {
        usage: Value,
    }
    usage_tokens(serde_json::from_slice::<UsageOnly>(bytes).ok()?.usage)
}

fn probability(value: &Value) -> Result<f64, LlmError> {
    value
        .as_f64()
        .filter(|v| (0.0..=1.0).contains(v))
        .ok_or_else(invalid)
}

fn distribution(
    openai: bool,
    value: &Value,
    score: bool,
) -> Result<BTreeMap<String, f64>, LlmError> {
    let mut result = BTreeMap::new();
    if openai {
        for entry in value.as_array().ok_or_else(invalid)? {
            let key = if score {
                entry["value"].as_u64().ok_or_else(invalid)?.to_string()
            } else {
                entry["value"].as_str().ok_or_else(invalid)?.to_owned()
            };
            if result
                .insert(key, probability(&entry["probability"])?)
                .is_some()
            {
                return Err(invalid());
            }
        }
    } else {
        for (key, p) in value.as_object().ok_or_else(invalid)? {
            result.insert(key.clone(), probability(p)?);
        }
    }
    // 有些接口只返回两位小数，各项独立舍入。保留原值，不做二次归一化。
    if (result.values().sum::<f64>() - 1.0).abs() > 0.005 * result.len().min(10) as f64 + 1e-8 {
        return Err(invalid());
    }
    Ok(result)
}

fn decode_answer(
    dialect: DecisionDialect,
    question: &DecisionQuestion,
    value: &Value,
) -> Result<DecisionAnswer, LlmError> {
    let openai = dialect == DecisionDialect::Openai;
    let kind = value["type"].as_str().ok_or_else(invalid)?;
    if kind == "refusal" {
        return Ok(DecisionAnswer::Refusal);
    }
    let confidence = value
        .get("confidence")
        .filter(|v| !v.is_null())
        .map(probability)
        .transpose()?;
    match question {
        DecisionQuestion::Predicate { .. }
            if kind == (if openai { "predicate" } else { "noul" }) =>
        {
            let key = if openai {
                "probability"
            } else if dialect == DecisionDialect::Sensenova && value.get("raw_noul").is_some() {
                "raw_noul"
            } else {
                "noul"
            };
            Ok(DecisionAnswer::Predicate {
                probability: probability(&value[key])?,
                confidence,
            })
        }
        DecisionQuestion::Choice { choices, .. } if kind == "choice" => {
            let choice = value["choice"].as_str().ok_or_else(invalid)?;
            let probabilities = distribution(openai, &value["probabilities"], false)?;
            if !choices.contains_key(choice) || !choices.keys().eq(probabilities.keys()) {
                return Err(invalid());
            }
            Ok(DecisionAnswer::Choice {
                choice: choice.into(),
                probabilities,
                confidence,
            })
        }
        DecisionQuestion::Score { levels, .. } if kind == "score" => {
            let score = value["score"].as_f64().ok_or_else(invalid)?;
            let dist = distribution(openai, &value["probabilities"], true)?;
            if dist.len() != levels.len() || !(0.0..=(levels.len() - 1) as f64).contains(&score) {
                return Err(invalid());
            }
            let probabilities = (0..levels.len())
                .map(|i| dist.get(&i.to_string()).copied().ok_or_else(invalid))
                .collect::<Result<_, _>>()?;
            Ok(DecisionAnswer::Score {
                score,
                probabilities,
                confidence,
            })
        }
        _ => Err(invalid()),
    }
}
