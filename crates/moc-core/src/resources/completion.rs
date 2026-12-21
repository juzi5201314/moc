use super::ArtifactStore;
use super::ResourceCandidate;
use super::ResourceContext;
use super::ResourceError;
use super::listing::list_skill_resources;
use super::title::extract_file_title;
use crate::skills::SkillIndex;
use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::fs;
use std::time::UNIX_EPOCH;

pub(super) fn scheme_candidates(
    context: &ResourceContext<'_>,
    session_only: bool,
) -> Vec<ResourceCandidate> {
    // 菜单仅探测面向用户的计划与交付物，避免暴露 history:// 与 outputs/jobs 等内部副产物；
    // 手输 `//` 仍保留全部标准协议供高阶用户与调试使用。
    let mut values = Vec::new();
    if !session_only || ArtifactStore::user_files(context.paths).next().is_some() {
        values.push(namespace(
            "artifact://",
            "Session deliverables, widgets, sketches, and images",
            "artifact",
        ));
    }
    if !session_only {
        values.push(namespace(
            "history://",
            "Session transcript and compaction archive",
            "history",
        ));
    }
    if !session_only || plan_entries(context).next().is_some() {
        values.push(namespace("local://", "Session plans", "local"));
    }
    if !session_only {
        values.push(namespace(
            "model://",
            "Configured model selector (autocomplete only)",
            "model",
        ));
        values.push(namespace("skill://", "Discovered agent skills", "skill"));
        values.push(namespace("tool://", "On-demand tool documentation", "tool"));
    }
    values
}

/// 菜单探测与实际补全共用可见性规则；隐藏文件、目录和符号链接不作为候选。
pub(super) fn visible_files(root: std::path::PathBuf) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_file())
                && !entry.file_name().to_string_lossy().starts_with('.')
        })
}

fn plan_entries(context: &ResourceContext<'_>) -> impl Iterator<Item = fs::DirEntry> {
    visible_files(context.paths.plans())
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".md"))
}

pub(super) fn normalized_scheme_candidates(
    context: &ResourceContext<'_>,
    scheme: &str,
) -> Vec<ResourceCandidate> {
    if scheme == "model" {
        return vec![namespace(
            "model://",
            "Configured model selector (autocomplete only)",
            "namespace",
        )];
    }
    if !matches!(scheme, "artifact" | "history" | "local" | "skill" | "tool") {
        return Vec::new();
    }
    if scheme == "local" {
        let mut values = vec![namespace("local://", "Session plans", "namespace")];
        values.extend(local_candidates(context, "local://"));
        return values;
    }
    vec![namespace(
        &format!("{scheme}://"),
        "Standard resource URI prefix",
        "namespace",
    )]
}

pub(super) fn namespace(uri: &str, description: &str, kind: &str) -> ResourceCandidate {
    ResourceCandidate {
        uri: uri.into(),
        label: uri.into(),
        description: description.into(),
        kind: kind.into(),
        append_space: false,
        matches: Vec::new(),
    }
}

pub(super) fn tool_documentation<'ctx>(
    context: &'ctx ResourceContext<'_>,
) -> Result<&'ctx crate::tools::documentation::ToolDocumentation, ResourceError> {
    context.tools.as_ref().ok_or_else(|| {
        ResourceError::new(
            "E_TOOL_DOC",
            "Tool documentation requires a session tool context",
        )
    })
}

pub(super) fn tool_candidates(
    context: &ResourceContext<'_>,
    prefix: &str,
) -> Vec<ResourceCandidate> {
    let Some(tools) = context.tools.as_ref() else {
        return Vec::new();
    };
    tools
        .topics()
        .map(|(name, description)| {
            let uri = format!("tool://{name}");
            ResourceCandidate {
                label: name.to_owned(),
                uri,
                description: description.to_owned(),
                kind: "tool".into(),
                append_space: true,
                matches: Vec::new(),
            }
        })
        .filter(|candidate| candidate.uri.starts_with(prefix))
        .collect()
}

pub(super) fn context_artifact_candidates(
    context: &ResourceContext<'_>,
    prefix: &str,
) -> Vec<ResourceCandidate> {
    let mut values = Vec::new();
    if prefix == "artifact://" {
        values.push(namespace(
            "artifact://artifacts/",
            "User-facing deliverables authored in this session",
            "namespace",
        ));
        values.push(namespace(
            "artifact://widgets/",
            "Interactive HTML widgets in this session",
            "namespace",
        ));
        values.push(namespace(
            "artifact://sketches/",
            "Editable vector sketches in this session",
            "namespace",
        ));
        values.push(namespace(
            "artifact://images/",
            "Generated images in this session",
            "namespace",
        ));
        values.push(namespace(
            "artifact://outputs/",
            "Archived tool and web outputs",
            "namespace",
        ));
        values.push(namespace(
            "artifact://jobs/",
            "Background job logs",
            "namespace",
        ));
        values.push(namespace(
            "artifact://browser/",
            "Browser screenshots",
            "namespace",
        ));
    }
    let store = ArtifactStore::new(context.paths.clone());
    values.extend(
        store
            .recent_candidates(false)
            .into_iter()
            .filter(|candidate| candidate.uri.starts_with(prefix)),
    );
    values
}

