//! 请求参数按配置层迁移，不能把继承值写回局部配置，也不能等模型覆盖合并后才改名。

use super::{CoreError, Value, merge_value, parameters};
use moc_llm::Protocol;

pub(super) fn merge_layer(base: &mut Value, mut layer: Value) -> Result<(), CoreError> {
    normalize(&mut layer, Some(base))?;
    merge_value(base, layer);
    Ok(())
}

pub(super) fn normalize(layer: &mut Value, base: Option<&Value>) -> Result<(), CoreError> {
    let Some(Value::Table(providers)) = layer.get_mut("providers") else {
        return Ok(());
    };
    for (key, provider) in providers.iter_mut() {
        let inherited = base.and_then(|b| b.get("providers")?.get(key));
        let Some(api) = provider
            .get("api")
            .or_else(|| inherited?.get("api"))
            .and_then(|v| v.clone().try_into::<Protocol>().ok())
        else {
            // 非聊天协议（包括独立决策供应商）不使用聊天参数目录。
            continue;
        };
        normalize_request(api, provider)?;
        let Some(Value::Table(models)) = provider.get_mut("models") else {
            continue;
        };
        for (name, model) in models.iter_mut() {
            let parent = inherited.and_then(|p| p.get("models")?.get(name));
            if ["image_gen", "decision"].iter().any(|&field| {
                model
                    .get(field)
                    .or_else(|| parent?.get(field))
                    .and_then(Value::as_bool)
                    == Some(true)
            }) {
                continue;
            }
            if let Some(compat) = model.get_mut("compat") {
                normalize_request(api, compat)?;
            }
        }
    }
    Ok(())
}

pub(super) fn normalize_request(api: Protocol, config: &mut Value) -> Result<(), CoreError> {
    if let Some(Value::Table(headers)) = config.get_mut("headers") {
        headers.retain(|name, _| parameters::retain_header(api, name));
    }
    let toggle = if api == Protocol::OpenAiChat {
        config
            .get("thinking")
            .and_then(|v| v.get("toggle_field"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    } else {
        None
    };
    if let Some(Value::Table(body)) = config.get_mut("extra_body")
        && !body.is_empty()
    {
        let mut fields: serde_json::Map<String, serde_json::Value> =
            Value::Table(std::mem::take(body))
                .try_into()
                .map_err(|e: toml::de::Error| CoreError::Config(e.to_string()))?;
        // 兼容网关可将 thinking 等同名对象显式指定为私有开关。
        let private = toggle.and_then(|key| fields.remove(&key).map(|value| (key, value)));
        parameters::normalize_body(api, &mut fields);
        if let Some((key, value)) = private {
            fields.insert(key, value);
        }
        *body = toml::Table::try_from(fields).map_err(|e| CoreError::Config(e.to_string()))?;
    }
    Ok(())
}
