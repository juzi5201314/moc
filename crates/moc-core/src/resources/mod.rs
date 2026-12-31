//! MOC 内部资源 URI：统一解析、读取与输入补全。

pub(crate) mod history;
mod uri;
pub(crate) mod workspace_index;

pub use uri::{InternalUri, ResourceScheme};

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::session::SessionTable;
use crate::session::store::SessionPaths;
use crate::skills::SkillIndex;

/// 资源解析错误；`code` 会直接投影为工具错误码。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("[{code}] {message}")]
pub struct ResourceError {
    pub code: &'static str,
    pub message: String,
}

impl ResourceError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// 资源的物理承载；`Namespace` 是命名空间/根，自身没有单一路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceBacking {
    File(PathBuf),
    /// 按当前会话生成的只读文档，不写入磁盘，也不参与文件编辑锚定。
    Text(String),
    /// 命名空间/根：`listing` 是 read 展示的列表正文；`entries` 是
    /// （URI 前缀, 真实目录）对，grep 逐目录扫描后按前缀拼出条目 URI。
    Namespace {
        listing: String,
        entries: Vec<(String, PathBuf)>,
    },
}

/// 读取解析后的资源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedResource {
    pub uri: String,
    pub backing: ResourceBacking,
}

/// 可写内部资源的解析结果（开放 `artifact://artifacts/<name>`、`artifact://widgets/<name>.html` 与 `artifact://sketches/<name>.json`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWriteResource {
    pub uri: String,
    pub path: PathBuf,
}

/// 输入框与资源读取共用的候选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceCandidate {
    pub uri: String,
    pub label: String,
    pub description: String,
    pub kind: String,
    pub append_space: bool,
    /// `label` 中被查询命中的字符下标（Unicode 标量序号、升序），供前端高亮。
    pub matches: Vec<u32>,
}

/// 输入框里一个有效引用的展示信息（`resource/inspect`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceRef {
    pub kind: &'static str,
    pub label: String,
    pub detail: Option<String>,
}

/// 资源解析所需的当前会话视图。
pub struct ResourceContext<'ctx> {
    pub session_id: &'ctx str,
    pub cwd: &'ctx Path,
    pub paths: &'ctx SessionPaths,
    pub skills: &'ctx SkillIndex,
    pub sessions: &'ctx SessionTable,
    pub tools: Option<crate::tools::documentation::ToolDocumentation>,
}

/// 命名空间列表里最多列出的条目数；超出部分只给计数。
const LISTING_LIMIT: usize = 20;

/// 空命名空间的正文；与 `read` 的空目录文案同形。
const EMPTY_NAMESPACE: &str = "(empty namespace)";

/// artifact sidecar 的唯一 URI/路径映射实现。
#[derive(Debug, Clone)]
pub struct ArtifactStore {
    paths: SessionPaths,
}

impl ArtifactStore {
    pub fn new(paths: SessionPaths) -> Self {
        Self { paths }
    }

    pub fn uri_for_path(&self, path: &Path) -> Result<String, ResourceError> {
        let canonical = fs::canonicalize(path)
            .map_err(|error| ResourceError::new("E_ARTIFACT_NOT_FOUND", error.to_string()))?;
        for (kind, root) in [
            ("jobs", self.paths.jobs()),
            ("outputs", self.paths.outputs()),
            ("artifacts", self.paths.artifacts()),
            ("widgets", self.paths.widgets()),
            ("sketches", self.paths.sketches()),
            ("images", self.paths.images()),
            ("browser", self.paths.browser()),
        ] {
            let Ok(root) = fs::canonicalize(&root) else {
                continue;
            };
            if let Ok(relative) = canonical.strip_prefix(&root)
                && let Some(name) = relative.file_name()
            {
                if relative.parent() == Some(Path::new("")) {
                    let name = name.to_string_lossy();
                    let name = crate::session::packed::logical(&root, &name);
                    return Ok(format!("artifact://{kind}/{name}"));
                }
                if kind == "browser" && relative.parent() == Some(Path::new("downloads")) {
                    return Ok(format!(
                        "artifact://browser/downloads/{}",
                        name.to_string_lossy()
                    ));
                }
            }
        }
        Err(ResourceError::new(
            "E_ARTIFACT_PATH",
            format!(
                "{} is outside this session's artifact sidecar",
                path.display()
            ),
        ))
    }

