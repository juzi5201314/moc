//! SKILL.md frontmatter 解析：agentskills.io 规范字段 + 社区扩展字段。
//!
//! 解码刻意宽松：坏 YAML 或缺失必填字段交由上层决定跳过并告警，
//! 不在本层 `deny_unknown_fields`——社区 skill 常带各家扩展键。

use moc_i18n::t;
use std::collections::BTreeMap;

use serde::Deserialize;

/// frontmatter 结构。`name` / `description` 的必填性由上层校验。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SkillFrontmatter {
    /// 规范要求与目录名一致；不一致时告警但加载。
    pub name: Option<String>,
    /// 规范必填（1-1024 字符）；缺失时跳过该 skill。
    pub description: Option<String>,
    pub license: Option<String>,
    /// 环境要求说明；仅作元数据保留。
    pub compatibility: Option<String>,
    /// 任意 string→string 扩展元数据；标量值自动字符串化，其他形态忽略。
    #[serde(default, deserialize_with = "stringify_metadata")]
    pub metadata: BTreeMap<String, String>,
    /// Experimental：空格分隔的工具授权清单；记录但不强制。
    #[serde(alias = "allowed-tools")]
    pub allowed_tools: Option<String>,
    /// Claude 风格触发提示；拼入目录行。
    #[serde(alias = "when-to-use")]
    pub when_to_use: Option<String>,
    /// Cursor 风格文件相关性（`paths` 别名等价）。
    #[serde(alias = "paths")]
    pub globs: Option<StringList>,
    #[serde(alias = "enabled")]
    pub enabled: Option<bool>,
    /// 不暴露给模型；用户显式 `/skill:` 调用不受影响。
    #[serde(alias = "disable-model-invocation")]
    pub disable_model_invocation: Option<bool>,
}

/// 单串或串列表（社区写法两种都常见）。
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StringList {
    One(String),
    Many(Vec<String>),
}

struct MetadataScalar(Option<String>);

impl<'de> Deserialize<'de> for MetadataScalar {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = MetadataScalar;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("YAML 标量或可忽略值")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(MetadataScalar(Some(value.to_string())))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(MetadataScalar(Some(value.to_string())))
            }

            fn visit_i128<E>(self, value: i128) -> Result<Self::Value, E> {
                Ok(MetadataScalar(Some(value.to_string())))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(MetadataScalar(Some(value.to_string())))
            }

            fn visit_u128<E>(self, value: u128) -> Result<Self::Value, E> {
                Ok(MetadataScalar(Some(value.to_string())))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
                Ok(MetadataScalar(Some(value.to_string())))
            }

            fn visit_char<E>(self, value: char) -> Result<Self::Value, E> {
                Ok(MetadataScalar(Some(value.to_string())))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(MetadataScalar(Some(value.to_owned())))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(MetadataScalar(Some(value)))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(MetadataScalar(None))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(MetadataScalar(None))
            }

            fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                MetadataScalar::deserialize(deserializer)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(MetadataScalar(None))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(MetadataScalar(None))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// 规范要求 metadata 是 string→string 映射；YAML 来源里标量会被字符串化，
/// 复合值（列表/嵌套映射）与 null 丢弃该键而不让整个 frontmatter 失败。
fn stringify_metadata<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: BTreeMap<String, MetadataScalar> = BTreeMap::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .filter_map(|(key, value)| value.0.map(|text| (key, text)))
        .collect())
}

impl StringList {
    pub(crate) fn into_vec(self) -> Vec<String> {
        match self {
            StringList::One(value) => vec![value],
            StringList::Many(values) => values,
        }
    }
}

/// frontmatter 解析结果：元数据 + 去掉 frontmatter 的正文。
#[derive(Debug, Clone)]
pub struct ParsedSkill {
    pub frontmatter: SkillFrontmatter,
    pub body: String,
}

#[derive(Debug)]
pub struct FrontmatterError(pub String);

impl std::fmt::Display for FrontmatterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}",
            t!("core.err.frontmatter_invalid", detail = &self.0)
        )
    }
}

impl std::error::Error for FrontmatterError {}

/// 解析 SKILL.md 文本。
///
/// frontmatter 形态为文件头 `---` 行 + YAML + `---` 行；没有 frontmatter 时
/// 视为元数据全空（上层按缺 description 跳过）。
pub fn parse(text: &str) -> Result<ParsedSkill, FrontmatterError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return Ok(ParsedSkill {
            frontmatter: SkillFrontmatter::default(),
            body: text.to_owned(),
        });
    };
    let (yaml, body) = match rest.find("\n---") {
        Some(position) => {
            let yaml = &rest[..position];
            let after = &rest[position + 1 + 3..];
            // 闭合行可能是 "---" 或 "---\r"；吃掉紧随的换行。
            let after = after
                .strip_prefix('\r')
                .and_then(|tail| tail.strip_prefix('\n'))
                .unwrap_or_else(|| after.strip_prefix('\n').unwrap_or(after));
            (yaml, after)
        }
        None => {
            return Err(FrontmatterError(
                t!("core.err.frontmatter_unclosed").into_owned(),
            ));
        }
    };
    let frontmatter: SkillFrontmatter = serde_saphyr::from_str(yaml).map_err(|error| {
        FrontmatterError(t!("core.err.frontmatter_yaml", error = error).into_owned())
    })?;
    Ok(ParsedSkill {
        frontmatter,
        body: body.to_owned(),
    })
}

