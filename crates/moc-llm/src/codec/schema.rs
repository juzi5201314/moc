//! 工具参数 JSON Schema 线格式适配：按 [`ToolSchemaDialect`] 决定原样透传或拍平。
//!
//! 当目标网关仅支持 OpenAPI 3.0 子集时（常见于 OpenAI→Gemini 中转、旧版推理框架等），
//! 嵌套的 `anyOf`/`oneOf`/`allOf`、本地 `$ref`、`const` 与数组型 `type` 会被静默剥离成 `{}`
//! 或直接触发 400。本模块提供确定性拍平：仅输出 `type`/`properties`/`required`/`items`/
//! `enum`/`additionalProperties`/`description` 等最小公倍数关键字，并把分支必填与互斥语义
//! 合成进 `description`，同时保护内置工具与外部 MCP/插件工具。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::config::{LlmConfig, ToolSchemaDialect};

/// 递归拍平深度上限，防止畸形或深度循环的外部 MCP schema 触发栈溢出。
const MAX_SCHEMA_DEPTH: usize = 32;

/// 按配置方言编码工具参数 JSON Schema。
pub(crate) fn encode_tool_schema(cfg: &LlmConfig, schema: &Value) -> Value {
    match cfg.wire.tool_schema_dialect {
        ToolSchemaDialect::Standard => schema.clone(),
        ToolSchemaDialect::FlattenUnions => flatten_tool_schema(schema),
    }
}

/// 递归拍平工具 JSON Schema 中的组合子、本地 `$ref`、`const` 与数组型 `type`。
pub(crate) fn flatten_tool_schema(schema: &Value) -> Value {
    let defs = RootDefs::extract(schema);
    let mut active_refs = Vec::new();
    let mut lowered = lower(schema, &defs, &mut active_refs, 0);
    if let Some(obj) = lowered.as_object_mut() {
        obj.remove("$defs");
        obj.remove("definitions");
        obj.remove("$ref");
    }
    lowered
}

struct RootDefs<'a> {
    defs: Option<&'a Map<String, Value>>,
    definitions: Option<&'a Map<String, Value>>,
}

impl<'a> RootDefs<'a> {
    fn extract(root: &'a Value) -> Self {
        let obj = root.as_object();
        Self {
            defs: obj.and_then(|m| m.get("$defs")).and_then(Value::as_object),
            definitions: obj
                .and_then(|m| m.get("definitions"))
                .and_then(Value::as_object),
        }
    }

    fn resolve(&self, pointer: &str) -> Option<&'a Value> {
        if let Some(rest) = pointer.strip_prefix("#/$defs/") {
            let key = unescape_pointer(rest);
            return self.defs.and_then(|m| m.get(key.as_ref()));
        }
        if let Some(rest) = pointer.strip_prefix("#/definitions/") {
            let key = unescape_pointer(rest);
            return self.definitions.and_then(|m| m.get(key.as_ref()));
        }
        None
    }
}

fn unescape_pointer(segment: &str) -> std::borrow::Cow<'_, str> {
    if !segment.contains('~') {
        return std::borrow::Cow::Borrowed(segment);
    }
    std::borrow::Cow::Owned(segment.replace("~1", "/").replace("~0", "~"))
}

fn lower(node: &Value, defs: &RootDefs<'_>, active_refs: &mut Vec<String>, depth: usize) -> Value {
    let Value::Object(map) = node else {
        return node.clone();
    };
    if depth >= MAX_SCHEMA_DEPTH {
        return depth_fallback(map);
    }

    // 1. 内联本地 `$ref`（保留兄弟元数据如 `description`/`default`），并用活动栈防止环引用。
    if let Some(pointer) = map.get("$ref").and_then(Value::as_str) {
        return resolve_ref(map, pointer, defs, active_refs, depth);
    }

    // 2. 先拷贝并递归降低普通字段；跳过将由后续步骤接管的组合与定义关键字。
    let mut out = Map::with_capacity(map.len());
    for (key, val) in map {
        match key.as_str() {
            "$defs" | "definitions" | "$ref" | "anyOf" | "oneOf" | "allOf" => continue,
            // `properties` / `patternProperties` 的键是用户参数名，只递归清洗其值。
            "properties" | "patternProperties" => {
                if let Value::Object(children) = val {
                    let mut mapped = Map::with_capacity(children.len());
                    for (prop_name, prop_schema) in children {
                        mapped.insert(
                            prop_name.clone(),
                            lower(prop_schema, defs, active_refs, depth + 1),
                        );
                    }
                    out.insert(key.clone(), Value::Object(mapped));
                }
            }
            "items" => {
                out.insert(key.clone(), lower_items(val, defs, active_refs, depth + 1));
            }
            "additionalProperties" if val.is_object() => {
                out.insert(key.clone(), lower(val, defs, active_refs, depth + 1));
            }
            _ => {
                out.insert(key.clone(), val.clone());
            }
        }
    }

    // 3. 规范化 `const` 与数组型 `type`。
    normalize_const(&mut out);
    normalize_type_array(&mut out);

    // 4. 合并 `allOf`：先把子项各自拍平，再融合到当前对象。
    if let Some(items) = map.get("allOf").and_then(Value::as_array) {
        let lowered_items: Vec<Value> = items
            .iter()
            .map(|item| lower(item, defs, active_refs, depth + 1))
            .collect();
        merge_all_of(&mut out, &lowered_items);
    }

    // 5. 拍平 `oneOf` / `anyOf`（按顺序处理，兼容极少数同时出现两者的 schema）。
    for (keyword, exclusive) in [("oneOf", true), ("anyOf", false)] {
        if let Some(variants) = map.get(keyword).and_then(Value::as_array) {
            let lowered_variants: Vec<Value> = variants
                .iter()
                .map(|variant| lower(variant, defs, active_refs, depth + 1))
                .collect();
            out = flatten_union(out, &lowered_variants, exclusive);
        }
    }

    Value::Object(out)
}