    pub fn resolve_uri(&self, input: &str) -> Result<ResolvedResource, ResourceError> {
        if input == "artifact://" {
            let listing = [
                ("artifact://artifacts", self.paths.artifacts()),
                ("artifact://widgets", self.paths.widgets()),
                ("artifact://sketches", self.paths.sketches()),
                ("artifact://images", self.paths.images()),
                ("artifact://outputs", self.paths.outputs()),
                ("artifact://jobs", self.paths.jobs()),
                ("artifact://browser", self.paths.browser()),
            ]
            .into_iter()
            .map(|(uri, directory)| format!("{uri}  {} files", file_count(&directory)))
            .collect::<Vec<_>>()
            .join("\n");
            return Ok(ResolvedResource {
                uri: input.to_owned(),
                backing: ResourceBacking::Namespace {
                    listing,
                    entries: vec![
                        ("artifact://artifacts/".to_owned(), self.paths.artifacts()),
                        ("artifact://widgets/".to_owned(), self.paths.widgets()),
                        ("artifact://sketches/".to_owned(), self.paths.sketches()),
                        ("artifact://images/".to_owned(), self.paths.images()),
                        ("artifact://outputs/".to_owned(), self.paths.outputs()),
                        ("artifact://jobs/".to_owned(), self.paths.jobs()),
                        ("artifact://browser/".to_owned(), self.paths.browser()),
                    ],
                },
            });
        }
        let uri = InternalUri::parse(input)
            .map_err(|error| ResourceError::new("E_ARTIFACT_URI", error.message))?;
        let (kind, root) = match uri.authority() {
            "jobs" => ("jobs", self.paths.jobs()),
            "outputs" => ("outputs", self.paths.outputs()),
            "artifacts" => ("artifacts", self.paths.artifacts()),
            "widgets" => ("widgets", self.paths.widgets()),
            "sketches" => ("sketches", self.paths.sketches()),
            "images" => ("images", self.paths.images()),
            "browser" => ("browser", self.paths.browser()),
            _ => return Err(ResourceError::new("E_ARTIFACT_URI", artifact_shape())),
        };
        let prefix = format!("artifact://{kind}/");
        match uri.segments() {
            [] => Ok(ResolvedResource {
                uri: input.to_owned(),
                backing: ResourceBacking::Namespace {
                    listing: render_listing(Vec::new(), directory_rows(&prefix, &root)),
                    entries: vec![(prefix, root)],
                },
            }),
            [dir, name] if kind == "browser" && dir == "downloads" && !name.starts_with('.') => {
                let path = checked_child(
                    &root,
                    Path::new(dir).join(name),
                    "E_ARTIFACT_PATH",
                    "E_ARTIFACT_NOT_FOUND",
                )?;
                Ok(ResolvedResource {
                    uri: input.into(),
                    backing: ResourceBacking::File(path),
                })
            }
            [name] => {
                if name.starts_with('.') {
                    return Err(ResourceError::new(
                        "E_ARTIFACT_PATH",
                        "artifact hidden files are not allowed",
                    ));
                }
                let source = crate::session::packed::physical(&root, name);
                let path = checked_child(
                    &root,
                    source
                        .file_name()
                        .ok_or_else(|| ResourceError::new("E_ARTIFACT_PATH", artifact_shape()))?,
                    "E_ARTIFACT_PATH",
                    "E_ARTIFACT_NOT_FOUND",
                )?;
                let path = crate::session::packed::view(&self.paths, &path)
                    .map_err(|error| ResourceError::new("E_ARTIFACT_PATH", error.to_string()))?;
                Ok(ResolvedResource {
                    uri: input.to_owned(),
                    backing: ResourceBacking::File(path),
                })
            }
            _ => Err(ResourceError::new("E_ARTIFACT_URI", artifact_shape())),
        }
    }

