//! 资源与图表协议操作。

use super::Core;
use crate::service::invalid_params;
use moc_protocol::RequestContext;
use moc_protocol::RpcError;
use moc_protocol::RpcErrorCode;
use moc_protocol::methods::ChartAnalyzeParams;
use moc_protocol::methods::ChartAnalyzeResult;
use moc_protocol::methods::FsEntryKind;
use moc_protocol::methods::FsFileEncoding;
use moc_protocol::methods::ResourceCompleteParams;
use moc_protocol::methods::ResourceCompleteResult;
use moc_protocol::methods::ResourceInspectParams;
use moc_protocol::methods::ResourceInspectResult;
use moc_protocol::methods::ResourceListBatchItem;
use moc_protocol::methods::ResourceListBatchParams;
use moc_protocol::methods::ResourceListBatchResult;
use moc_protocol::methods::ResourceListParams;
use moc_protocol::methods::ResourceListResult;
use moc_protocol::methods::ResourceReadParams;
use moc_protocol::methods::ResourceReadResult;
use moc_protocol::methods::ResourceWriteParams;
use moc_protocol::methods::ResourceWriteResult;
use serde_json::json;

/// `resource/write` 单次写入字节上限（8 MiB），覆盖复杂矢量画板与交互组件同时防止滥用。
const RESOURCE_WRITE_MAX_BYTES: usize = 8 * 1024 * 1024;

pub(super) async fn resource_complete(
    core: &Core,
    ctx: RequestContext,
    params: ResourceCompleteParams,
) -> Result<ResourceCompleteResult, RpcError> {
    let candidates = if let Some(query) = params.prefix.strip_prefix('@') {
        // 文件补全只需要会话的工作目录，无需初始化技能和工具目录。
        if query.starts_with('@') {
            Vec::new()
        } else {
            let cwd = if let Some(session_id) = params.session_id.as_deref() {
                let record = core
                    .inner
                    .sessions
                    .get(session_id)
                    .await
                    .map_err(super::to_rpc)?;
                let cwd = record.state.lock().await.session.cwd.clone();
                std::path::PathBuf::from(cwd)
            } else {
                params
                    .cwd
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| core.inner.boot.cwd.clone())
            };
            let canonical = moc_shared::task::spawn_blocking(move || {
                std::fs::canonicalize(&cwd).unwrap_or(cwd)
            })
            .await
            .map_err(|error| {
                RpcError::new(RpcErrorCode::InternalError.code(), error.to_string())
            })?;
            core.inner.touch_cwd(&canonical);
            let entries = core.inner.workspace_files.entries(&canonical).await;
            let query = query.to_owned();
            let kind = params.kind;
            moc_shared::task::spawn_blocking(move || {
                crate::resources::attach::file_candidates_from_entries(
                    &entries,
                    &query,
                    kind.as_deref(),
                )
            })
            .await
            .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
        }
    } else if let Some(session_id) = params.session_id {
        let (record, cwd, skills) = core.resource_context(&ctx, &session_id).await?;
        let tools = core.resource_tools(&ctx, &record, &params.prefix).await?;
        let sessions = core.inner.sessions.clone();
        moc_shared::task::spawn_blocking(move || {
            let context = crate::resources::ResourceContext {
                session_id: &session_id,
                cwd: &cwd,
                paths: &record.paths,
                skills: &skills,
                sessions: &sessions,
                tools,
            };
            crate::resources::ResourceRouter::complete(
                &context,
                &params.prefix,
                params.kind.as_deref(),
            )
        })
        .await
        .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
        .map_err(|error| invalid_params(error.to_string()))?
    } else {
        let core = core.clone();
        let flags = core.inner.builtin_skill_flags(&ctx, false);
        moc_shared::task::spawn_blocking(move || {
            let cwd = params
                .cwd
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| core.inner.boot.cwd.clone());
            if params.prefix == "//" || params.prefix == "model:/" {
                let mut candidates = Vec::new();
                if params.prefix == "//" && params.kind.as_deref() != Some("session") {
                    candidates.push(crate::resources::ResourceCandidate {
                        uri: "model://".into(),
                        label: "model://".into(),
                        description: "Configured model selector (autocomplete only)".into(),
                        kind: "model".into(),
                        append_space: false,
                        matches: Vec::new(),
                    });
                } else if params.prefix == "model:/" {
                    return Ok(vec![crate::resources::ResourceCandidate {
                        uri: "model://".into(),
                        label: "model://".into(),
                        description: "Configured model selector (autocomplete only)".into(),
                        kind: "namespace".into(),
                        append_space: false,
                        matches: Vec::new(),
                    }]);
                }
                let skills = core
                    .inner
                    .session_skills(&cwd, flags)
                    .map_err(super::to_rpc)?;
                candidates.extend(crate::resources::skill_candidates(&skills, &params.prefix));
                candidates.sort_by(|left, right| {
                    left.uri
                        .as_bytes()
                        .cmp(right.uri.as_bytes())
                        .then_with(|| left.label.as_bytes().cmp(right.label.as_bytes()))
                });
                candidates.dedup_by(|left, right| left.uri == right.uri);
                candidates.truncate(20);
                return Ok(candidates);
            }
            let skills = core
                .inner
                .session_skills(&cwd, flags)
                .map_err(super::to_rpc)?;
            Ok::<_, RpcError>(crate::resources::skill_candidates(&skills, &params.prefix))
        })
        .await
        .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))??
    };
    let candidates = candidates
        .into_iter()
        .map(|candidate| moc_protocol::ResourceCandidate {
            uri: candidate.uri,
            label: candidate.label,
            description: candidate.description,
            kind: candidate.kind,
            append_space: candidate.append_space,
            matches: candidate.matches,
        })
        .collect();
    Ok(ResourceCompleteResult { candidates })
}

