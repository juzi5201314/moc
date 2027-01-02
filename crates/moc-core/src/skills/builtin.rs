//! 会话按能力与角色提供内置技能，不污染项目级发现结果。
//!
//! 仅在启用对应能力的顶层 WebUI 会话注入 `<skills>` 目录，随 `skill` 工具按需展开完整编写契约；
//! TUI、子代理及在 `web.toml` 中关闭对应开关的会话保持零泄漏。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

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

struct ParsedBuiltin {
    description: String,
    when_to_use: Option<String>,
    model_invocable: bool,
    instruction_block: String,
}

fn skill_markdown(name: &str, description: &str, when_to_use: &str, body: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: |\n  {description}\nwhen-to-use: |\n  {when_to_use}\n---\n{body}"
    )
}

fn parse_static_builtin(name: &str, md: &str) -> ParsedBuiltin {
    let parsed = super::frontmatter::parse(md).expect("内置技能格式有效");
    ParsedBuiltin {
        description: parsed.frontmatter.description.expect("内置技能有描述"),
        when_to_use: parsed.frontmatter.when_to_use,
        model_invocable: parsed.frontmatter.disable_model_invocation != Some(true),
        instruction_block: format!(
            "<skill_content name=\"{name}\">\n{}\n</skill_content>\n",
            parsed.body.trim()
        ),
    }
}

fn vector_sketch_meta() -> &'static ParsedBuiltin {
    static META: OnceLock<ParsedBuiltin> = OnceLock::new();
    META.get_or_init(|| parse_static_builtin(VECTOR_SKETCH_NAME, VECTOR_SKETCH_SKILL_MD))
}

fn image_gen_meta() -> &'static ParsedBuiltin {
    static META: OnceLock<ParsedBuiltin> = OnceLock::new();
    META.get_or_init(|| parse_static_builtin(IMAGE_GEN_NAME, IMAGE_GEN_SKILL_MD))
}

fn swarm_meta(name: &str) -> Option<&'static ParsedBuiltin> {
    match name {
        "swarm" => {
            static META: OnceLock<ParsedBuiltin> = OnceLock::new();
            Some(META.get_or_init(|| parse_static_builtin("swarm", swarm_source("swarm").unwrap())))
        }
        "swarm-pane" => {
            static META: OnceLock<ParsedBuiltin> = OnceLock::new();
            Some(META.get_or_init(|| {
                parse_static_builtin("swarm-pane", swarm_source("swarm-pane").unwrap())
            }))
        }
        "swarm-monitor" => {
            static META: OnceLock<ParsedBuiltin> = OnceLock::new();
            Some(META.get_or_init(|| {
                parse_static_builtin("swarm-monitor", swarm_source("swarm-monitor").unwrap())
            }))
        }
        _ => None,
    }
}

fn materialized_skills() -> &'static parking_lot::Mutex<HashSet<(PathBuf, &'static str)>> {
    static MATERIALIZED: OnceLock<parking_lot::Mutex<HashSet<(PathBuf, &'static str)>>> =
        OnceLock::new();
    MATERIALIZED.get_or_init(|| parking_lot::Mutex::new(HashSet::new()))
}

fn is_materialized(home: &Path, name: &'static str) -> bool {
    materialized_skills()
        .lock()
        .contains(&(home.to_path_buf(), name))
}

fn mark_materialized(home: &Path, name: &'static str) {
    materialized_skills()
        .lock()
        .insert((home.to_path_buf(), name));
}

fn generative_ui_skill_md() -> &'static str {
    static MD: OnceLock<String> = OnceLock::new();
    MD.get_or_init(|| {
        skill_markdown(
            GENERATIVE_UI_NAME,
            GENERATIVE_UI_DESCRIPTION,
            GENERATIVE_UI_WHEN_TO_USE,
            GENERATIVE_UI_BODY,
        )
    })
}

fn materialize_markdown(home: &Path, name: &'static str, skill_md: &str) -> PathBuf {
    materialize_bundle(home, name, &[("SKILL.md", skill_md)])
}

