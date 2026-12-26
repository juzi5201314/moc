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
pub const VECTOR_SKETCH_DESCRIPTION: &str = "Draw editable vector architecture diagrams, flowcharts, module/data flows, wireframes, and screenshot callout annotations inline in WebUI";
pub const VECTOR_SKETCH_WHEN_TO_USE: &str = "when drawing architectures, flowcharts, module/data flows, concept diagrams, wireframes, or screenshot callout annotations (prefer over mermaid/svg for these; reserve mermaid for sequence/gantt/git graphs and svg for exact geometry)";

pub const IMAGE_GEN_NAME: &str = "image-gen";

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

/// `generative-ui` 完整编写规范（模型可见，英文）。
pub const GENERATIVE_UI_BODY: &str = concat!(
    "# generative-ui\n\n",
    "Keep the full widget inline, including tall widgets.\n\n",
    "## Two authoring modes\n\n",
    "1. Inline fence (small, one-shot widgets): emit a top-level fenced block:\n",
    "   ```widget title=\"...\" [height=N] [chrome=flush|card] [tailwind=true|false]\n",
    "   ...HTML/CSS/JS...\n",
    "   ```\n",
    "   Use a 4-backtick fence (````widget ...) if the body contains triple backticks.\n",
    "2. Session artifact (substantial or iteratively refined widgets): write or edit `artifact://widgets/<name>.html` ",
    "(single ASCII filename ending in `.html`, allowed even in Ask/Plan mode; always include a clear natural-language `<title>` in the user's language because WebUI displays it in the activity stream, tab bar, and preview header), then embed it with an empty top-level fence:\n",
    "   ```widget src=\"artifact://widgets/<name>.html\" title=\"...\"\n",
    "   ```\n\n",
    "## When to use\n\n",
    "- Use when interactivity, live simulation, visual UI mockup/comparison, calculation, data exploration, or a runnable UI demo adds clear value over text, tables, mermaid, or svg (or when requested).\n",
    "- Never wrap static diagrams or plain code examples.\n\n",
    "## Layout & visual craft\n\n",
    "- Default `chrome=\"flush\"` mounts on a subtle padded host stage with a transparent iframe background, `margin: 0; padding: 0`, and `14px` body typography. Do NOT wrap the whole widget in an outer card border or duplicate surrounding prose; separate sections with `border-[var(--border-subtle)]` hairlines and keep controls compact.\n",
    "- Let the host auto-size the frame and scroll tall content (up to 800px on desktop / 480px on narrow viewports by default). Optional `height` is clamped to 120-900px. Never size a top-level container with `100vh`, `h-screen`, `min-h-screen`, or `height: 100%` (breaks auto-sizing). Minimum text size `12px` (`text-xs`).\n",
    "- Keep layouts responsive down to narrow viewports (~360px): use `w-full`/`min-w-0`, `flex-wrap` or `overflow-x-auto` for wide strips/tables, and avoid nested fixed-height scroll boxes inside inline widgets.\n",
    "- Use `chrome=\"card\"` only when a visible titled frame is explicitly desirable.\n\n",
    "## Tailwind v4 & theme tokens (preloaded locally, zero CDN needed)\n\n",
    "- Host preloads local `@tailwindcss/browser` v4 with semantic utilities (`bg-card`, `bg-code`, `text-foreground`, `text-muted-foreground`, `border-border-subtle`, etc.) and `dark:` variants tracking `html[data-theme=\"dark\"]` automatically (omit external Tailwind `<script>` tags). External CDN scripts remain allowed only when specialized libraries (e.g. Chart.js, D3) are truly needed.\n",
    "- Host injects live CSS variables on `:root` (use semantic vars instead of hardcoded light/dark colors; never declare local fallback overrides on `:root`):\n",
    "  - Surfaces: `--background`, `--card`, `--panel`, `--popover`, `--code-bg`, `--muted-bg`, `--hover-bg`, `--accent-bg` (legacy aliases: `--bg`, `--surface`)\n",
    "  - Borders & elevation: `--border-subtle`, `--border`, `--border-strong`, `--elevation-ring`, `--elevation-popover`\n",
    "  - Text: `--foreground`, `--muted-foreground`, `--text-tertiary` (legacy aliases: `--fg`, `--muted`)\n",
    "  - Brand & controls: `--primary`, `--primary-foreground`, `--secondary`, `--secondary-foreground`, `--brand`, `--brand-foreground` (legacy alias: `--accent`)\n",
    "  - Status & charts: `--success`, `--warn`, `--error`, `--destructive`, `--chart-1`..`--chart-7`\n",
    "  - Typography: `--font-sans`, `--font-mono`\n",
    "- On live theme switch, host updates CSS vars and `html[data-theme=\"dark\"|\"light\"]` (never sets `.dark`/`.light` classes on `<html>`), and dispatches `window` CustomEvent `moc-theme-change` with `detail: { dark, tokens }` (redraw `<canvas>` on this event without resetting state).\n\n",
    "## Sandbox & host bridge (`window.moc`)\n\n",
    "- Runs in an opaque sandboxed iframe (`null` origin; scripts/forms/downloads/popups/modals/pointer-lock allowed, no same-origin): no `localStorage`, `sessionStorage`, or cookies; keep state in memory.\n",
    "- Use `await window.moc.copy(text)` to copy to the clipboard reliably (instead of `navigator.clipboard`, which opaque origins block).\n",
    "- Use `await window.moc.fillPrompt(text)` to place a follow-up prompt into the user's composer draft for review (never auto-sends).\n",
    "- Use `window.moc.isDark()` and `window.moc.getTokens()` to read current theme state synchronously.\n",
);

