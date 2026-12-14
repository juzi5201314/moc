//! `skill` 工具：按需加载单个 skill 的完整说明（渐进式披露第二层）。

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use serde::Deserialize;
use serde_json::Value;

use super::LoadedSkills;
use crate::tools::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, schema};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillArgs {
    name: String,
}

pub struct SkillTool;

impl Tool for SkillTool {
    fn name(&self) -> &str {
        "skill"
    }
    fn description(&self) -> &str {
        "Load a skill named in the `<skills>` catalog; the result carries its SKILL.md body, resource list, and the real skill directory (`dir`) for bundled scripts/assets."
    }
    fn tier(&self) -> Tier {
        Tier::Read
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "skill",
            schema(
                serde_json::json!({
                    "name": {"type": "string", "description": "Name from the `<skills>` catalog"}
                }),
                &["name"],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args: SkillArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            let skill = model_skill(&ctx.skills, &args.name)?;
            load_skill_text(skill, &ctx.loaded_skills).await
        })
    }
}

/// 模型只能加载 `model_invocable` 的 skill；`disable-model-invocation` 的
/// skill 仍可由用户显式加载，但不能经该工具进入上下文。
fn model_skill<'a>(
    skills: &'a super::SkillIndex,
    name: &str,
) -> Result<&'a super::SkillMeta, ToolError> {
    let Some(skill) = skills.get(name) else {
        let available: Vec<&str> = skills
            .list()
            .filter(|skill| skill.model_invocable)
            .map(|skill| skill.name.as_str())
            .take(20)
            .collect();
        let hint = if available.is_empty() {
            "No model-invocable skills are available.".to_owned()
        } else {
            format!("Available: {}", available.join(", "))
        };
        return Err(ToolError::new(
            "E_NOT_FOUND",
            format!("Unknown skill `{name}`. {hint}"),
        ));
    };
    if !skill.model_invocable {
        return Err(ToolError::new(
            "E_SKILL_NOT_INVOCABLE",
            format!(
                "Skill `{name}` does not allow model invocation; only the user can load it explicitly."
            ),
        ));
    }
    Ok(skill)
}

/// 读取并渲染 skill 正文；读取与解析都成功后才会登记为已加载。
async fn load_skill_text(
    skill: &super::SkillMeta,
    loaded: &parking_lot::RwLock<LoadedSkills>,
) -> Result<ToolOutcome, ToolError> {
    // 描述随结果持久化，前端无需重新扫描技能目录，重复加载也保留摘要。
    let mut description = String::with_capacity(skill.description.len());
    for word in skill.description.split_whitespace() {
        if !description.is_empty() {
            description.push(' ');
        }
        description.push_str(word);
    }
    if loaded.read().contains(&skill.name) || super::builtin::swarm_skill(skill) {
        return Ok(ToolOutcome::success(format!(
            "Skill description: {description}\nSkill `{}` is already loaded in this session; its content is still in context.",
            skill.name
        )));
    }
    let text = tokio::fs::read_to_string(skill.skill_file())
        .await
        .map_err(|error| ToolError::new("E_ACCESS", error.to_string()))?;
    let parsed = super::frontmatter::parse(&text)
        .map_err(|error| ToolError::new("E_SKILL", error.to_string()))?;
    let mut output = format!(
        "Skill description: {description}\n<skill_content name=\"{}\" base=\"skill://{}\" dir=\"{}\">\n{}\n</skill_content>",
        skill.name,
        skill.name,
        escape_attr(&skill.base_dir.to_string_lossy()),
        parsed.body.trim()
    );
    let resources = list_resources(&skill.base_dir)
        .into_iter()
        .map(|resource| format!("skill://{}/{}", skill.name, resource))
        .collect::<Vec<_>>();
    if !resources.is_empty() {
        output.push_str(&format!(
            "\n\nResources bundled with this skill (use read to inspect):\n{}",
            resources.join("\n")
        ));
    }
    loaded.write().insert(skill.name.clone());
    Ok(ToolOutcome::success(output))
}

