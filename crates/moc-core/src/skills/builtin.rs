//! 会话按能力与角色提供内置技能，不污染项目级发现结果。
//!
//! 仅在启用对应能力的顶层 WebUI 会话注入 `<skills>` 目录，随 `skill` 工具按需展开完整编写契约；
//! TUI、子代理及在 `web.toml` 中关闭对应开关的会话保持零泄漏。

use std::path::{Path, PathBuf};

use super::{SkillIndex, SkillMeta};

pub const GENERATIVE_UI_NAME: &str = "generative-ui";
pub const GENERATIVE_UI_DESCRIPTION: &str = "Render rich interactive HTML/CSS/JS widgets, UI mockups, data visualizations, calculators, and live demos inline in WebUI";
pub const GENERATIVE_UI_WHEN_TO_USE: &str = "when an interactive control, UI mockup/comparison, live simulation, calculator, or data visualization communicates better than prose/tables/mermaid, or when the user asks for an interactive visual preview";

pub const VECTOR_SKETCH_NAME: &str = "vector-sketch";

pub const IMAGE_GEN_NAME: &str = "image-gen";

const VECTOR_SKETCH_SKILL_MD: &str = include_str!("builtin/vector-sketch/SKILL.md");
const VECTOR_SKETCH_BUNDLE: &[(&str, &str)] = &[
    ("SKILL.md", VECTOR_SKETCH_SKILL_MD),
    (
        "references/patterns.md",
        include_str!("builtin/vector-sketch/references/patterns.md"),
    ),
    (
        "references/excalidraw-v2.md",
        include_str!("builtin/vector-sketch/references/excalidraw-v2.md"),
    ),
];

const IMAGE_GEN_SKILL_MD: &str = include_str!("builtin/image-gen/SKILL.md");
const IMAGE_GEN_BUNDLE: &[(&str, &str)] = &[
    ("SKILL.md", IMAGE_GEN_SKILL_MD),
    (
        "references/prompting.md",
        include_str!("builtin/image-gen/references/prompting.md"),
    ),
    (
        "references/sample-prompts.md",
        include_str!("builtin/image-gen/references/sample-prompts.md"),
    ),
];

pub const GENERATIVE_UI_BODY: &str = include_str!("builtin/generative-ui/guide.md");

fn skill_markdown(name: &str, description: &str, when_to_use: &str, body: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: |\n  {description}\nwhen-to-use: |\n  {when_to_use}\n---\n{body}"
    )
}

fn materialize_markdown(home: &Path, name: &str, skill_md: &str) -> PathBuf {
    materialize_bundle(home, name, &[("SKILL.md", skill_md)])
}

/// 幂等物化含多文件（如 `SKILL.md` 与 `references/*.md`）的内置 skill 目录；单文件内容未变时不重复写盘。
fn materialize_bundle(home: &Path, name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = home.join("builtin-skills").join(name);
    for (relative, content) in files {
        let path = dir.join(relative);
        let needs_write = std::fs::read_to_string(&path)
            .map(|existing| existing != *content)
            .unwrap_or(true);
        if needs_write
            && let Some(parent) = path.parent()
            && std::fs::create_dir_all(parent).is_ok()
        {
            let _ = std::fs::write(&path, content);
        }
    }
    dir
}

/// 内置正文编入二进制；路径只供资源查看，系统契约不从可编辑的磁盘副本读取。
fn swarm_source(name: &str) -> Option<&'static str> {
    Some(match name {
        "swarm" => include_str!("builtin/swarm/SKILL.md"),
        "swarm-pane" => include_str!("builtin/swarm-pane/SKILL.md"),
        "swarm-monitor" => include_str!("builtin/swarm-monitor/SKILL.md"),
        _ => return None,
    })
}

pub(crate) fn swarm_skill(skill: &SkillMeta) -> bool {
    skill.source == "builtin" && swarm_source(&skill.name).is_some()
}

pub(crate) fn inject_swarm(index: &mut SkillIndex, home: &Path, role: crate::swarm::Role) {
    for &name in role.skills() {
        let md = swarm_source(name).expect("内置蜂群技能已登记");
        let parsed = super::frontmatter::parse(md).expect("内置技能格式有效");
        index.insert_builtin(SkillMeta {
            name: name.into(),
            description: parsed.frontmatter.description.expect("内置技能有描述"),
            when_to_use: None,
            globs: Vec::new(),
            model_invocable: parsed.frontmatter.disable_model_invocation != Some(true),
            base_dir: materialize_markdown(home, name, md),
            source: "builtin".into(),
        });
        index.swarm_instructions.push_str(&format!(
            "<skill_content name=\"{name}\">\n{}\n</skill_content>\n",
            parsed.body.trim()
        ));
    }
}

/// 注入 `generative-ui` 内置 skill。
pub fn inject_generative_ui(index: &mut SkillIndex, home: &Path) {
    index.insert_builtin(SkillMeta {
        name: GENERATIVE_UI_NAME.into(),
        description: GENERATIVE_UI_DESCRIPTION.into(),
        when_to_use: Some(GENERATIVE_UI_WHEN_TO_USE.into()),
        globs: Vec::new(),
        model_invocable: true,
        base_dir: materialize_bundle(
            home,
            GENERATIVE_UI_NAME,
            &[
                (
                    "SKILL.md",
                    &skill_markdown(
                        GENERATIVE_UI_NAME,
                        GENERATIVE_UI_DESCRIPTION,
                        GENERATIVE_UI_WHEN_TO_USE,
                        GENERATIVE_UI_BODY,
                    ),
                ),
                (
                    "references/controls.md",
                    include_str!("builtin/generative-ui/controls.md"),
                ),
            ],
        ),
        source: "builtin".into(),
    });
}

/// 注入 `vector-sketch` 内置 skill，并物化 `references/patterns.md` 与 `references/excalidraw-v2.md` 供按需读取。
pub fn inject_vector_sketch(index: &mut SkillIndex, home: &Path) {
    let parsed =
        super::frontmatter::parse(VECTOR_SKETCH_SKILL_MD).expect("内置 vector-sketch 技能格式有效");
    index.insert_builtin(SkillMeta {
        name: VECTOR_SKETCH_NAME.into(),
        description: parsed
            .frontmatter
            .description
            .expect("内置 vector-sketch 技能有描述"),
        when_to_use: parsed.frontmatter.when_to_use,
        globs: Vec::new(),
        model_invocable: parsed.frontmatter.disable_model_invocation != Some(true),
        base_dir: materialize_bundle(home, VECTOR_SKETCH_NAME, VECTOR_SKETCH_BUNDLE),
        source: "builtin".into(),
    });
}

/// 注入 `image-gen` 内置 skill（仅在 `[models.roles].image_gen` 显式启用生图模型时调用），
/// 同时物化 `references/prompting.md` 与 `references/sample-prompts.md` 供按需渐进式读取。
pub fn inject_image_gen(index: &mut SkillIndex, home: &Path) {
    let parsed =
        super::frontmatter::parse(IMAGE_GEN_SKILL_MD).expect("内置 image-gen 技能格式有效");
    index.insert_builtin(SkillMeta {
        name: IMAGE_GEN_NAME.into(),
        description: parsed
            .frontmatter
            .description
            .expect("内置 image-gen 技能有描述"),
        when_to_use: parsed.frontmatter.when_to_use,
        globs: Vec::new(),
        model_invocable: parsed.frontmatter.disable_model_invocation != Some(true),
        base_dir: materialize_bundle(home, IMAGE_GEN_NAME, IMAGE_GEN_BUNDLE),
        source: "builtin".into(),
    });
}
