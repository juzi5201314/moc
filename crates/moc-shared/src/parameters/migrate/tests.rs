use super::*;

fn migrate(api: Protocol, mut value: Value) -> Value {
    normalize_body(api, value.as_object_mut().unwrap());
    super::super::validate(api, value.as_object().unwrap(), "extra_body").unwrap();
    let once = value.clone();
    normalize_body(api, value.as_object_mut().unwrap());
    assert_eq!(value, once, "重复加载不能改变配置");
    value
}

#[test]
fn aliases_preserve_native_values_and_private_siblings() {
    let input = json!({
        "temperature":0.4, "top_p":0.5, "seed":-1,"n":3, "frequency_penalty":0.2,
        "logprobs":true,"top_logprobs":4,"stop":"END,\n", "service_tier":"default",
        "stream_options":{"include_usage":false,"vendor":123},"verbosity":"low",
        "generationConfig":{"topP":0.9},"reasoning":{"effort":"high","vendor":"keep"}
    });
    let gemini = migrate(GeminiGenerateContent, input);
    assert_eq!(
        gemini,
        json!({
            "generationConfig":{"temperature":0.4,"topP":0.9,"seed":-1,"candidateCount":3,
                "frequencyPenalty":0.2,"responseLogprobs":true,"logprobs":4,
                "stopSequences":["END,\n"],"thinkingConfig":{"thinkingLevel":"high"}},
            "serviceTier":"standard", "stream_options":{"vendor":123},"reasoning":{"vendor":"keep"}
        })
    );
    let messages = migrate(AnthropicMessages, gemini);
    assert_eq!(
        messages,
        json!({
            "temperature":0.4,"top_p":0.9,"output_config":{"effort":"high"},"stop_sequences":["END,\n"],
            "service_tier":"standard_only", "stream_options":{"vendor":123},"reasoning":{"vendor":"keep"}
        })
    );
    assert_eq!(
        migrate(OpenAiResponses, messages),
        json!({
            "temperature":0.4,"top_p":0.9,"reasoning":{"effort":"high","vendor":"keep"},
            "service_tier":"default", "stream_options":{"vendor":123}
        })
    );
    assert_eq!(
        migrate(
            OpenAiChat,
            json!({"prompt_cache_options":{"ttl":"12h","mode":"implicit"},"stop_sequences":["a","b","c","d","e"]})
        ),
        json!({"prompt_cache_options":{"mode":"implicit"}})
    );
    assert_eq!(
        migrate(
            AnthropicMessages,
            json!({"temperature":1.3,"service_tier":"flex","metadata":{"user_id":"abc","tag":"x"}})
        ),
        json!({"metadata":{"user_id":"abc"}})
    );
}

#[test]
fn structured_outputs_and_tool_choices_follow_each_wire_format() {
    let schema = json!({"type":"object","properties":{"verbosity":{"type":"string"}}});
    let chat = json!({
        "response_format":{"type":"json_schema","json_schema":{"name":"test","description":"d","strict":false,"schema":schema}},
        "tool_choice":{"type":"function","function":{"name":"read"}},"parallel_tool_calls":false
    });
    let responses = migrate(OpenAiResponses, chat.clone());
    assert_eq!(
        responses,
        json!({
            "text":{"format":{"type":"json_schema","name":"test","description":"d","strict":false,"schema":schema}},
            "tool_choice":{"type":"function","name":"read"},"parallel_tool_calls":false
        })
    );
    assert_eq!(migrate(OpenAiChat, responses.clone()), chat);
    let messages = migrate(AnthropicMessages, responses);
    assert_eq!(
        messages,
        json!({
            "output_config":{"format":{"type":"json_schema","schema":schema}},
            "tool_choice":{"type":"tool","name":"read","disable_parallel_tool_use":true}
        })
    );
    let gemini = migrate(GeminiGenerateContent, messages);
    assert_eq!(
        gemini,
        json!({
            "generationConfig":{"responseMimeType":"application/json","responseJsonSchema":schema},
            "toolConfig":{"functionCallingConfig":{"mode":"ANY","allowedFunctionNames":["read"]}}
        })
    );
    assert_eq!(
        migrate(OpenAiChat, gemini),
        json!({
            "response_format":{"type":"json_schema","json_schema":{"name":"response","schema":schema}},
            "tool_choice":{"type":"function","function":{"name":"read"}}
        })
    );
}

#[test]
fn thinking_modes_respect_overrides_without_bypassing_validation() {
    let disabled = migrate(AnthropicMessages, json!({"reasoning_effort":"none"}));
    assert_eq!(disabled, json!({"thinking":{"type":"disabled"}}));
    let budget = migrate(GeminiGenerateContent, disabled);
    assert_eq!(
        budget,
        json!({"generationConfig":{"thinkingConfig":{"thinkingBudget":0}}})
    );
    assert_eq!(
        migrate(OpenAiResponses, budget.clone()),
        json!({"reasoning":{"effort":"none"}})
    );
    let level = migrate(
        GeminiGenerateContent,
        json!({"reasoning":{"summary":"detailed","effort":"high"}}),
    );
    let merged = merge_chat_body(
        GeminiGenerateContent,
        level.as_object().unwrap(),
        budget.as_object().unwrap(),
    );
    assert_eq!(
        merged["generationConfig"],
        json!({"thinkingConfig":{"thinkingBudget":0,"includeThoughts":true}})
    );
    let mut invalid =
        json!({"generationConfig":{"thinkingConfig":{"thinkingBudget":0,"thinkingLevel":"high"}}});
    let fields = invalid.as_object_mut().unwrap();
    normalize_body(GeminiGenerateContent, fields);
    assert!(super::super::validate(GeminiGenerateContent, fields, "extra_body").is_err());
}