/// 把自由文本转义成 XML 双引号属性值；skill 目录可能含 `&`、引号等字符。
fn escape_attr(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '"' => escaped.push_str("&quot;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// 列出 skill 目录一级条目（SKILL.md 本体除外），按名称排序。
fn list_resources(base_dir: &std::path::Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(base_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == "SKILL.md" || name.starts_with('.') {
                return None;
            }
            let is_dir = entry.file_type().ok().map(|t| t.is_dir()).unwrap_or(false);
            Some(if is_dir { format!("{name}/") } else { name })
        })
        .collect();
    names.sort();
    names
}

/// 供 `/skill:` 用户调用复用的正文渲染（不走工具路径，不做去重）。
pub fn render_for_invocation(
    skills: &super::SkillIndex,
    name: &str,
    loaded: &mut LoadedSkills,
) -> Result<String, String> {
    let Some(skill) = skills.get(name) else {
        return Err(format!("Unknown skill `{name}`"));
    };
    if super::builtin::swarm_skill(skill) {
        return Err(format!(
            "Skill `{name}` cannot be invoked via /skill:. Use /swarm."
        ));
    }
    let text = std::fs::read_to_string(skill.skill_file())
        .map_err(|error| format!("Failed to read skill: {error}"))?;
    let parsed = super::frontmatter::parse(&text).map_err(|error| error.to_string())?;
    loaded.insert(name.to_owned());
    let resources = list_resources(&skill.base_dir)
        .into_iter()
        .map(|resource| format!("skill://{}/{}", skill.name, resource))
        .collect::<Vec<_>>();
    let resources = if resources.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nResources bundled with this skill (use read to inspect):\n{}",
            resources.join("\n")
        )
    };
    Ok(format!(
        "<skill_content name=\"{}\" base=\"skill://{}\" dir=\"{}\">\n{}\n</skill_content>{resources}",
        skill.name,
        skill.name,
        escape_attr(&skill.base_dir.to_string_lossy()),
        parsed.body.trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::{SkillIndex, SkillMeta};
    use crate::tools::ToolOutput;
    use std::collections::HashSet;

    fn meta(name: &str, base_dir: std::path::PathBuf, model_invocable: bool) -> SkillMeta {
        SkillMeta {
            name: name.into(),
            description: "演示".into(),
            when_to_use: None,
            globs: Vec::new(),
            model_invocable,
            base_dir,
            source: "test".into(),
        }
    }

    #[test]
    fn model_invocation_requires_an_invocable_skill() {
        let dir = tempfile::tempdir().unwrap();
        let mut index = SkillIndex::empty();
        for (name, invocable) in [("open", true), ("locked", false)] {
            std::fs::create_dir_all(dir.path().join(name)).unwrap();
            index.insert(meta(name, dir.path().join(name), invocable));
        }
        assert!(model_skill(&index, "open").is_ok());
        assert_eq!(
            model_skill(&index, "locked").unwrap_err().code,
            "E_SKILL_NOT_INVOCABLE"
        );
        let unknown = model_skill(&index, "missing").unwrap_err();
        assert_eq!(unknown.code, "E_NOT_FOUND");
        let listing = unknown.to_string();
        assert!(listing.contains("open") && !listing.contains("locked"));
    }

    #[tokio::test]
    async fn a_failed_skill_read_is_not_recorded_as_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("demo");
        std::fs::create_dir_all(&base).unwrap();
        let mut skill = meta("demo", base.clone(), true);
        skill.description = "检查代码\n  与复用\t边界".into();
        let loaded = parking_lot::RwLock::new(LoadedSkills::default());
        // SKILL.md 缺失时读取失败，不得留下「已加载」记账。
        assert!(load_skill_text(&skill, &loaded).await.is_err());
        assert!(!loaded.read().contains("demo"));
        std::fs::write(
            base.join("SKILL.md"),
            "---\nname: demo\ndescription: 演示\n---\n# 步骤\n照做。",
        )
        .unwrap();
        let first = load_skill_text(&skill, &loaded).await.unwrap();
        let ToolOutput::Text(first_text) = &first.content else {
            panic!("首次加载返回文本");
        };
        assert_eq!(
            first_text.lines().next(),
            Some("Skill description: 检查代码 与复用 边界")
        );
        assert!(first_text.contains(&format!("dir=\"{}\"", escape_attr(&base.to_string_lossy()))));
        assert!(loaded.read().contains("demo"));
        let again = load_skill_text(&skill, &loaded).await.unwrap();
        let ToolOutput::Text(text) = &again.content else {
            panic!("重复加载返回文本提示");
        };
        assert!(text.contains("already loaded"));
        assert_eq!(text.lines().next(), first_text.lines().next());
    }

    #[test]
    fn attribute_values_escape_xml_specials() {
        assert_eq!(escape_attr(r#"a&b"c<d>"#), "a&amp;b&quot;c&lt;d&gt;");
    }

    #[test]
    fn resources_listing_skips_skill_md_and_hidden() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("SKILL.md"), "x").unwrap();
        std::fs::write(dir.path().join("helper.py"), "x").unwrap();
        std::fs::create_dir_all(dir.path().join("references")).unwrap();
        std::fs::write(dir.path().join(".hidden"), "x").unwrap();
        let listed = list_resources(dir.path());
        assert_eq!(
            listed,
            vec!["helper.py".to_owned(), "references/".to_owned()]
        );
    }

    #[test]
    fn invocation_render_strips_frontmatter() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("demo")).unwrap();
        std::fs::write(
            dir.path().join("demo/SKILL.md"),
            "---\nname: demo\ndescription: 演示\n---\n# 步骤\n照做。",
        )
        .unwrap();
        let mut index = SkillIndex::empty();
        index.insert(SkillMeta {
            name: "demo".into(),
            description: "演示".into(),
            when_to_use: None,
            globs: Vec::new(),
            model_invocable: true,
            base_dir: dir.path().join("demo"),
            source: "test".into(),
        });
        let mut loaded: LoadedSkills = HashSet::new();
        let rendered = render_for_invocation(&index, "demo", &mut loaded).unwrap();
        assert!(rendered.starts_with("<skill_content name=\"demo\""));
        assert!(rendered.contains(&format!(
            "dir=\"{}\"",
            escape_attr(&dir.path().join("demo").to_string_lossy())
        )));
        assert!(rendered.contains("# 步骤"));
        assert!(!rendered.contains("description: 演示"));
        assert!(loaded.contains("demo"));
        assert!(render_for_invocation(&index, "missing", &mut loaded).is_err());
    }
}