/// `vector-sketch` 完整编写规范（模型可见，英文）。
pub const VECTOR_SKETCH_BODY: &str = concat!(
    "# vector-sketch\n\n",
    "WebUI renders editable vector diagrams and annotated screenshots inside the chat stream (default hand-drawn style, user-configurable, one-click editable with version history).\n\n",
    "## When to use\n\n",
    "- Prefer `sketch` over `mermaid`/`svg` for architectures, flowcharts, module/data flows, concept diagrams, wireframes, and screenshot callout annotations.\n",
    "- Reserve `mermaid` for sequence/gantt/git graphs, `svg` for exact math geometry, and `generative-ui` for interactive Web controls.\n\n",
    "## Two authoring modes\n\n",
    "1. Inline fence (quick one-off diagram): emit a top-level fenced block:\n",
    "   ```sketch title=\"...\" [style=hand-drawn|clean|blueprint]\n",
    "   { ...JSON... }\n",
    "   ```\n",
    "2. Session artifact (preferred for architecture diagrams, multi-turn collaboration, or large drawings): write `artifact://sketches/<name>.json` ",
    "(single ASCII filename ending in `.json`, allowed even in Ask/Plan mode; always include top-level `\"title\"` in the user's language because WebUI displays it in the activity stream, tab bar, and preview header), then embed:\n",
    "   ```sketch src=\"artifact://sketches/<name>.json\" title=\"...\"\n",
    "   ```\n\n",
    "## Version preservation (critical)\n\n",
    "- NEVER overwrite an existing `artifact://sketches/<name>.json` that was already shown in an earlier message — earlier messages keep immutable history snapshots.\n",
    "- Always write revisions to a new versioned file (e.g. `auth-flow-v1.json` -> `auth-flow-v2.json`) and embed the new URI.\n",
    "- When the user edits a sketch in WebUI and sends back a new `artifact://sketches/<name>-vN.json` (often with `#1` PNG), `read` that JSON first so you preserve their manual layout/edits, then write the next version.\n\n",
    "## Declarative SketchSpec JSON\n\n",
    "- Top-level fields:\n",
    "  - `title?: string`: concise diagram title in the user's language.\n",
    "  - `style?: \"hand-drawn\" | \"clean\" | \"blueprint\"`: omit to follow user's global preset (default hand-drawn).\n",
    "  - `background?: \"transparent\" | \"auto\" | \"white\" | \"dark\" | \"grid\"`: omit for seamless transparent stage.\n",
    "  - `layout?: \"TB\" | \"LR\" | \"RL\" | \"BT\"`: enables ELK layered auto-layout with nested groups and orthogonal routing (recommended for architectures, flowcharts, module/data flows).\n",
    "  - `spacing?: { node?: number, layer?: number }`: optional layout spacing overrides.\n",
    "  - `backgroundImage?: string`: workspace path or session URI (e.g. `artifact://browser/shot.png`) for screenshot/UI annotation.\n",
    "  - `coords?: \"pixel\" | \"normalized\"`: use `\"normalized\"` (`0..1` relative to backgroundImage width/height) when annotating screenshots.\n",
    "- Semantic `tone` palette (auto-adapts to light & dark theme — prefer `tone` over raw hex colors):\n",
    "  `\"neutral\" | \"blue\" | \"green\" | \"amber\" | \"violet\" | \"rose\" | \"cyan\"`\n\n",
    "## Auto-layout mode (`layout` set)\n\n",
    "- `groups?: [{ id, label, tone?, parent?, dashed? }]` — nested container frames.\n",
    "- `nodes: [{ id, label, sublabel?, shape?: \"rect\"|\"ellipse\"|\"diamond\"|\"cylinder\"|\"pill\", tone?, group?, width?, height?, fillMode?: \"translucent\"|\"solid\"|\"hachure\"|\"none\", strokeStyle?: \"solid\"|\"dashed\"|\"dotted\" }]`\n",
    "- `edges?: [{ from, to, label?, tone?, arrow?: \"elbow\"|\"curved\"|\"sharp\", style?: \"solid\"|\"dashed\"|\"dotted\", startArrow?: \"none\"|\"arrow\"|\"triangle\"|\"circle\"|\"diamond\", endArrow?: \"arrow\"|\"triangle\"|\"none\"|\"circle\"|\"diamond\" }]`\n",
    "- Node boxes auto-grow to fit text; do not invent pixel coordinates when `layout` is set.\n",
    "- Keep edge labels brief (1-4 words; place detailed notes in node `sublabel` instead of stacking multi-line paragraphs on edges) and prefer `\"TB\"` for dense or multi-stage flows so diagrams stay legible in chat columns.\n\n",
    "## Freeform / Wireframe / Annotation mode (`elements` array)\n\n",
    "- Can also overlay an auto-layout diagram or `backgroundImage`:\n",
    "- `box`: `{ kind: \"box\", id?, shape?: \"rect\"|\"ellipse\"|\"diamond\"|\"cylinder\"|\"pill\", x, y, w, h, text?, tone?, color?, fillColor?, fillMode?, strokeStyle?, cornerStyle? }`\n",
    "- `frame`: `{ kind: \"frame\", id?, x, y, w, h, title?, tone?, dashed? }`\n",
    "- `line`: `{ kind: \"line\", shape?: \"arrow\"|\"line\", from?, to?, x1?, y1?, x2?, y2?, points?, label?, arrowType?, startArrowhead?, endArrowhead?, tone?, strokeStyle? }`\n",
    "- `callout`: `{ kind: \"callout\", x, y, number?, radius?, pointer?: { x, y }, tone? }` (numbered badge + pointer arrow, ideal for screenshot walkthroughs)\n",
    "- `spotlight`: `{ kind: \"spotlight\", shape?: \"rect\"|\"ellipse\", x, y, w, h, dimOpacity? }` (dims outside region to highlight target)\n",
    "- `text`: `{ kind: \"text\", x, y, text, fontSize?, pill?, tone?, align?, width? }` (`pill: true` adds high-contrast backing for screenshots)\n",
    "- `redact`: `{ kind: \"redact\", x, y, w, h, mode?: \"pixelate\"|\"blur\" }`\n",
    "- You may also write/edit a native materialized `SketchDocument` (`version: 1`, `elements: [...]`) directly when iterating on user-edited snapshots.\n\n",
    "## Examples\n\n",
    "Auto-layout architecture:\n",
    "```json\n",
    "{\"title\":\"Auth Flow\",\"layout\":\"LR\",\"groups\":[{\"id\":\"backend\",\"label\":\"Backend\",\"tone\":\"neutral\",\"dashed\":true}],\"nodes\":[{\"id\":\"ui\",\"label\":\"WebUI\",\"shape\":\"pill\",\"tone\":\"blue\"},{\"id\":\"api\",\"label\":\"API Gateway\",\"group\":\"backend\",\"tone\":\"violet\"},{\"id\":\"db\",\"label\":\"PostgreSQL\",\"shape\":\"cylinder\",\"group\":\"backend\",\"tone\":\"green\"}],\"edges\":[{\"from\":\"ui\",\"to\":\"api\",\"label\":\"JWT\"},{\"from\":\"api\",\"to\":\"db\",\"label\":\"SQL\"}]}\n",
    "```\n\n",
    "Screenshot callout annotation:\n",
    "```json\n",
    "{\"title\":\"Header Review\",\"backgroundImage\":\"artifact://browser/page.png\",\"coords\":\"normalized\",\"elements\":[{\"kind\":\"spotlight\",\"x\":0.05,\"y\":0.02,\"w\":0.9,\"h\":0.12,\"dimOpacity\":0.5},{\"kind\":\"callout\",\"number\":1,\"x\":0.78,\"y\":0.22,\"pointer\":{\"x\":0.88,\"y\":0.07},\"tone\":\"rose\"},{\"kind\":\"text\",\"x\":0.52,\"y\":0.2,\"text\":\"Action button overflows\",\"pill\":true,\"tone\":\"rose\"}]}\n",
    "```\n",
);