    /// 校验并解析可写的会话产物目标路径（`artifact://artifacts/<name>`、`artifact://widgets/<name>.html` 与 `artifact://sketches/<name>.json`）。
    ///
    /// `create_dir` 为 true 时会在需要时创建目标目录（供 `write`）；
    /// 为 false 时要求目标文件已存在（供 `edit`）。任何情况下都禁止符号链接逃逸。
    pub fn resolve_write(
        &self,
        input: &str,
        create_dir: bool,
    ) -> Result<ResolvedWriteResource, ResourceError> {
        let uri = InternalUri::parse(input)
            .map_err(|error| ResourceError::new("E_ARTIFACT_URI", error.message))?;
        let (kind, root_dir) = match uri.authority() {
            "artifacts" => ("artifacts", self.paths.artifacts()),
            "widgets" => ("widgets", self.paths.widgets()),
            "sketches" => ("sketches", self.paths.sketches()),
            _ => {
                return Err(ResourceError::new(
                    "E_URI_READ_ONLY",
                    "only artifact://artifacts/<name>, artifact://widgets/<name>.html, and artifact://sketches/<name>.json are writable; other session resource URIs are read-only",
                ));
            }
        };
        let [name] = uri.segments() else {
            return Err(ResourceError::new(
                "E_ARTIFACT_URI",
                match kind {
                    "widgets" => {
                        "widget URI must be artifact://widgets/<name>.html (single safe filename ending in .html)"
                    }
                    "sketches" => {
                        "sketch URI must be artifact://sketches/<name>.json (single safe filename ending in .json)"
                    }
                    _ => {
                        "artifact URI must be artifact://artifacts/<name> (single safe ASCII filename)"
                    }
                },
            ));
        };
        if kind == "widgets" {
            if !is_valid_widget_filename(name) {
                return Err(ResourceError::new(
                    "E_ARTIFACT_PATH",
                    "widget filename must be 1-128 ASCII chars [A-Za-z0-9._-], not start with '.', and end with .html",
                ));
            }
        } else if kind == "sketches" {
            if !is_valid_sketch_filename(name) {
                return Err(ResourceError::new(
                    "E_ARTIFACT_PATH",
                    "sketch filename must be 1-128 ASCII chars [A-Za-z0-9._-], not start with '.', and end with .json",
                ));
            }
        } else if !is_valid_artifact_filename(name) {
            return Err(ResourceError::new(
                "E_ARTIFACT_PATH",
                "artifact filename must be 1-128 ASCII chars [A-Za-z0-9._-], start with an alphanumeric char, not end with '.', and not contain '..'",
            ));
        }
        if create_dir {
            fs::create_dir_all(&root_dir)
                .map_err(|error| ResourceError::new("E_ARTIFACT_PATH", error.to_string()))?;
        }
        if !create_dir {
            let path = checked_child(&root_dir, name, "E_ARTIFACT_PATH", "E_ARTIFACT_NOT_FOUND")?;
            return Ok(ResolvedWriteResource {
                uri: format!("artifact://{kind}/{name}"),
                path,
            });
        }
        let root = fs::canonicalize(&root_dir)
            .map_err(|error| ResourceError::new("E_ARTIFACT_PATH", error.to_string()))?;
        let candidate = root.join(name);
        match fs::symlink_metadata(&candidate) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(ResourceError::new(
                        "E_ARTIFACT_PATH",
                        format!(
                            "target must be a regular file inside the session {kind} directory"
                        ),
                    ));
                }
                let canonical = fs::canonicalize(&candidate)
                    .map_err(|error| ResourceError::new("E_ARTIFACT_PATH", error.to_string()))?;
                if !canonical.starts_with(&root) || canonical == root {
                    return Err(ResourceError::new(
                        "E_ARTIFACT_PATH",
                        format!("path escapes the session {kind} directory"),
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(ResourceError::new("E_ARTIFACT_PATH", error.to_string())),
        }
        Ok(ResolvedWriteResource {
            uri: format!("artifact://{kind}/{name}"),
            path: candidate,
        })
    }

    pub async fn archive_text(&self, text: &str) -> Result<String, ResourceError> {
        let directory = self.paths.outputs();
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|error| ResourceError::new("E_ARTIFACT_PATH", error.to_string()))?;
        let name = format!("{}-output.txt", crate::ids::entry_id());
        let path = directory.join(name);
        let bytes = text.as_bytes().to_vec();
        let path =
            moc_shared::task::spawn_blocking(move || crate::session::packed::create(&path, &bytes))
                .await
                .map_err(|error| ResourceError::new("E_ARTIFACT_PATH", error.to_string()))?
                .map_err(|error| ResourceError::new("E_ARTIFACT_PATH", error.to_string()))?;
        self.uri_for_path(&path)
    }

