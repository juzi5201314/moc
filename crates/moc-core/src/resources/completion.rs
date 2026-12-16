use super::ArtifactStore;
use super::ResourceCandidate;
use super::ResourceContext;
use super::ResourceError;
use super::listing::list_skill_resources;
use crate::skills::SkillIndex;
use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::fs;

pub(super) fn scheme_candidates(
    context: &ResourceContext<'_>,
    session_only: bool,
) -> Vec<ResourceCandidate> {
    // 菜单只探测首个可用文件，避免列出全部工件并按时间排序。手输 `//` 仍展示全部协议。
    let mut values = Vec::new();
    if !session_only || ArtifactStore::files(context.paths).next().is_some() {
        values.push(namespace(
            "artifact://",
            "current session artifacts and outputs",
            "artifact",
        ));
    }
    if !session_only
        || context.paths.transcript.is_file()
        || context.paths.compaction().join("INDEX.md").is_file()
    {
        values.push(namespace(
            "history://",
            "current session transcript",
            "history",
        ));
    }
    if !session_only || plan_names(context).next().is_some() {
        values.push(namespace("local://", "current session plan files", "local"));
    }
    if !session_only {
        values.push(namespace("skill://", "discovered agent skill", "skill"));
        values.push(namespace("tool://", "on-demand tool documentation", "tool"));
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

fn plan_names(context: &ResourceContext<'_>) -> impl Iterator<Item = String> {
    visible_files(context.paths.plans())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".md"))
}

pub(super) fn normalized_scheme_candidates(
    context: &ResourceContext<'_>,
    scheme: &str,
) -> Vec<ResourceCandidate> {
    if !matches!(scheme, "artifact" | "history" | "local" | "skill" | "tool") {
        return Vec::new();
    }
    if scheme == "local" {
        return local_candidates(context, "local://");
    }
    vec![namespace(
        &format!("{scheme}://"),
        "standard resource URI prefix",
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
            "user-facing deliverables authored for the user",
            "namespace",
        ));
        values.push(namespace(
            "artifact://widgets/",
            "current session interactive HTML widgets",
            "namespace",
        ));
        values.push(namespace(
            "artifact://sketches/",
            "current session editable vector sketches",
            "namespace",
        ));
        values.push(namespace(
            "artifact://images/",
            "current session generated images",
            "namespace",
        ));
        values.push(namespace(
            "artifact://outputs/",
            "current session archived tool & web outputs",
            "namespace",
        ));
        values.push(namespace(
            "artifact://jobs/",
            "current session job logs",
            "namespace",
        ));
        values.push(namespace(
            "artifact://browser/",
            "current session browser screenshots",
            "namespace",
        ));
    }
    let store = ArtifactStore::new(context.paths.clone());
    values.extend(
        store
            .recent_candidates()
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
                description: "skill-bundled resource".into(),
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
    let root = "local://";
    let mut values = Vec::new();
    if root.starts_with(prefix) {
        values.push(ResourceCandidate {
            uri: root.to_owned(),
            label: "plans/".into(),
            description: "current session plan directory".into(),
            kind: "namespace".into(),
            append_space: false,
            matches: Vec::new(),
        });
    }
    for name in plan_names(context) {
        let uri = format!("local://{name}");
        if !uri.starts_with(prefix) {
            continue;
        }
        values.push(ResourceCandidate {
            uri,
            label: name,
            description: "read-only plan for the current session".into(),
            kind: "file".into(),
            append_space: true,
            matches: Vec::new(),
        });
    }
    values
}

pub(super) fn history_candidates(
    context: &ResourceContext<'_>,
    prefix: &str,
) -> Vec<ResourceCandidate> {
    let mut values = Vec::new();
    for (uri, description) in [
        (
            "history://transcript",
            "readable session index with stable record links",
        ),
        (
            "history://transcript/role/user",
            "user messages, selected before paging",
        ),
        (
            "history://transcript/role/assistant",
            "assistant text without opaque reasoning",
        ),
        (
            "history://transcript/tool/ask",
            "ask results, selected before paging",
        ),
        (
            "history://raw",
            "original session JSONL; long lines support read byte_offset",
        ),
    ] {
        if uri.starts_with(prefix) {
            values.push(ResourceCandidate {
                uri: uri.into(),
                label: uri.into(),
                description: description.into(),
                kind: "file".into(),
                append_space: true,
                matches: Vec::new(),
            });
        }
    }
    let index = "history://compaction/INDEX.md";
    if context.paths.compaction().join("INDEX.md").is_file() && index.starts_with(prefix) {
        values.push(ResourceCandidate {
            uri: index.into(),
            label: "compaction index".into(),
            description: "pre-compaction history segment index".into(),
            kind: "file".into(),
            append_space: true,
            matches: Vec::new(),
        });
    }
    values
}