fn depth_fallback(map: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    let ty = match map.get("type") {
        Some(Value::String(s)) if s != "null" => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .find(|s| *s != "null")
            .unwrap_or("object")
            .to_owned(),
        _ => "object".to_owned(),
    };
    out.insert("type".into(), Value::String(ty));
    if let Some(desc) = map.get("description").and_then(Value::as_str) {
        out.insert("description".into(), Value::String(desc.to_owned()));
    }
    Value::Object(out)
}

fn resolve_ref(
    map: &Map<String, Value>,
    pointer: &str,
    defs: &RootDefs<'_>,
    active_refs: &mut Vec<String>,
    depth: usize,
) -> Value {
    let ref_name = pointer.rsplit('/').next().unwrap_or(pointer);
    if active_refs.iter().any(|active| active == pointer) {
        let mut fallback = Map::new();
        fallback.insert("type".into(), json!("object"));
        if let Some(desc) = map.get("description").and_then(Value::as_str) {
            fallback.insert("description".into(), Value::String(desc.to_owned()));
        }
        append_description(&mut fallback, &format!("Recursive reference ({ref_name})."));
        return Value::Object(fallback);
    }
    let Some(target) = defs.resolve(pointer) else {
        let mut fallback = Map::new();
        fallback.insert("type".into(), json!("object"));
        if let Some(desc) = map.get("description").and_then(Value::as_str) {
            fallback.insert("description".into(), Value::String(desc.to_owned()));
        }
        append_description(&mut fallback, &format!("Reference: {pointer}."));
        return Value::Object(fallback);
    };

    active_refs.push(pointer.to_owned());
    let resolved = lower(target, defs, active_refs, depth + 1);
    active_refs.pop();

    let Value::Object(mut merged) = resolved else {
        return resolved;
    };
    // 合并 `$ref` 同级兄弟字段（如外层覆盖的 `description`/`default` 或额外约束）。
    let mut sibling = Map::new();
    for (key, val) in map {
        if matches!(key.as_str(), "$ref" | "$defs" | "definitions") {
            continue;
        }
        sibling.insert(key.clone(), val.clone());
    }
    if sibling.is_empty() {
        return Value::Object(merged);
    }
    let sibling_lowered = lower(&Value::Object(sibling), defs, active_refs, depth + 1);
    if let Value::Object(sibling_map) = sibling_lowered {
        for (key, val) in sibling_map {
            match key.as_str() {
                "description" => {
                    if let Some(desc) = val.as_str() {
                        // 外层说明放在前面，目标定义补充在后，符合 JSON Schema 2020-12 语义。
                        let existing = merged
                            .remove("description")
                            .and_then(|v| v.as_str().map(str::to_owned));
                        merged.insert("description".into(), Value::String(desc.to_owned()));
                        if let Some(existing) = existing {
                            append_description(&mut merged, &existing);
                        }
                    }
                }
                "properties" => {
                    if let Value::Object(extra_props) = val {
                        let target_props = merged
                            .entry("properties")
                            .or_insert_with(|| Value::Object(Map::new()));
                        if let Value::Object(target_props) = target_props {
                            for (k, v) in extra_props {
                                target_props.insert(k, v);
                            }
                        }
                    }
                }
                "required" => merge_required_union(&mut merged, &val),
                _ => {
                    merged.insert(key, val);
                }
            }
        }
    }
    Value::Object(merged)
}