    /// 面向用户的会话交付物目录（不含 outputs / jobs / browser 等内部运行副产物）。
    pub(super) fn user_files(
        paths: &SessionPaths,
    ) -> impl Iterator<Item = (&'static str, fs::DirEntry)> {
        [
            ("artifacts", paths.artifacts()),
            ("widgets", paths.widgets()),
            ("sketches", paths.sketches()),
            ("images", paths.images()),
        ]
        .into_iter()
        .flat_map(|(kind, root)| completion::visible_files(root).map(move |entry| (kind, entry)))
    }

    fn files(paths: &SessionPaths) -> impl Iterator<Item = (&'static str, fs::DirEntry)> {
        [
            ("jobs", paths.jobs()),
            ("outputs", paths.outputs()),
            ("artifacts", paths.artifacts()),
            ("widgets", paths.widgets()),
            ("sketches", paths.sketches()),
            ("images", paths.images()),
            ("browser", paths.browser()),
        ]
        .into_iter()
        .flat_map(|(kind, root)| completion::visible_files(root).map(move |entry| (kind, entry)))
    }

    pub(super) fn recent_candidates(&self, user_only: bool) -> Vec<ResourceCandidate> {
        let mut files = Vec::new();
        let entries: Vec<(&'static str, fs::DirEntry)> = if user_only {
            Self::user_files(&self.paths).collect()
        } else {
            Self::files(&self.paths).collect()
        };
        for (kind, entry) in entries {
            let modified = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            let name = crate::session::packed::logical(
                Path::new(kind),
                &entry.file_name().to_string_lossy(),
            )
            .to_owned();
            let uri = format!("artifact://{kind}/{name}");
            let extracted = matches!(kind, "artifacts" | "widgets" | "sketches")
                .then(|| title::extract_file_title(&entry.path()))
                .flatten();
            let label = extracted.unwrap_or(name);
            files.push((modified, uri, label, kind));
        }
        files.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
        files
            .into_iter()
            .take(20)
            .map(|(_, uri, label, kind)| ResourceCandidate {
                label,
                uri,
                description: match kind {
                    "artifacts" => "Session deliverable".into(),
                    "widgets" => "Interactive widget".into(),
                    "sketches" => "Vector sketch".into(),
                    "images" => "Generated image".into(),
                    "outputs" => "Archived tool output".into(),
                    "browser" => "Browser screenshot".into(),
                    _ => "Background job log".into(),
                },
                kind: "artifact".into(),
                append_space: true,
                matches: Vec::new(),
            })
            .collect()
    }
}

/// 是否为 MOC 资源 URI。
///
/// 只有注册过的 scheme 才算资源 URI；含 `://` 的其它字符串是合法本地路径，
/// 工具必须按文件系统路径处理，不能按 URI 报错。
pub fn is_resource_uri(input: &str) -> bool {
    resource_scheme(input).is_some()
}

/// 是否指向面向用户的可写会话工件命名空间（`artifact://artifacts/...`）。
///
/// 供只读模式（`Ask` / `Plan`）放行 `write` / `edit` 使用；具体文件名与路径安全校验仍由
/// [`ArtifactStore::resolve_write`] 统一执行，不会回落到工作区路径。
pub fn is_user_artifact_uri(input: &str) -> bool {
    InternalUri::parse(input)
        .is_ok_and(|uri| uri.scheme() == "artifact" && uri.authority() == "artifacts")
}

/// 是否指向会话矢量画板命名空间（`artifact://sketches/...`）；只读模式下允许模型绘制架构/讨论草图交付用户。
pub fn is_sketch_artifact_uri(input: &str) -> bool {
    InternalUri::parse(input)
        .is_ok_and(|uri| uri.scheme() == "artifact" && uri.authority() == "sketches")
}

/// 是否指向会话交互组件命名空间（`artifact://widgets/...`）；只读模式下允许模型生成交互原型与可视化对比交付用户。
pub fn is_widget_artifact_uri(input: &str) -> bool {
    InternalUri::parse(input)
        .is_ok_and(|uri| uri.scheme() == "artifact" && uri.authority() == "widgets")
}