struct ParsedBuiltin {
    description: String,
    when_to_use: Option<String>,
    model_invocable: bool,
    instruction_block: String,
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
        format!(
            "---\nname: {GENERATIVE_UI_NAME}\ndescription: |\n  {GENERATIVE_UI_DESCRIPTION}\nwhen-to-use: |\n  {GENERATIVE_UI_WHEN_TO_USE}\n---\n{GENERATIVE_UI_BODY}"
        )
    })
}

fn vector_sketch_skill_md() -> &'static str {
    static MD: OnceLock<String> = OnceLock::new();
    MD.get_or_init(|| {
        format!(
            "---\nname: {VECTOR_SKETCH_NAME}\ndescription: |\n  {VECTOR_SKETCH_DESCRIPTION}\nwhen-to-use: |\n  {VECTOR_SKETCH_WHEN_TO_USE}\n---\n{VECTOR_SKETCH_BODY}"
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
        base_dir: materialize_markdown(home, GENERATIVE_UI_NAME, generative_ui_skill_md()),
        source: "builtin".into(),
    });
}

/// 注入 `vector-sketch` 内置 skill。
pub fn inject_vector_sketch(index: &mut SkillIndex, home: &Path) {
    index.insert_builtin(SkillMeta {
        name: VECTOR_SKETCH_NAME.into(),
        description: VECTOR_SKETCH_DESCRIPTION.into(),
        when_to_use: Some(VECTOR_SKETCH_WHEN_TO_USE.into()),
        globs: Vec::new(),
        model_invocable: true,
        base_dir: materialize_markdown(home, VECTOR_SKETCH_NAME, vector_sketch_skill_md()),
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