/// 幂等物化含多文件（如 `SKILL.md` 与 `references/*.md`）的内置 skill 目录；
/// 同一进程内对每个 `(home, skill_name)` 仅首次执行磁盘校验与按需写盘，后续直接返回路径。
fn materialize_bundle(home: &Path, name: &'static str, files: &[(&str, &str)]) -> PathBuf {
    let dir = home.join("builtin-skills").join(name);
    if is_materialized(home, name) {
        return dir;
    }
    let mut all_ok = true;
    for (relative, content) in files {
        let path = dir.join(relative);
        let needs_write = std::fs::read_to_string(&path)
            .map(|existing| existing != *content)
            .unwrap_or(true);
        if needs_write {
            let wrote = path
                .parent()
                .is_some_and(|parent| std::fs::create_dir_all(parent).is_ok())
                && std::fs::write(&path, content).is_ok();
            if !wrote {
                all_ok = false;
            }
        }
    }
    if all_ok {
        mark_materialized(home, name);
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
        let meta = swarm_meta(name).expect("内置蜂群技能已解析");
        index.insert_builtin(SkillMeta {
            name: name.into(),
            description: meta.description.clone(),
            when_to_use: None,
            globs: Vec::new(),
            model_invocable: meta.model_invocable,
            base_dir: materialize_markdown(home, name, md),
            source: "builtin".into(),
        });
        index.swarm_instructions.push_str(&meta.instruction_block);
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
                ("SKILL.md", generative_ui_skill_md()),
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
    let meta = vector_sketch_meta();
    index.insert_builtin(SkillMeta {
        name: VECTOR_SKETCH_NAME.into(),
        description: meta.description.clone(),
        when_to_use: meta.when_to_use.clone(),
        globs: Vec::new(),
        model_invocable: meta.model_invocable,
        base_dir: materialize_bundle(home, VECTOR_SKETCH_NAME, VECTOR_SKETCH_BUNDLE),
        source: "builtin".into(),
    });
}

/// 注入 `image-gen` 内置 skill（仅在 `[models.roles].image_gen` 显式启用生图模型时调用），
/// 同时物化 `references/prompting.md` 与 `references/sample-prompts.md` 供按需渐进式读取。
pub fn inject_image_gen(index: &mut SkillIndex, home: &Path) {
    let meta = image_gen_meta();
    index.insert_builtin(SkillMeta {
        name: IMAGE_GEN_NAME.into(),
        description: meta.description.clone(),
        when_to_use: meta.when_to_use.clone(),
        globs: Vec::new(),
        model_invocable: meta.model_invocable,
        base_dir: materialize_bundle(home, IMAGE_GEN_NAME, IMAGE_GEN_BUNDLE),
        source: "builtin".into(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_protocol::methods::SwarmPhase;

    #[test]
    fn builtin_materialization_is_memoized_per_home_and_skill() {
        let home = tempfile::tempdir().unwrap();
        let mut first = SkillIndex::empty();
        inject_generative_ui(&mut first, home.path());
        inject_vector_sketch(&mut first, home.path());
        inject_image_gen(&mut first, home.path());
        inject_swarm(
            &mut first,
            home.path(),
            crate::swarm::Role::Coordinator(SwarmPhase::Running),
        );

        let gui_md = home
            .path()
            .join("builtin-skills")
            .join(GENERATIVE_UI_NAME)
            .join("SKILL.md");
        let img_md = home
            .path()
            .join("builtin-skills")
            .join(IMAGE_GEN_NAME)
            .join("SKILL.md");
        assert!(gui_md.is_file());
        assert!(img_md.is_file());

        // 首次物化后覆写磁盘副本为哨兵内容；同进程再次注入应命中内存集合，不再读盘或重写。
        std::fs::write(&gui_md, "SENTINEL-GUI").unwrap();
        std::fs::write(&img_md, "SENTINEL-IMG").unwrap();

        let mut second = SkillIndex::empty();
        inject_generative_ui(&mut second, home.path());
        inject_image_gen(&mut second, home.path());
        inject_swarm(
            &mut second,
            home.path(),
            crate::swarm::Role::Coordinator(SwarmPhase::Running),
        );

        assert_eq!(std::fs::read_to_string(&gui_md).unwrap(), "SENTINEL-GUI");
        assert_eq!(std::fs::read_to_string(&img_md).unwrap(), "SENTINEL-IMG");
        assert_eq!(
            first.get(IMAGE_GEN_NAME).unwrap().description,
            second.get(IMAGE_GEN_NAME).unwrap().description
        );
        assert_eq!(first.swarm_instructions, second.swarm_instructions);
    }
}