/// 读取输入前缀里的已注册 scheme；不是资源 URI 时返回 `None`。
fn resource_scheme(input: &str) -> Option<ResourceScheme> {
    let (scheme, _) = input.split_once("://")?;
    ResourceScheme::parse(scheme)
}

/// 所有 MOC-native URI 的统一入口。
#[derive(Debug, Clone, Copy, Default)]
pub struct ResourceRouter;

impl ResourceRouter {
    pub async fn resolve_read(
        ctx: &crate::tools::ToolCtx,
        input: &str,
    ) -> Result<Option<ResolvedResource>, ResourceError> {
        // 未注册 scheme 的 `://` 字符串是合法本地路径，必须交给文件系统解析。
        let Some(scheme) = resource_scheme(input) else {
            return Ok(None);
        };
        let context = ctx.resource_context().await;
        if scheme == ResourceScheme::History {
            return resolve_history(&context, input, &ctx.sandbox_policy()).map(Some);
        }
        Self::resolve_context(&context, scheme, input)
    }

    pub fn write(input: &str) -> Result<(), ResourceError> {
        match resource_scheme(input) {
            // 未注册 scheme 的 `://` 字符串按本地路径写入；内部 URI 只读。
            None => Ok(()),
            Some(_) => Err(ResourceError::new(
                "E_URI_READ_ONLY",
                "session resource URIs are read-only; plans are saved with the plan tool",
            )),
        }
    }

    /// 解析 `write` / `edit` 的目标：非内部 URI 返回 `Ok(None)`（交给工作区路径）；
    /// 仅放行 `artifact://artifacts/<name>`、`artifact://widgets/<name>.html` 与 `artifact://sketches/<name>.json`，其余内部 URI 返回 `E_URI_READ_ONLY`。
    pub fn resolve_write(
        paths: &SessionPaths,
        input: &str,
        create_dir: bool,
    ) -> Result<Option<ResolvedWriteResource>, ResourceError> {
        match resource_scheme(input) {
            None => Ok(None),
            Some(ResourceScheme::Artifact) => ArtifactStore::new(paths.clone())
                .resolve_write(input, create_dir)
                .map(Some),
            Some(_) => Err(ResourceError::new(
                "E_URI_READ_ONLY",
                "session resource URIs are read-only; only artifact://artifacts/<name>, artifact://widgets/<name>.html, and artifact://sketches/<name>.json are writable, and plans use the plan tool",
            )),
        }
    }

    /// 按字符串 URI 解析；scheme 未注册时报错。供 `resource/read` 这类
    /// 没有 `ToolCtx` 的调用方使用，history 走 full sandbox（与
    /// [`Self::resolve_context`] 一致）。
    pub fn resolve(
        context: &ResourceContext<'_>,
        input: &str,
    ) -> Result<ResolvedResource, ResourceError> {
        let scheme = resource_scheme(input)
            .ok_or_else(|| ResourceError::new("E_URI_INVALID", "unknown resource URI"))?;
        Self::resolve_context(context, scheme, input)?
            .ok_or_else(|| ResourceError::new("E_URI_INVALID", "unknown resource URI"))
    }