/// `$query` 与 `skill://query` 共用排序；技能目录不依赖会话，可用于欢迎页草稿。
pub(crate) fn skill_candidates(skills: &SkillIndex, prefix: &str) -> Vec<ResourceCandidate> {
    let Some(query) = prefix
        .strip_prefix("skill://")
        .or_else(|| prefix.strip_prefix('$'))
    else {
        return Vec::new();
    };
    if let Some((name, path_prefix)) = query.split_once('/') {
        let Some(skill) = skills.get(name) else {
            return Vec::new();
        };
        return list_skill_resources(&skill.base_dir)
            .into_iter()
            .filter(|path| path.starts_with(path_prefix))
            .take(20)
            .map(|path| ResourceCandidate {
                uri: format!("skill://{name}/{path}"),
                label: path,
                description: "Skill-bundled resource".into(),
                kind: "file".into(),
                append_space: true,
                matches: Vec::new(),
            })
            .collect();
    }
    let mut matcher = Matcher::new(Config::DEFAULT);
    let atom = Atom::new(
        query,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Fuzzy,
        false,
    );
    let mut buffer = Vec::new();
    let mut scored = Vec::new();
    for skill in skills.list() {
        let name_score = atom.score(Utf32Str::new(&skill.name, &mut buffer), &mut matcher);
        let score = name_score
            .or_else(|| atom.score(Utf32Str::new(&skill.description, &mut buffer), &mut matcher));
        if let Some(score) = score {
            scored.push((name_score.is_some(), score, skill));
        }
    }
    // 名称命中严格优先，其次按模糊分数排序；同分按名称保证结果稳定。
    scored.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| right.1.cmp(&left.1))
            .then_with(|| left.2.name.cmp(&right.2.name))
    });
    scored.truncate(20);
    scored
        .into_iter()
        .map(|(name_hit, _, skill)| {
            let mut matches = Vec::new();
            if name_hit {
                atom.indices(
                    Utf32Str::new(&skill.name, &mut buffer),
                    &mut matcher,
                    &mut matches,
                );
                matches.sort_unstable();
                matches.dedup();
            }
            ResourceCandidate {
                uri: format!("skill://{}", skill.name),
                label: skill.name.clone(),
                description: skill.description.clone(),
                kind: "skill".into(),
                append_space: true,
                matches,
            }
        })
        .collect()
}

pub(super) fn local_candidates(
    context: &ResourceContext<'_>,
    prefix: &str,
) -> Vec<ResourceCandidate> {
    let mut entries = Vec::new();
    for entry in plan_entries(context) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let uri = format!("local://{name}");
        if !uri.starts_with(prefix) {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(UNIX_EPOCH);
        let title = extract_file_title(&entry.path());
        entries.push((modified, uri, name, title));
    }
    // 最新修改的计划排在前面，方便直接引用刚生成的计划。
    entries.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    entries
        .into_iter()
        .take(20)
        .map(|(_, uri, name, title)| {
            let description = if title.is_some() {
                name.clone()
            } else {
                "Session plan".into()
            };
            ResourceCandidate {
                uri,
                label: title.unwrap_or(name),
                description,
                kind: "local".into(),
                append_space: true,
                matches: Vec::new(),
            }
        })
        .collect()
}

const HISTORY_PRESETS: &[(&str, &str, &str)] = &[
    (
        "history://transcript",
        "Transcript index",
        "Readable overview of session messages and tool calls",
    ),
    (
        "history://compaction/INDEX.md",
        "Compaction archive",
        "Index of history archived before context compaction",
    ),
    (
        "history://transcript/role/user",
        "User messages",
        "User messages from this session",
    ),
    (
        "history://transcript/role/assistant",
        "Assistant replies",
        "Assistant text replies from this session",
    ),
    (
        "history://transcript/tool/ask",
        "Ask answers",
        "Interactive Q&A records from this session",
    ),
    (
        "history://raw",
        "Raw JSONL",
        "Original session log for agent read/grep",
    ),
];

pub(super) fn history_label(uri: &str) -> Option<&'static str> {
    HISTORY_PRESETS
        .iter()
        .find(|(preset, _, _)| *preset == uri)
        .map(|(_, label, _)| *label)
}

pub(super) fn history_candidates(
    context: &ResourceContext<'_>,
    prefix: &str,
) -> Vec<ResourceCandidate> {
    let has_compaction = context.paths.compaction().join("INDEX.md").is_file();
    let mut values = Vec::new();
    for &(uri, label, description) in HISTORY_PRESETS {
        if uri == "history://compaction/INDEX.md" && !has_compaction {
            continue;
        }
        if uri.starts_with(prefix) {
            values.push(ResourceCandidate {
                uri: uri.into(),
                label: label.into(),
                description: description.into(),
                kind: "history".into(),
                append_space: true,
                matches: Vec::new(),
            });
        }
    }
    values
}
