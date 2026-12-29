//! 只按声明入口拼装跨工具规则；临时模式和当前授权不参与前缀生成。

use super::{
    AGENT_POLICY, PIECE_EXECUTION_RUNTIME, PIECE_TOOL_POLICY, PieceScope, PromptPiece, Surface,
    TOOL_POLICY, TOOL_POLICY_BUILTIN, TOOL_POLICY_PREFER_BUILTIN, TOOL_POLICY_REST,
};
use crate::tools::catalog::Route;
use moc_protocol::SessionEngine;

pub(super) fn append(sections: &mut Vec<PromptPiece>, surface: &Surface, prefer_builtin: bool) {
    let mut push = |name, text: String| {
        sections.push(PromptPiece {
            title: "tools",
            name,
            scope: PieceScope::Static,
            text,
        });
    };
    push(PIECE_TOOL_POLICY, policy(surface, prefer_builtin));
    if surface.has("execute") {
        let mut runtime = String::from(
            "execute runs JavaScript in a fresh QuickJS runtime (no persistent globals). Call await tools.<name>(args); logs (console.log/print) precede the return value and share its output budget. Results: {content,structuredContent,isError,status,artifact}; errors reject with {code,message,result}. Await every call; never shadow tools/catalog/state. ",
        );
        if surface.engine == SessionEngine::Ptc {
            runtime.push_str("PTC exposes only execute. ");
        } else {
            runtime.push_str("Prefer direct calls for native tools. ");
        }
        runtime.push_str(if surface.readable_docs() {
            "Check schemas via catalog.describe(name) or read tool://<name>; never guess arguments. Details: tool://execute."
        } else {
            "Check schemas via catalog.describe(name); never guess arguments."
        });
        push(PIECE_EXECUTION_RUNTIME, runtime);
    }
}

fn policy(surface: &Surface, prefer_builtin: bool) -> String {
    let has = |name| surface.has(name);
    let mut rules = Vec::new();
    let files = ["read", "grep", "find", "edit", "write", "bash"]
        .into_iter()
        .all(has);
    if files {
        rules.push(TOOL_POLICY);
    } else {
        for (name, rule) in [
            ("read", "Use read for files and directories."),
            ("grep", "Use grep for content."),
            ("find", "Use find for paths."),
            ("edit", "Use edit for anchored changes."),
            ("write", "Use write for new or complete files."),
            ("bash", "Use bash only when a shell is required."),
        ] {
            if has(name) {
                rules.push(rule);
            }
        }
    }
    if has("bash") {
        rules.push(if has("execute") {
            TOOL_POLICY_BUILTIN
        } else {
            "Do not use bash or external scripts to read, search, or edit workspace files."
        });
        if prefer_builtin {
            rules.push(if files && surface.route("read") == Some(Route::Direct) {
                TOOL_POLICY_PREFER_BUILTIN
            } else {
                "Use built-in file tools, never shell wrappers (E_PREFER_BUILTIN). Keep build/test chains in bash; set force_bash=true only when no built-in tool suffices."
            });
        }
    }
    if surface.workspace_and_plans_only {
        rules.push("Inspect only workspace evidence and supplied local:// plans. Do not modify files or access private data.");
    } else if has("read") && has("edit") && has("write") && has("execute") {
        rules.push(TOOL_POLICY_REST);
    } else if has("read") {
        if has("edit") {
            rules.push("Read before editing.");
        }
        rules.push(
            "Use read for internal resources. Never pass internal URIs to external programs.",
        );
    }
    let mut text = rules.join(" ");
    if has("job") {
        text.push_str("\n\nBackground jobs report completion automatically. Continue independent work; use job op=output for logs or op=wait when blocked; never sleep or poll in bash.");
    }
    if has("write") && has("edit") && has("todo") {
        text.push_str("\n\nExecution modes restrict workspace mutations, not discovery; session state, todo, and user-facing session artifacts (`artifact://artifacts/<name>` and skill-documented visual artifacts) remain available. Non-default modes add a tail reminder; otherwise workspace edits are permitted.");
    } else {
        text.push_str("\n\nRespect role and mode restrictions. Never bypass a missing capability.");
    }
    if has("stop_agent") || has("spawn_agent") {
        text.push_str("\n\n");
        text.push_str(AGENT_POLICY);
    }
    text
}
