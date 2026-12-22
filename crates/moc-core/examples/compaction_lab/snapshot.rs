//! 通过 Core 的上下文查看接口保留可重建的会话与回放，隐藏节点只存元数据。

use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use anyhow::{Result, bail, ensure};
use moc_core::session::entries::Entry;
use moc_core::session::store::SessionPaths;
use moc_protocol::ClientHandle;
use moc_protocol::methods::*;

use crate::driver::{Kind, Session};
use crate::save;

/// 重写副本的身份和能力。历史中的权限或模型切换会覆盖会话头，因此仅接受实验生成的交接记录。
pub(super) fn fork(source: &Path, session: &Session<'_>, work: &Path, kind: Kind) -> Result<()> {
    let sidecar = match source.file_name().and_then(|n| n.to_str()) {
        Some("pre-session.jsonl") => "pre-sidecar",
        Some("post-session.jsonl") => "post-sidecar",
        _ => bail!("请选择 pre-session.jsonl 或 post-session.jsonl 快照"),
    };
    let allow = kind.tools();
    let mut input = BufReader::new(File::open(source)?);
    let mut line = String::new();
    input.read_line(&mut line)?;
    let mut header: Entry = serde_json::from_str(&line)?;
    let Entry::Header {
        session_id,
        cwd,
        model,
        agent,
        permission,
        parent_session_id: None,
        ..
    } = &mut header
    else {
        bail!("需要顶层会话快照");
    };
    ensure!(*model == session.model, "交接与续做模型不一致");
    *session_id = session.id.clone();
    *cwd = work.to_string_lossy().into_owned();
    *permission = SessionPermission::WorkspaceOnly;
    *agent = Some(serde_json::from_value(
        serde_json::json!({"tool_policy":{"allow":allow}}),
    )?);
    let paths = &session.paths;
    fs::create_dir_all(paths.transcript.parent().unwrap())?;
    let mut output = BufWriter::new(File::create_new(&paths.transcript)?);
    serde_json::to_writer(&mut output, &header)?;
    output.write_all(b"\n")?;
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            break;
        }
        ensure!(
            matches!(
                serde_json::from_str::<Entry>(&line)?,
                Entry::Message { .. } | Entry::Compaction { .. } | Entry::Usage { .. }
            ),
            "快照包含实验历史以外的会话变更"
        );
        output.write_all(line.as_bytes())?;
    }
    output.flush()?;
    copy_tree(&source.with_file_name(sidecar), &paths.sidecar)?;
    save(
        session.output.join("probe-policy.json"),
        &serde_json::json!({
            "allow":allow, "permission":SessionPermission::WorkspaceOnly,
            "mode":if kind == Kind::Delivery { "normal" } else { "ask" },
            "max_turns":session.policy.max_turns, "max_output_tokens":session.policy.max_output_tokens,
            "timeout_secs":session.policy.timeout_secs,
        }),
    )
}

pub(super) fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    copy_except(source, destination, None)
}

fn copy_except(source: &Path, destination: &Path, skip: Option<&Path>) -> Result<()> {
    if !source.exists() {
        return Ok(());
    }
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        if skip.is_some_and(|path| entry.path() == path) {
            continue;
        }
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if entry.file_type()?.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

pub(super) async fn load(client: &ClientHandle, session_id: &str) -> Result<()> {
    // SessionLoad 只取得写租约，不会订阅更新；卸载时 Core 会注销该订阅。
    client
        .call::<SessionAttach>(SessionAttachParams {
            session_id: session_id.into(),
            mode: SessionAttachMode::Control,
            fallback_observe: false,
            include_history: false,
            max_entries: None,
            max_message_bytes: None,
            redo_page: None,
            plan_page: None,
            full_messages: false,
            chat_preview: false,
            include_side_data: false,
        })
        .await?;
    Ok(())
}

pub(super) async fn unload(client: &ClientHandle, session_id: &str) -> Result<()> {
    client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: session_id.into(),
        })
        .await?;
    Ok(())
}

pub(super) async fn context(client: &ClientHandle, session_id: &str) -> Result<ContextUsageResult> {
    Ok(client
        .call::<SessionContext>(SessionContextParams {
            session_id: session_id.into(),
        })
        .await?)
}

pub(super) async fn snapshot(
    client: &ClientHandle,
    session_id: &str,
    paths: &SessionPaths,
    output: &Path,
    stage: &str,
) -> Result<ContextUsageResult> {
    let usage = context(client, session_id).await?;
    let mut content = client
        .call::<SessionContextContent>(SessionContextContentParams {
            session_id: session_id.into(),
            ..Default::default()
        })
        .await?;
    ensure!(
        content.error.is_none(),
        "当前上下文不可编码: {:?}",
        content.error
    );
    while let Some(cursor) = content.next_cursor {
        let mut page = client
            .call::<SessionContextContent>(SessionContextContentParams {
                session_id: session_id.into(),
                view_id: Some(content.view_id.clone()),
                cursor: Some(cursor),
                limit: None,
            })
            .await?;
        content.sections.append(&mut page.sections);
        content.next_cursor = page.next_cursor;
    }
    let mut nodes = content.sections.clone();
    let mut pages = Vec::new();
    while let Some(node) = nodes.pop() {
        // 父页已记录隐藏节点及其用量；上下文查看接口不允许再读取它的正文。
        if node.hidden.is_some() {
            continue;
        }
        let mut cursor = None;
        loop {
            let page = client
                .call::<moc_protocol::methods::SessionContextRead>(
                    moc_protocol::methods::SessionContextReadParams {
                        session_id: session_id.into(),
                        view_id: content.view_id.clone(),
                        node_id: node.id.clone(),
                        cursor,
                        limit: None,
                    },
                )
                .await?;
            nodes.extend(page.children.clone());
            cursor = page.next_cursor;
            pages.push(page);
            if cursor.is_none() {
                break;
            }
        }
    }
    save(
        output.join(format!("{stage}-context.json")),
        &serde_json::json!({"view":content,"pages":pages}),
    )?;
    client
        .call::<moc_protocol::methods::SessionContextClose>(
            moc_protocol::methods::SessionContextCloseParams {
                session_id: session_id.into(),
                view_id: content.view_id,
            },
        )
        .await?;
    save(output.join(format!("{stage}-usage.json")), &usage)?;
    fs::copy(
        &paths.transcript,
        output.join(format!("{stage}-session.jsonl")),
    )?;
    // 诊断按本轮 ID 单独导出，不随历史累积、进入续做副本或阻断回放快照。
    copy_except(
        &paths.sidecar,
        &output.join(format!("{stage}-sidecar")),
        Some(&paths.compaction_diagnostics()),
    )?;
    Ok(usage)
}