    /// `kind` 可筛选 `@` 路径类型，让 `//` 仅探测用户可见会话资源（`session`），
    /// 或让 `artifact://` 只返回面向用户的交付物（`user`）。
    pub fn complete(
        context: &ResourceContext<'_>,
        prefix: &str,
        kind: Option<&str>,
    ) -> Result<Vec<ResourceCandidate>, ResourceError> {
        let mut candidates = if let Some(query) = prefix.strip_prefix('@') {
            // `@` 附件引用有独立的模糊排序，不走后面的字典序排序。
            return Ok(attach::file_candidates(context.cwd, query, kind));
        } else if prefix.is_empty() || prefix == "//" {
            scheme_candidates(context, kind == Some("session"))
        } else if let Some(scheme) = prefix.strip_suffix(":/") {
            normalized_scheme_candidates(context, scheme)
        } else if prefix.starts_with("artifact://") {
            if kind == Some("user") {
                return Ok(ArtifactStore::new(context.paths.clone())
                    .recent_candidates(true)
                    .into_iter()
                    .filter(|candidate| candidate.uri.starts_with(prefix))
                    .collect());
            }
            context_artifact_candidates(context, prefix)
        } else if prefix.starts_with("skill://") || prefix.starts_with('$') {
            return Ok(skill_candidates(context.skills, prefix));
        } else if prefix.starts_with("local://") {
            return Ok(local_candidates(context, prefix));
        } else if prefix.starts_with("history://") {
            return Ok(history_candidates(context, prefix));
        } else if prefix.starts_with("tool://") {
            tool_candidates(context, prefix)
        } else {
            Vec::new()
        };
        candidates.sort_by(|left, right| {
            left.uri
                .as_bytes()
                .cmp(right.uri.as_bytes())
                .then_with(|| left.label.as_bytes().cmp(right.label.as_bytes()))
        });
        candidates.dedup_by(|left, right| left.uri == right.uri);
        candidates.truncate(20);
        Ok(candidates)
    }

    /// 校验输入框里的一个引用 token：`@path` 或资源 URI。只看元数据，不读内容，
    /// 也不刷新 history 镜像；命名空间（`skill://` 这类根）不算具体引用。
    pub fn inspect(context: &ResourceContext<'_>, input: &str) -> Option<ResourceRef> {
        if input.starts_with('@') {
            return attach::inspect(context.cwd, input);
        }
        let scheme = resource_scheme(input)?;
        let uri = InternalUri::parse(input).ok()?;
        let titled_file = |kind: &'static str, path: PathBuf, sniff_title: bool| {
            if !path.is_file() {
                return None;
            }
            let title = sniff_title
                .then(|| title::extract_file_title(&path))
                .flatten();
            Some(ResourceRef {
                kind,
                label: title.unwrap_or_else(|| {
                    uri.segments().last().map_or_else(
                        || uri.authority().to_owned(),
                        std::string::ToString::to_string,
                    )
                }),
                detail: Some(path.display().to_string()),
            })
        };
        match scheme {
            ResourceScheme::Skill => inspect_skill(context.skills, input),
            ResourceScheme::Local => match resolve_local(context, input).ok()?.backing {
                ResourceBacking::File(path) => titled_file("local", path, true),
                _ => None,
            },
            ResourceScheme::Artifact => {
                match ArtifactStore::new(context.paths.clone())
                    .resolve_uri(input)
                    .ok()?
                    .backing
                {
                    ResourceBacking::File(path) => titled_file(
                        "artifact",
                        path,
                        matches!(uri.authority(), "widgets" | "sketches" | "artifacts"),
                    ),
                    _ => None,
                }
            }
            ResourceScheme::History => {
                let valid = match (uri.authority(), uri.segments()) {
                    ("transcript", _) => history::Selection::parse(&uri).is_ok(),
                    ("raw", []) => true,
                    ("compaction", [name]) => {
                        (name == "INDEX.md" || name.starts_with("segment-"))
                            && crate::session::packed::physical(&context.paths.compaction(), name)
                                .is_file()
                    }
                    _ => false,
                };
                valid.then(|| ResourceRef {
                    kind: "history",
                    label: completion::history_label(input)
                        .map_or_else(|| input["history://".len()..].to_owned(), str::to_owned),
                    detail: None,
                })
            }
            ResourceScheme::Tool => {
                let name = uri.authority();
                let (_, description) = context
                    .tools
                    .as_ref()?
                    .topics()
                    .find(|(topic, _)| *topic == name)?;
                Some(ResourceRef {
                    kind: "tool",
                    label: name.to_owned(),
                    detail: Some(description.to_owned()),
                })
            }
        }
    }

    fn resolve_context(
        context: &ResourceContext<'_>,
        scheme: ResourceScheme,
        input: &str,
    ) -> Result<Option<ResolvedResource>, ResourceError> {
        match scheme {
            ResourceScheme::Artifact => ArtifactStore::new(context.paths.clone())
                .resolve_uri(input)
                .map(Some),
            ResourceScheme::Skill => resolve_skill(context.skills, input).map(Some),
            ResourceScheme::Local => resolve_local(context, input).map(Some),
            ResourceScheme::History => resolve_history(
                context,
                input,
                &crate::sandbox::SandboxPolicy::full(context.cwd.to_owned()),
            )
            .map(Some),
            ResourceScheme::Tool => Ok(Some(ResolvedResource {
                uri: input.to_owned(),
                backing: ResourceBacking::Text(
                    tool_documentation(context)?
                        .read(input)
                        .map_err(|error| ResourceError::new(error.code, error.message))?,
                ),
            })),
        }
    }
}