fn lower_items(
    val: &Value,
    defs: &RootDefs<'_>,
    active_refs: &mut Vec<String>,
    depth: usize,
) -> Value {
    match val {
        Value::Object(_) => lower(val, defs, active_refs, depth),
        Value::Array(tuple) => {
            // Tuple `items: [...]` 同样不受 OpenAPI 3.0 支持，拍平为单一元素 schema 并说明各位置类型。
            let lowered: Vec<Value> = tuple
                .iter()
                .map(|item| lower(item, defs, active_refs, depth))
                .collect();
            let mut out = flatten_union(Map::new(), &lowered, false);
            let tuple_desc: Vec<String> = lowered.iter().map(short_type_label).collect();
            if !tuple_desc.is_empty() {
                append_description(
                    &mut out,
                    &format!("Tuple elements in order: [{}].", tuple_desc.join(", ")),
                );
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn normalize_const(obj: &mut Map<String, Value>) {
    let Some(val) = obj.remove("const") else {
        return;
    };
    if val.is_null() {
        obj.entry("type").or_insert_with(|| json!("string"));
        append_description(obj, "Must be null.");
        return;
    }
    if !obj.contains_key("type")
        && let Some(inferred) = json_scalar_type(&val)
    {
        obj.insert("type".into(), Value::String(inferred.to_owned()));
    }
    obj.entry("enum").or_insert_with(|| Value::Array(vec![val]));
}

fn normalize_type_array(obj: &mut Map<String, Value>) {
    let Some(Value::Array(types)) = obj.get("type") else {
        return;
    };
    let mut non_null: Vec<String> = Vec::new();
    let mut has_null = false;
    for entry in types {
        let Some(name) = entry.as_str() else {
            continue;
        };
        if name == "null" {
            has_null = true;
        } else if !non_null.iter().any(|existing| existing == name) {
            non_null.push(name.to_owned());
        }
    }
    match non_null.as_slice() {
        [] => {
            obj.insert("type".into(), json!("string"));
            if has_null {
                append_description(obj, "Must be null.");
            }
        }
        [single] => {
            obj.insert("type".into(), Value::String(single.clone()));
            if has_null {
                append_description(obj, "Nullable.");
            }
        }
        many => {
            let chosen = pick_primary_type(many);
            obj.insert("type".into(), Value::String(chosen.to_owned()));
            let mut list = many.join(" | ");
            if has_null {
                list.push_str(" | null");
            }
            append_description(obj, &format!("Accepted types: {list}."));
        }
    }
}

fn pick_primary_type(types: &[String]) -> &str {
    if types.iter().any(|t| t == "string") {
        return "string";
    }
    if types.iter().all(|t| matches!(t.as_str(), "integer" | "number")) {
        return "number";
    }
    types.first().map(String::as_str).unwrap_or("string")
}

fn merge_all_of(out: &mut Map<String, Value>, items: &[Value]) {
    let mut all_additional_false = out
        .get("additionalProperties")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut has_object = out.contains_key("properties");

    for item in items {
        let Some(map) = item.as_object() else {
            continue;
        };
        if let Some(desc) = map.get("description").and_then(Value::as_str) {
            append_description(out, desc);
        }
        if map.contains_key("properties") || map.get("type").and_then(Value::as_str) == Some("object")
        {
            has_object = true;
        }
        if let Some(Value::Object(props)) = map.get("properties") {
            let target = out
                .entry("properties")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(target_map) = target {
                for (k, v) in props {
                    match target_map.get(k) {
                        Some(existing) => {
                            let merged = merge_property_schema(existing, v);
                            target_map.insert(k.clone(), merged);
                        }
                        None => {
                            target_map.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
        }
        if let Some(req) = map.get("required") {
            merge_required_union(out, req);
        }
        if map.get("additionalProperties").and_then(Value::as_bool) == Some(false) {
            all_additional_false = true;
        }
        for (key, val) in map {
            if matches!(
                key.as_str(),
                "description" | "properties" | "required" | "additionalProperties" | "type"
            ) {
                continue;
            }
            out.entry(key.clone()).or_insert_with(|| val.clone());
        }
    }

    if has_object {
        out.entry("type").or_insert_with(|| json!("object"));
    } else if !out.contains_key("type")
        && let Some(first_ty) = items
            .iter()
            .filter_map(|v| v.get("type").and_then(Value::as_str))
            .next()
    {
        out.insert("type".into(), Value::String(first_ty.to_owned()));
    }
    if all_additional_false {
        out.insert("additionalProperties".into(), Value::Bool(false));
    }
}

fn flatten_union(
    mut base: Map<String, Value>,
    variants: &[Value],
    exclusive: bool,
) -> Map<String, Value> {
    if variants.is_empty() {
        return base;
    }

    // 情况 1：外层已声明 `properties`（如顶层 `oneOf: [{required:[...]}, ...]` 表达字段互斥）。
    let base_has_properties = base
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    if base_has_properties && variants.iter().all(is_object_or_constraint) {
        return flatten_constraint_union(base, variants, exclusive);
    }

    // 拆出纯 `null` 分支。
    let mut non_null: Vec<&Value> = Vec::new();
    let mut has_null = false;
    for variant in variants {
        if is_null_schema(variant) {
            has_null = true;
        } else {
            non_null.push(variant);
        }
    }

    // 情况 2：全为 null 分支。
    if non_null.is_empty() {
        base.entry("type").or_insert_with(|| json!("string"));
        append_description(&mut base, "Must be null.");
        return base;
    }

    // 情况 3：Nullable 联合（去掉 null 后仅剩单一有效分支）。
    if non_null.len() == 1 {
        let mut out = merge_outer_into_branch(base, non_null[0]);
        if has_null {
            append_description(&mut out, "Nullable.");
        }
        return out;
    }

    // 情况 4：全部非 null 分支是同类型枚举/常量。
    if let Some(mut enum_merged) = try_merge_enum_variants(&non_null) {
        apply_outer_metadata(&base, &mut enum_merged);
        if has_null {
            append_description(&mut enum_merged, "Nullable.");
        }
        return enum_merged;
    }

    // 情况 5：全部非 null 分支均为对象（典型判别联合或多形态对象）。
    if non_null.iter().all(|v| is_object_variant(v)) {
        let mut out = flatten_object_variants(base, &non_null, exclusive);
        if has_null {
            append_description(&mut out, "Nullable.");
        }
        return out;
    }

    // 情况 6：异构联合（例如 string | integer 或 string | {task: string}）。
    let representative = pick_representative_variant(&non_null);
    let mut out = merge_outer_into_branch(base, representative);
    let mut forms: Vec<String> = non_null.iter().map(|v| short_type_label(v)).collect();
    if has_null {
        forms.push("null".into());
    }
    append_description(&mut out, &format!("Accepted forms: {}.", forms.join(" | ")));
    out
}

fn flatten_constraint_union(
    mut base: Map<String, Value>,
    variants: &[Value],
    exclusive: bool,
) -> Map<String, Value> {
    let mut summaries = Vec::with_capacity(variants.len());
    for variant in variants {
        let Some(map) = variant.as_object() else {
            continue;
        };
        // 若分支额外声明了 properties，也合并进来以免丢字段。
        if let Some(Value::Object(extra_props)) = map.get("properties") {
            let target = base
                .entry("properties")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(target_map) = target {
                for (k, v) in extra_props {
                    match target_map.get(k) {
                        Some(existing) => {
                            let merged = merge_property_schema(existing, v);
                            target_map.insert(k.clone(), merged);
                        }
                        None => {
                            target_map.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
        }
        if let Some(summary) = summarize_object_variant(map) {
            summaries.push(summary);
        }
    }
    base.entry("type").or_insert_with(|| json!("object"));
    if !summaries.is_empty() {
        let label = if exclusive {
            "Requires one of"
        } else {
            "Requires at least one of"
        };
        append_description(&mut base, &format!("{label}: {}.", summaries.join(" | ")));
    }
    base
}

fn flatten_object_variants(
    mut base: Map<String, Value>,
    variants: &[&Value],
    exclusive: bool,
) -> Map<String, Value> {
    let mut merged_props: BTreeMap<String, Value> = BTreeMap::new();
    if let Some(Value::Object(existing)) = base.remove("properties") {
        for (k, v) in existing {
            merged_props.insert(k, v);
        }
    }

    let mut common_required: Option<BTreeSet<String>> = None;
    let mut all_additional_false = true;
    let mut summaries: Vec<String> = Vec::with_capacity(variants.len());

    for variant in variants {
        let Some(map) = variant.as_object() else {
            continue;
        };
        if map.get("additionalProperties").and_then(Value::as_bool) != Some(false) {
            all_additional_false = false;
        }
        if let Some(Value::Object(props)) = map.get("properties") {
            for (k, v) in props {
                match merged_props.get(k) {
                    Some(existing) => {
                        let combined = merge_property_schema(existing, v);
                        merged_props.insert(k.clone(), combined);
                    }
                    None => {
                        merged_props.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        let branch_req: BTreeSet<String> = map
            .get("required")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        common_required = Some(match common_required {
            None => branch_req,
            Some(existing) => existing.intersection(&branch_req).cloned().collect(),
        });
        if let Some(summary) = summarize_object_variant(map) {
            summaries.push(summary);
        }
    }

    base.insert("type".into(), json!("object"));
    if !merged_props.is_empty() {
        let props_map: Map<String, Value> = merged_props.into_iter().collect();
        base.insert("properties".into(), Value::Object(props_map));
    }
    // 合并外层原有 required 与分支公共 required。
    let mut final_required: BTreeSet<String> = base
        .get("required")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if let Some(common) = common_required {
        final_required.extend(common);
    }
    if !final_required.is_empty() {
        base.insert(
            "required".into(),
            Value::Array(final_required.into_iter().map(Value::String).collect()),
        );
    }
    if all_additional_false {
        base.insert("additionalProperties".into(), Value::Bool(false));
    }
    if !summaries.is_empty() {
        let label = if exclusive {
            "Variants (one of)"
        } else {
            "Variants"
        };
        append_description(&mut base, &format!("{label}: {}.", summaries.join(" | ")));
    }
    base
}

fn summarize_object_variant(map: &Map<String, Value>) -> Option<String> {
    let mut tags: Vec<String> = Vec::new();
    let mut tag_keys: BTreeSet<&str> = BTreeSet::new();
    if let Some(Value::Object(props)) = map.get("properties") {
        // 收集确定性的单值判别字段（如 `op: {enum: ["replace"]}`）。
        let mut sorted: Vec<(&String, &Value)> = props.iter().collect();
        sorted.sort_unstable_by_key(|(k, _)| *k);
        for (name, schema) in sorted {
            if let Some(single) = single_enum_value(schema) {
                tags.push(format!("{name}={single}"));
                tag_keys.insert(name.as_str());
            }
        }
    }
    let req: Vec<&str> = map
        .get("required")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .filter(|k| !tag_keys.contains(k))
                .collect()
        })
        .unwrap_or_default();

    if !tags.is_empty() {
        if req.is_empty() {
            return Some(format!("{{{}}}", tags.join(", ")));
        }
        return Some(format!(
            "{{{}: requires {}}}",
            tags.join(", "),
            req.join(", ")
        ));
    }
    if !req.is_empty() {
        return Some(format!("({})", req.join(", ")));
    }
    if let Some(Value::Object(props)) = map.get("properties")
        && !props.is_empty()
    {
        let mut names: Vec<&str> = props.keys().map(String::as_str).collect();
        names.sort_unstable();
        return Some(format!("{{{}}}", names.join(", ")));
    }
    None
}

fn single_enum_value(schema: &Value) -> Option<String> {
    let values = schema.get("enum").and_then(Value::as_array)?;
    if values.len() != 1 {
        return None;
    }
    Some(match &values[0] {
        Value::String(s) => format!("\"{s}\""),
        other => other.to_string(),
    })
}

fn try_merge_enum_variants(variants: &[&Value]) -> Option<Map<String, Value>> {
    let mut common_type: Option<&str> = None;
    let mut values: Vec<Value> = Vec::new();
    for variant in variants {
        let map = variant.as_object()?;
        let arr = map.get("enum").and_then(Value::as_array)?;
        if arr.is_empty() {
            return None;
        }
        let ty = map.get("type").and_then(Value::as_str)?;
        match common_type {
            None => common_type = Some(ty),
            Some(existing) if existing != ty => return None,
            _ => {}
        }
        for item in arr {
            if !values.contains(item) {
                values.push(item.clone());
            }
        }
    }
    let mut out = Map::new();
    out.insert("type".into(), Value::String(common_type?.to_owned()));
    out.insert("enum".into(), Value::Array(values));
    Some(out)
}

fn merge_property_schema(left: &Value, right: &Value) -> Value {
    if left == right {
        return left.clone();
    }
    let (Some(lm), Some(rm)) = (left.as_object(), right.as_object()) else {
        return left.clone();
    };
    let mut out = lm.clone();
    let lt = lm.get("type").and_then(Value::as_str);
    let rt = rm.get("type").and_then(Value::as_str);

    // 合并同名属性的 enum 值。
    if let (Some(Value::Array(le)), Some(Value::Array(re))) = (lm.get("enum"), rm.get("enum")) {
        let mut combined = le.clone();
        for item in re {
            if !combined.contains(item) {
                combined.push(item.clone());
            }
        }
        out.insert("enum".into(), Value::Array(combined));
    } else if lm.contains_key("enum") != rm.contains_key("enum") {
        // 一侧限制 enum、另一侧放宽为自由值时，放宽以避免误拦截合法分支。
        out.remove("enum");
    }

    // 同为 object 时递归合并子 properties。
    if let (Some(Value::Object(lp)), Some(Value::Object(rp))) =
        (lm.get("properties"), rm.get("properties"))
    {
        let mut props = lp.clone();
        for (k, v) in rp {
            match props.get(k) {
                Some(existing) => {
                    props.insert(k.clone(), merge_property_schema(existing, v));
                }
                None => {
                    props.insert(k.clone(), v.clone());
                }
            }
        }
        out.insert("properties".into(), Value::Object(props));
    }

    // 处理类型差异。
    if lt != rt {
        match (lt, rt) {
            (Some("integer"), Some("number")) | (Some("number"), Some("integer")) => {
                out.insert("type".into(), json!("number"));
            }
            (Some(a), Some(b)) => {
                let primary = if a == "string" || b == "string" {
                    "string"
                } else {
                    a
                };
                out.insert("type".into(), Value::String(primary.to_owned()));
                append_description(&mut out, &format!("Accepted types: {a} | {b}."));
            }
            (None, Some(b)) => {
                out.insert("type".into(), Value::String(b.to_owned()));
            }
            _ => {}
        }
    }

    // 合并非重复的 description。
    if let Some(rd) = rm.get("description").and_then(Value::as_str) {
        append_description(&mut out, rd);
    }

    Value::Object(out)
}

fn merge_outer_into_branch(base: Map<String, Value>, branch: &Value) -> Map<String, Value> {
    let mut out = branch.as_object().cloned().unwrap_or_default();
    apply_outer_metadata(&base, &mut out);
    out
}

fn apply_outer_metadata(outer: &Map<String, Value>, target: &mut Map<String, Value>) {
    if let Some(outer_desc) = outer.get("description").and_then(Value::as_str) {
        let existing = target
            .remove("description")
            .and_then(|v| v.as_str().map(str::to_owned));
        target.insert("description".into(), Value::String(outer_desc.to_owned()));
        if let Some(existing) = existing {
            append_description(target, &existing);
        }
    }
    for key in ["default", "title"] {
        if let Some(val) = outer.get(key) {
            target.entry(key).or_insert_with(|| val.clone());
        }
    }
}

fn merge_required_union(target: &mut Map<String, Value>, incoming: &Value) {
    let Some(incoming_arr) = incoming.as_array() else {
        return;
    };
    let mut set: BTreeSet<String> = target
        .get("required")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    for item in incoming_arr {
        if let Some(name) = item.as_str() {
            set.insert(name.to_owned());
        }
    }
    if !set.is_empty() {
        target.insert(
            "required".into(),
            Value::Array(set.into_iter().map(Value::String).collect()),
        );
    }
}

fn is_null_schema(value: &Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    map.get("type").and_then(Value::as_str) == Some("null")
        || (map.get("description").and_then(Value::as_str) == Some("Must be null.")
            && !map.contains_key("properties")
            && !map.contains_key("enum"))
}

fn is_object_variant(value: &Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    map.get("type").and_then(Value::as_str) == Some("object") || map.contains_key("properties")
}

fn is_object_or_constraint(value: &Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    is_object_variant(value) || (!map.contains_key("type") && map.contains_key("required"))
}

fn pick_representative_variant<'a>(variants: &[&'a Value]) -> &'a Value {
    if let Some(str_branch) = variants
        .iter()
        .find(|v| v.get("type").and_then(Value::as_str) == Some("string"))
    {
        return str_branch;
    }
    if variants.iter().all(|v| {
        matches!(
            v.get("type").and_then(Value::as_str),
            Some("integer" | "number")
        )
    }) && let Some(num_branch) = variants
        .iter()
        .find(|v| v.get("type").and_then(Value::as_str) == Some("number"))
    {
        return num_branch;
    }
    variants[0]
}

fn short_type_label(value: &Value) -> String {
    let Some(map) = value.as_object() else {
        return "unknown".into();
    };
    if let Some(Value::Array(vals)) = map.get("enum")
        && !vals.is_empty()
        && vals.len() <= 4
    {
        return vals
            .iter()
            .map(|v| match v {
                Value::String(s) => format!("\"{s}\""),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join("|");
    }
    match map.get("type").and_then(Value::as_str) {
        Some("object") => {
            if let Some(Value::Object(props)) = map.get("properties")
                && !props.is_empty()
            {
                let mut keys: Vec<&str> = props.keys().map(String::as_str).collect();
                keys.sort_unstable();
                return format!("object{{{}}}", keys.join(", "));
            }
            "object".into()
        }
        Some("array") => match map.get("items") {
            Some(items) => format!("array<{}>", short_type_label(items)),
            None => "array".into(),
        },
        Some(other) => other.to_owned(),
        None => "object".into(),
    }
}

fn json_scalar_type(val: &Value) -> Option<&'static str> {
    match val {
        Value::String(_) => Some("string"),
        Value::Bool(_) => Some("boolean"),
        Value::Number(n) if n.is_i64() || n.is_u64() => Some("integer"),
        Value::Number(_) => Some("number"),
        Value::Array(_) => Some("array"),
        Value::Object(_) => Some("object"),
        Value::Null => None,
    }
}

fn append_description(obj: &mut Map<String, Value>, note: &str) {
    let note = note.trim();
    if note.is_empty() {
        return;
    }
    match obj.get("description").and_then(Value::as_str) {
        Some(existing) if existing.contains(note) => {}
        Some(existing) if !existing.trim().is_empty() => {
            let trimmed = existing.trim_end();
            let sep = if trimmed.ends_with(['.', '!', '?']) {
                " "
            } else {
                ". "
            };
            obj.insert(
                "description".into(),
                Value::String(format!("{trimmed}{sep}{note}")),
            );
        }
        _ => {
            obj.insert("description".into(), Value::String(note.to_owned()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_forbidden_keyword(value: &Value, inside_properties_map: bool) -> bool {
        match value {
            Value::Object(map) => {
                if inside_properties_map {
                    return map.values().any(|v| has_forbidden_keyword(v, false));
                }
                for (key, val) in map {
                    if matches!(
                        key.as_str(),
                        "anyOf" | "oneOf" | "allOf" | "const" | "$ref" | "$defs" | "definitions"
                    ) {
                        return true;
                    }
                    if key == "type" && val.is_array() {
                        return true;
                    }
                    let next_props = matches!(key.as_str(), "properties" | "patternProperties");
                    if has_forbidden_keyword(val, next_props) {
                        return true;
                    }
                }
                false
            }
            Value::Array(items) => items.iter().any(|v| has_forbidden_keyword(v, false)),
            _ => false,
        }
    }

    #[test]
    fn flattens_discriminated_union_and_synthesizes_branch_description() {
        let schema = json!({
            "type": "object",
            "properties": {
                "edits": {
                    "type": "array",
                    "items": {
                        "anyOf": [
                            {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["op", "from", "to", "text"],
                                "properties": {
                                    "op": {"type": "string", "enum": ["replace"]},
                                    "from": {"type": "integer"},
                                    "to": {"type": "integer"},
                                    "text": {"type": "string"}
                                }
                            },
                            {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["op", "after", "text"],
                                "properties": {
                                    "op": {"type": "string", "enum": ["insert"]},
                                    "after": {"type": "integer"},
                                    "text": {"type": "string"}
                                }
                            }
                        ]
                    }
                }
            }
        });
        let flat = flatten_tool_schema(&schema);
        assert!(!has_forbidden_keyword(&flat, false), "{flat}");
        let item = &flat["properties"]["edits"]["items"];
        assert_eq!(item["type"], "object");
        assert_eq!(item["required"], json!(["op", "text"]));
        assert_eq!(item["additionalProperties"], json!(false));
        assert_eq!(
            item["properties"]["op"]["enum"],
            json!(["replace", "insert"])
        );
        let desc = item["description"].as_str().unwrap();
        assert!(desc.contains("op=\"replace\""), "{desc}");
        assert!(desc.contains("op=\"insert\""), "{desc}");
        assert!(desc.contains("after"), "{desc}");
    }

    #[test]
    fn flattens_nullable_ref_const_type_array_and_allof() {
        let schema = json!({
            "type": "object",
            "$defs": {
                "Filter": {
                    "allOf": [
                        {
                            "type": "object",
                            "properties": {"field": {"type": "string"}},
                            "required": ["field"]
                        },
                        {
                            "type": "object",
                            "properties": {
                                "mode": {"anyOf": [{"const": "exact"}, {"const": "prefix"}]},
                                "tag": {"anyOf": [{"type": "string"}, {"type": "null"}]}
                            }
                        }
                    ]
                },
                "Node": {
                    "type": "object",
                    "properties": {
                        "name": {"type": ["string", "null"]},
                        "next": {"$ref": "#/$defs/Node"}
                    }
                }
            },
            "properties": {
                "filter": {"$ref": "#/$defs/Filter", "description": "Query filter"},
                "tree": {"$ref": "#/$defs/Node"},
                "anyOf": {"type": "string", "description": "Literal user field named anyOf"}
            }
        });
        let flat = flatten_tool_schema(&schema);
        assert!(!has_forbidden_keyword(&flat, false), "{flat}");

        let filter = &flat["properties"]["filter"];
        assert_eq!(filter["type"], "object");
        assert_eq!(filter["required"], json!(["field"]));
        assert_eq!(filter["properties"]["mode"]["enum"], json!(["exact", "prefix"]));
        assert_eq!(filter["properties"]["tag"]["type"], "string");
        assert!(
            filter["properties"]["tag"]["description"]
                .as_str()
                .unwrap()
                .contains("Nullable")
        );
        assert!(
            filter["description"]
                .as_str()
                .unwrap()
                .starts_with("Query filter")
        );

        let tree = &flat["properties"]["tree"];
        assert_eq!(tree["properties"]["name"]["type"], "string");
        assert_eq!(tree["properties"]["next"]["type"], "object");
        assert!(
            tree["properties"]["next"]["description"]
                .as_str()
                .unwrap()
                .contains("Recursive")
        );

        // 名为 `anyOf` 的用户参数名绝不能被误删。
        assert_eq!(flat["properties"]["anyOf"]["type"], "string");
    }

    #[test]
    fn flattens_top_level_constraint_oneof_like_spawn_agent() {
        let schema = json!({
            "type": "object",
            "properties": {
                "task": {"type": "string"},
                "role": {"type": "string"},
                "tasks": {"type": "array", "items": {"type": "string"}}
            },
            "additionalProperties": false,
            "oneOf": [{"required": ["task", "role"]}, {"required": ["tasks"]}]
        });
        let flat = flatten_tool_schema(&schema);
        assert!(!has_forbidden_keyword(&flat, false), "{flat}");
        assert!(flat["properties"]["task"].is_object());
        assert!(flat["properties"]["tasks"].is_object());
        let desc = flat["description"].as_str().unwrap();
        assert!(desc.contains("(task, role) | (tasks)"), "{desc}");
    }

    #[test]
    fn flattens_heterogeneous_union_without_losing_accepted_forms() {
        let schema = json!({
            "type": "object",
            "properties": {
                "item": {
                    "oneOf": [
                        {"type": "string"},
                        {"type": "object", "properties": {"task": {"type": "string"}}, "required": ["task"]}
                    ]
                }
            }
        });
        let flat = flatten_tool_schema(&schema);
        assert!(!has_forbidden_keyword(&flat, false), "{flat}");
        let item = &flat["properties"]["item"];
        assert_eq!(item["type"], "string");
        let desc = item["description"].as_str().unwrap();
        assert!(desc.contains("string | object{task}"), "{desc}");
    }

    #[test]
    fn dialect_applies_across_all_four_protocol_codecs() {
        use crate::codec::inspect_request;
        use crate::config::{Protocol, WireConfig};
        use crate::types::{ChatRequest, Message, ToolDef};

        let union_schema = json!({
            "type": "object",
            "properties": {
                "filter": {"anyOf": [{"type": "string"}, {"type": "null"}]}
            },
            "oneOf": [{"required": ["filter"]}, {"required": []}]
        });
        let req = ChatRequest {
            messages: vec![Message::user_text("hi")],
            tools: vec![ToolDef::new("mcp_query", union_schema)],
            max_output_tokens: Some(1024),
            ..Default::default()
        };

        for protocol in [
            Protocol::OpenAiChat,
            Protocol::OpenAiResponses,
            Protocol::AnthropicMessages,
            Protocol::GeminiGenerateContent,
        ] {
            let mut cfg = LlmConfig {
                protocol,
                base_url: "https://example.invalid/v1".into(),
                model: "test-model".into(),
                ..Default::default()
            };
            let standard = inspect_request(&cfg, &req, false).expect("standard 编码应成功");
            let standard_text = standard.body.to_string();
            assert!(
                standard_text.contains("\"anyOf\""),
                "{protocol:?} Standard 模式应保留原始 anyOf"
            );

            cfg.wire = WireConfig {
                tool_schema_dialect: ToolSchemaDialect::FlattenUnions,
                ..Default::default()
            };
            let flattened = inspect_request(&cfg, &req, false).expect("flatten 编码应成功");
            let tool_schema = match protocol {
                Protocol::OpenAiChat => &flattened.body["tools"][0]["function"]["parameters"],
                Protocol::OpenAiResponses => &flattened.body["tools"][0]["parameters"],
                Protocol::AnthropicMessages => &flattened.body["tools"][0]["input_schema"],
                Protocol::GeminiGenerateContent => {
                    &flattened.body["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"]
                }
            };
            assert!(
                !has_forbidden_keyword(tool_schema, false),
                "{protocol:?} FlattenUnions 模式不得残留联合关键字：{tool_schema}"
            );
            assert_eq!(tool_schema["properties"]["filter"]["type"], "string");
        }
    }
}
