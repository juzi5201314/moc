//! 配置 JSON 递归合并与空值清理工具。

use serde_json::Value as Json;

pub fn merge_json(target: &mut Json, overlay: Json) {
    match (target, overlay) {
        (Json::Object(target), Json::Object(overlay)) => {
            for (key, value) in overlay {
                merge_json(target.entry(key).or_insert(Json::Null), value);
            }
        }
        (target, overlay) => *target = overlay,
    }
}

pub fn remove_nulls(value: &mut Json) {
    match value {
        Json::Object(object) => {
            object.retain(|_, value| !value.is_null());
            for value in object.values_mut() {
                remove_nulls(value);
            }
        }
        Json::Array(values) => {
            for value in values {
                remove_nulls(value);
            }
        }
        _ => {}
    }
}