/// `@` 附件引用：补全与注入块标记（`wrap_attachment`/`parse_attachment` 供前端转写复用）。
pub mod attach;
mod resolution;
pub(crate) use resolution::inspect_skill;
use resolution::resolve_history;
use resolution::resolve_local;
use resolution::resolve_skill;
mod completion;
use completion::context_artifact_candidates;
use completion::history_candidates;
use completion::local_candidates;
use completion::normalized_scheme_candidates;
use completion::scheme_candidates;
pub(crate) use completion::skill_candidates;
use completion::tool_candidates;
use completion::tool_documentation;
mod listing;
mod title;
use listing::checked_child;
use listing::directory_rows;
use listing::file_count;
pub use listing::list;
use listing::render_listing;
use listing::to_ms;

/// 可写会话工件文件名校验：1–128 字节单段安全 ASCII 文件名，首字符为字母或数字，
/// 仅含 `[A-Za-z0-9._-]`，禁止双点穿越与尾点（兼容 Windows 文件名与前端裸 URI 扫描）。
pub(crate) fn is_valid_artifact_filename(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() || bytes[bytes.len() - 1] == b'.' {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !name.contains("..")
}

/// widget 文件名校验：单段安全 ASCII 文件名，禁止隐藏文件与双点穿越，强制 `.html` 后缀。
pub(crate) fn is_valid_widget_filename(name: &str) -> bool {
    name.len() > ".html".len() && name.ends_with(".html") && is_valid_artifact_filename(name)
}

/// sketch 文件名校验：单段安全 ASCII 文件名，禁止隐藏文件与双点穿越，强制 `.json` 后缀。
pub(crate) fn is_valid_sketch_filename(name: &str) -> bool {
    name.len() > ".json".len() && name.ends_with(".json") && is_valid_artifact_filename(name)
}

/// artifact URI 的合法形状；错误信息直接带上它，模型据此一次改对。
fn artifact_shape() -> String {
    "artifact URI must be artifact://artifacts/<name>, artifact://widgets/<name>.html, artifact://sketches/<name>.json, artifact://images/<file>, artifact://outputs/<file>, artifact://jobs/<file>, or artifact://browser/<file>; copy output/job URIs from notices or `job` op=list".to_owned()
}

/// 目录里的文件条目（非隐藏普通文件）：mtime 降序、同名按 URI 升序。
/// 文本 listing 与 `resource/list` 的结构化列举共用这一条事实来源。
struct DirRow {
    name: String,
    uri: String,
    size: u64,
    modified: SystemTime,
}

/// `resource/list` 的一次列举结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceListing {
    /// 回显请求的 URI（根为 `""`）。
    pub uri: String,
    pub entries: Vec<ListedEntry>,
    /// 条目超过 [`moc_protocol::FS_LIST_DIR_MAX_ENTRIES`] 被截断。
    pub truncated: bool,
}

/// `resource/list` 的单条：`is_dir` 可继续列举，`!is_dir` 可 `resource/read`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedEntry {
    pub uri: String,
    pub name: String,
    pub title: Option<String>,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified_ms: Option<u64>,
    pub description: Option<String>,
}

impl ListedEntry {
    fn namespace(uri: &str) -> Self {
        Self {
            uri: uri.to_owned(),
            name: uri.to_owned(),
            title: None,
            is_dir: true,
            size: None,
            modified_ms: None,
            description: None,
        }
    }
}

impl From<DirRow> for ListedEntry {
    fn from(row: DirRow) -> Self {
        Self {
            uri: row.uri,
            name: row.name,
            title: None,
            is_dir: false,
            size: Some(row.size),
            modified_ms: to_ms(row.modified),
            description: None,
        }
    }
}

#[cfg(test)]
mod tests;