pub(super) async fn resource_inspect(
    core: &Core,
    ctx: RequestContext,
    params: ResourceInspectParams,
) -> Result<ResourceInspectResult, RpcError> {
    let refs = if let Some(session_id) = params.session_id {
        let (record, cwd, skills) = core.resource_context(&ctx, &session_id).await?;
        let tool_ref = params
            .refs
            .iter()
            .find(|input| input.starts_with("tool://"))
            .map_or("", String::as_str);
        let tools = core.resource_tools(&ctx, &record, tool_ref).await?;
        let sessions = core.inner.sessions.clone();
        moc_shared::task::spawn_blocking(move || {
            let context = crate::resources::ResourceContext {
                session_id: &session_id,
                cwd: &cwd,
                paths: &record.paths,
                skills: &skills,
                sessions: &sessions,
                tools,
            };
            params
                .refs
                .iter()
                .map(|input| crate::resources::ResourceRouter::inspect(&context, input))
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
    } else {
        let core = core.clone();
        let flags = core.inner.builtin_skill_flags(&ctx, false);
        moc_shared::task::spawn_blocking(move || {
            let cwd = params
                .cwd
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| core.inner.boot.cwd.clone());
            // 仅校验路径时不发现技能；混合批次也只取一次索引，并保持返回顺序。
            let skills = params
                .refs
                .iter()
                .any(|input| input.starts_with("skill://"))
                .then(|| core.inner.session_skills(&cwd, flags))
                .transpose()
                .map_err(super::to_rpc)?;
            Ok::<_, RpcError>(
                params
                    .refs
                    .iter()
                    .map(|input| {
                        if input.starts_with('@') {
                            crate::resources::attach::inspect(&cwd, input)
                        } else {
                            crate::resources::inspect_skill(skills.as_deref()?, input)
                        }
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .await
        .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))??
    };
    let refs = refs
        .into_iter()
        .map(|info| {
            info.map(|info| moc_protocol::ResourceRefInfo {
                kind: info.kind.to_owned(),
                label: info.label,
                detail: info.detail,
            })
        })
        .collect();
    Ok(ResourceInspectResult { refs })
}

pub(super) async fn resource_list(
    core: &Core,
    ctx: RequestContext,
    params: ResourceListParams,
) -> Result<ResourceListResult, RpcError> {
    let (record, cwd, skills) = core.resource_context(&ctx, &params.session_id).await?;
    let tools = core.resource_tools(&ctx, &record, &params.uri).await?;
    let sessions = core.inner.sessions.clone();
    let listing = moc_shared::task::spawn_blocking(move || {
        let context = crate::resources::ResourceContext {
            session_id: &params.session_id,
            cwd: &cwd,
            paths: &record.paths,
            skills: &skills,
            sessions: &sessions,
            tools,
        };
        crate::resources::list(&context, &params.uri)
    })
    .await
    .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
    .map_err(|error| invalid_params(error.to_string()))?;
    Ok(ResourceListResult {
        uri: listing.uri,
        truncated: listing.truncated,
        entries: listing
            .entries
            .into_iter()
            .map(|entry| moc_protocol::ResourceListEntry {
                uri: entry.uri,
                name: entry.name,
                title: entry.title,
                kind: if entry.is_dir {
                    FsEntryKind::Dir
                } else {
                    FsEntryKind::File
                },
                size: entry.size,
                modified_ms: entry.modified_ms,
                description: entry.description,
            })
            .collect(),
    })
}

pub(super) async fn resource_list_batch(
    core: &Core,
    ctx: RequestContext,
    params: ResourceListBatchParams,
) -> Result<ResourceListBatchResult, RpcError> {
    if params.uris.len() > moc_protocol::FS_BATCH_MAX_ITEMS {
        return Err(invalid_params(format!(
            "too many URIs in batch (max {})",
            moc_protocol::FS_BATCH_MAX_ITEMS
        )));
    }
    if params.uris.is_empty() {
        return Ok(ResourceListBatchResult { items: Vec::new() });
    }
    let (record, cwd, skills) = core.resource_context(&ctx, &params.session_id).await?;
    let tools = if params.uris.iter().any(|uri| uri.starts_with("tool://")) {
        core.resource_tools(&ctx, &record, "tool://").await?
    } else {
        None
    };
    let sessions = core.inner.sessions.clone();
    let items = moc_shared::task::spawn_blocking(move || {
        let context = crate::resources::ResourceContext {
            session_id: &params.session_id,
            cwd: &cwd,
            paths: &record.paths,
            skills: &skills,
            sessions: &sessions,
            tools,
        };
        params
            .uris
            .into_iter()
            .map(|uri| match crate::resources::list(&context, &uri) {
                Ok(listing) => ResourceListBatchItem {
                    uri,
                    result: Some(ResourceListResult {
                        uri: listing.uri,
                        truncated: listing.truncated,
                        entries: listing
                            .entries
                            .into_iter()
                            .map(|entry| moc_protocol::ResourceListEntry {
                                uri: entry.uri,
                                name: entry.name,
                                title: entry.title,
                                kind: if entry.is_dir {
                                    FsEntryKind::Dir
                                } else {
                                    FsEntryKind::File
                                },
                                size: entry.size,
                                modified_ms: entry.modified_ms,
                                description: entry.description,
                            })
                            .collect(),
                    }),
                    error: None,
                },
                Err(error) => ResourceListBatchItem {
                    uri,
                    result: None,
                    error: Some(error.to_string()),
                },
            })
            .collect()
    })
    .await
    .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?;
    Ok(ResourceListBatchResult { items })
}

pub(super) async fn resource_read(
    core: &Core,
    ctx: RequestContext,
    mut params: ResourceReadParams,
) -> Result<ResourceReadResult, RpcError> {
    let uri = params.uri.clone();
    if let Some(key) = uri
        .strip_prefix("artifact://jobs/")
        .and_then(|file| file.strip_suffix(".log"))
        && let Some((session, id)) = core
            .inner
            .job_source(&params.session_id, &ctx.client().frontend, key)
            .await
    {
        params.session_id = session;
        params.uri = format!("artifact://jobs/{id}.log");
    }
    let (record, cwd, skills) = core.resource_context(&ctx, &params.session_id).await?;
    let tools = core.resource_tools(&ctx, &record, &params.uri).await?;
    let sessions = core.inner.sessions.clone();
    moc_shared::task::spawn_blocking(move || {
        let context = crate::resources::ResourceContext {
            session_id: &params.session_id,
            cwd: &cwd,
            paths: &record.paths,
            skills: &skills,
            sessions: &sessions,
            tools,
        };
        let resolved = crate::resources::ResourceRouter::resolve(&context, &params.uri)
            .map_err(|error| invalid_params(error.to_string()))?;
        let path = match resolved.backing {
            crate::resources::ResourceBacking::File(path) => path,
            crate::resources::ResourceBacking::Text(mut text) => {
                let size = text.len() as u64;
                let limit = params
                    .max_bytes
                    .unwrap_or(moc_protocol::FS_READ_FILE_DEFAULT_MAX_BYTES)
                    .min(moc_protocol::FS_READ_FILE_MAX_BYTES) as usize;
                let mut end = text.len().min(limit);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
                return Ok(ResourceReadResult {
                    uri,
                    size,
                    modified_ms: None,
                    encoding: FsFileEncoding::Utf8,
                    content: Some(text),
                    truncated: size > limit as u64,
                });
            }
            crate::resources::ResourceBacking::Namespace { .. } => {
                return Err(invalid_params(
                    moc_i18n::t!("core.err.uri_is_namespace").into_owned(),
                ));
            }
        };
        let read = crate::fs::read_path(&path, params.max_bytes)
            .map_err(|error| invalid_params(error.to_string()))?;
        Ok(ResourceReadResult {
            uri,
            size: read.size,
            modified_ms: read.modified_ms,
            encoding: if read.binary {
                FsFileEncoding::Binary
            } else {
                FsFileEncoding::Utf8
            },
            content: read.content,
            truncated: read.truncated,
        })
    })
    .await
    .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
}

pub(super) async fn resource_write(
    core: &Core,
    _ctx: RequestContext,
    params: ResourceWriteParams,
) -> Result<ResourceWriteResult, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(super::to_rpc)?;
    moc_shared::task::spawn_blocking(move || {
        write_resource_file(
            &record.paths,
            &params.uri,
            &params.content,
            params.create_only,
        )
    })
    .await
    .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
}

fn write_resource_file(
    paths: &crate::session::store::SessionPaths,
    uri: &str,
    content: &str,
    create_only: bool,
) -> Result<ResourceWriteResult, RpcError> {
    use std::io::Write;
    if content.len() > RESOURCE_WRITE_MAX_BYTES {
        return Err(invalid_params(format!(
            "resource content exceeds maximum size of {RESOURCE_WRITE_MAX_BYTES} bytes"
        )));
    }
    let resolved = crate::resources::ResourceRouter::resolve_write(paths, uri, true)
        .map_err(|error| invalid_params(error.to_string()))?
        .ok_or_else(|| {
            invalid_params("resource/write requires a writable internal resource URI")
        })?;
    let parent = resolved
        .path
        .parent()
        .ok_or_else(|| invalid_params("target resource path has no parent directory"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| invalid_params(error.to_string()))?;
    temp.write_all(content.as_bytes())
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|error| invalid_params(error.to_string()))?;
    if create_only {
        temp.persist_noclobber(&resolved.path).map_err(|error| {
            if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                invalid_params(format!("E_ALREADY_EXISTS: {} already exists", resolved.uri))
            } else {
                invalid_params(error.error.to_string())
            }
        })?;
    } else {
        temp.persist(&resolved.path)
            .map_err(|error| invalid_params(error.error.to_string()))?;
    }
    let metadata = std::fs::metadata(&resolved.path).ok();
    let size = metadata
        .as_ref()
        .map_or(content.len() as u64, std::fs::Metadata::len);
    let modified_ms = metadata
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64);
    Ok(ResourceWriteResult {
        uri: resolved.uri,
        size,
        modified_ms,
    })
}

pub(super) async fn chart_analyze(
    _ctx: RequestContext,
    params: ChartAnalyzeParams,
) -> Result<ChartAnalyzeResult, RpcError> {
    let table = crate::chart::analyze(&crate::chart::RawTable {
        header: params.header,
        rows: params.rows,
    });
    let Some(plan) = crate::chart::plan(&table) else {
        return Ok(ChartAnalyzeResult { spec: None });
    };
    let spec = crate::chart::build(&table, &plan);
    let kind = match spec.kind {
        crate::chart::ChartKind::Bar => "Bar",
        crate::chart::ChartKind::Grouped => "Grouped",
        crate::chart::ChartKind::Paired => "Paired",
        crate::chart::ChartKind::Line => "Line",
        crate::chart::ChartKind::Stacked => "Stacked",
        crate::chart::ChartKind::Progress => "Progress",
        crate::chart::ChartKind::Heatmap => "Heatmap",
        crate::chart::ChartKind::Scatter => "Scatter",
        crate::chart::ChartKind::Panels => "Panels",
    };
    let series = spec
        .series
        .into_iter()
        .map(|item| {
            let dim = match item.dim {
                crate::chart::Dimension::Count => "Count",
                crate::chart::Dimension::Percent => "Percent",
                crate::chart::Dimension::Duration => "Duration",
                crate::chart::Dimension::Bytes => "Bytes",
                crate::chart::Dimension::Currency => "Currency",
                crate::chart::Dimension::Ratio => "Ratio",
                crate::chart::Dimension::Fraction => "Fraction",
                crate::chart::Dimension::Rate => "Rate",
            };
            let polarity = item.polarity.map(|value| match value {
                crate::chart::Polarity::Higher => "Higher",
                crate::chart::Polarity::Lower => "Lower",
            });
            let points: Vec<_> = item
                .points
                .into_iter()
                .map(|point| {
                    point.map(|point| {
                        json!({
                            "value": point.value,
                            "text": point.text,
                            "upper": point.upper,
                            "total": point.total,
                        })
                    })
                })
                .collect();
            json!({
                "name": item.name,
                "dim": dim,
                "unit": item.unit,
                "factor": item.factor,
                "polarity": polarity,
                "points": points,
            })
        })
        .collect::<Vec<_>>();
    Ok(ChartAnalyzeResult {
        spec: Some(json!({
            "kind": kind,
            "axis": spec.axis,
            "categories": spec.categories,
            "series": series,
            "normalized": spec.normalized,
            "diverging": spec.diverging,
            "notes": spec.notes,
        })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::store::SessionPaths;

    #[test]
    fn resource_write_enforces_create_only_and_writable_uris() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = SessionPaths::new(dir.path().join("s.jsonl"), dir.path().join("s"));

        let first = write_resource_file(
            &paths,
            "artifact://sketches/arch-v1.json",
            r#"{"title":"Arch v1","nodes":[]}"#,
            true,
        )
        .expect("initial create_only write");
        assert_eq!(first.uri, "artifact://sketches/arch-v1.json");
        assert!(first.size > 0);

        // create_only = true 拒绝覆写已有不可变历史版本
        let dup = write_resource_file(
            &paths,
            "artifact://sketches/arch-v1.json",
            r#"{"title":"Overwrite"}"#,
            true,
        )
        .expect_err("duplicate create_only must fail");
        assert!(dup.message.contains("E_ALREADY_EXISTS"));

        // 原始版本内容完好无损
        let stored =
            std::fs::read_to_string(paths.sketches().join("arch-v1.json")).expect("read stored");
        assert!(stored.contains("Arch v1"));

        // 拒绝只读命名空间与非 .json 后缀
        assert!(write_resource_file(&paths, "artifact://jobs/a.log", "x", true).is_err());
        assert!(write_resource_file(&paths, "artifact://sketches/bad.html", "x", true).is_err());
    }
}