impl SkillFrontmatter {
    /// 归一化 globs（`globs` / `paths`，单串或列表）。
    pub fn glob_list(&self) -> Vec<String> {
        self.globs
            .as_ref()
            .map(|list| list.clone().into_vec())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spec_fields_and_extensions() {
        let text = "---\nname: pdf-report\ndescription: 生成 PDF 报告\nlicense: MIT\ncompatibility: 需要 typst\nmetadata:\n  author: soeur\n  version: \"2\"\nallowed-tools: \"Bash(typst:*) Read\"\nwhen_to_use: 用户要求生成 PDF 时\nglobs:\n  - \"*.md\"\ndisable-model-invocation: true\n---\n# 正文\n指令内容。";
        let parsed = parse(text).unwrap();
        assert_eq!(parsed.frontmatter.name.as_deref(), Some("pdf-report"));
        assert_eq!(
            parsed.frontmatter.description.as_deref(),
            Some("生成 PDF 报告")
        );
        assert_eq!(
            parsed
                .frontmatter
                .metadata
                .get("author")
                .map(String::as_str),
            Some("soeur")
        );
        assert_eq!(
            parsed.frontmatter.when_to_use.as_deref(),
            Some("用户要求生成 PDF 时")
        );
        assert_eq!(parsed.frontmatter.glob_list(), vec!["*.md".to_owned()]);
        assert_eq!(parsed.frontmatter.disable_model_invocation, Some(true));
        assert_eq!(parsed.body, "# 正文\n指令内容。");
    }

    #[test]
    fn missing_frontmatter_yields_empty_metadata() {
        let parsed = parse("# 纯正文\n没有 frontmatter").unwrap();
        assert!(parsed.frontmatter.name.is_none());
        assert_eq!(parsed.body, "# 纯正文\n没有 frontmatter");
    }

    #[test]
    fn bad_yaml_reports_error() {
        let error = parse("---\nname: [未闭合\n---\n正文").unwrap_err();
        assert!(error.to_string().contains("YAML"));
    }

    #[test]
    fn parses_folded_block_scalar_description() {
        let text = "---\nname: release\ndescription: >-\n  第一行说明，\n  第二行说明。\n---\n正文";
        let parsed = parse(text).unwrap();
        assert_eq!(parsed.frontmatter.name.as_deref(), Some("release"));
        assert_eq!(
            parsed.frontmatter.description.as_deref(),
            Some("第一行说明， 第二行说明。")
        );
        assert_eq!(parsed.body, "正文");
    }

    #[test]
    fn stringifies_scalar_metadata_and_ignores_non_scalars() {
        let text = "---\nname: meta-test\ndescription: 元数据标量与忽略项\nmetadata:\n  author: soeur\n  count: 42\n  negative: -7\n  ratio: 1.5\n  stable: true\n  empty_val: null\n  nested:\n    a: 1\n    b: two\n  tags:\n    - one\n    - two\n---\n正文";
        let parsed = parse(text).unwrap();
        let meta = &parsed.frontmatter.metadata;
        assert_eq!(meta.get("author").map(String::as_str), Some("soeur"));
        assert_eq!(meta.get("count").map(String::as_str), Some("42"));
        assert_eq!(meta.get("negative").map(String::as_str), Some("-7"));
        assert_eq!(meta.get("ratio").map(String::as_str), Some("1.5"));
        assert_eq!(meta.get("stable").map(String::as_str), Some("true"));
        assert!(!meta.contains_key("empty_val"));
        assert!(!meta.contains_key("nested"));
        assert!(!meta.contains_key("tags"));
        assert_eq!(meta.len(), 5);
    }

    #[test]
    fn parses_string_list_single_and_many_with_unknown_keys() {
        let single = "---\nname: single-glob\ndescription: 单值 globs\npaths: \"src/**/*.rs\"\ncustom-vendor-flag: enabled\nvendor-nested:\n  foo: bar\n---\n正文";
        let parsed_single = parse(single).unwrap();
        assert_eq!(
            parsed_single.frontmatter.glob_list(),
            vec!["src/**/*.rs".to_owned()]
        );

        let many = "---\nname: many-globs\ndescription: 列表 globs\nglobs:\n  - \"*.rs\"\n  - \"Cargo.toml\"\nextra_list:\n  - ignored\n---\n正文";
        let parsed_many = parse(many).unwrap();
        assert_eq!(
            parsed_many.frontmatter.glob_list(),
            vec!["*.rs".to_owned(), "Cargo.toml".to_owned()]
        );
    }
}
