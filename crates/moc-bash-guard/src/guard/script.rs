//! Full 下的内联脚本检查。每段源码只解析一次，按 Shell 提供的环境候选分别求值。

use std::path::{Path, PathBuf};

use moc_i18n::t;

use super::{DangerFinding, DangerKind, paths};
use value::Value;

mod call;
mod javascript;
mod other;
mod path_ops;
mod python;
pub(super) mod runner;
mod target;
mod value;

/// 仅当脚本文本与顶层命令源码逐字符对应时，才能把调用范围映回原文。
#[derive(Clone, Copy)]
pub(super) struct ScriptSourceSpan {
    pub(super) content_char_start: usize,
}

#[derive(Default)]
pub(super) struct Environment {
    pub(super) cwd: Option<PathBuf>,
    /// 外层 None 表示继承宿主，内层 None 表示覆盖值未知。
    pub(super) tmpdir: Option<Option<paths::NormalizedPath>>,
    pub(super) home: Option<Option<paths::NormalizedPath>>,
}

type Span = (usize, usize);

pub(super) struct Script<'a> {
    pub(super) runner: &'a str,
    pub(super) code: &'a str,
    pub(super) snippet: &'a str,
    pub(super) snippet_span: Option<Span>,
    pub(super) source: Option<ScriptSourceSpan>,
    pub(super) workspace: &'a Path,
    pub(super) dynamic: bool,
}

impl Script<'_> {
    pub(super) fn inspect(&self, envs: &[Environment]) -> Vec<DangerFinding> {
        // 未知工作目录也占一个候选（cwd = None），不能省略该次求值。
        debug_assert!(!envs.is_empty());
        let mut scan = Scan {
            runner: self.runner,
            code: self.code,
            workspace: self.workspace,
            fallback: (self.snippet, self.snippet_span),
            source: self.source,
            env: &envs[0],
            cwd_changed: false,
            findings: Vec::new(),
            remaining_bytes: 1024 * 1024,
            steps: 0,
            depth: 0,
            calls: 0,
            iterations: 0,
            invalid: self.dynamic,
            exhausted: false,
        };
        // 在进入递归解析器之前限制源码和可能形成深树的操作符。复杂输入使用独立栈，
        // 避免消耗执行工具的 Tokio 工作线程栈；不在引号内自行模拟语言的词法规则。
        if self.code.len() > 64 * 1024 {
            scan.exhausted = true;
        } else {
            let weight = self.code.split_ascii_whitespace().count()
                + self
                    .code
                    .matches([
                        '(', '[', '{', '.', '!', '~', '?', ':', '=', '+', '-', '*', '/', '&', '|',
                        '^', '<', '>', '%',
                    ])
                    .count();
            if weight > 1024 {
                scan.exhausted = true;
            } else if weight > 64 {
                let completed = std::thread::scope(|scope| {
                    std::thread::Builder::new()
                        .stack_size(32 * 1024 * 1024)
                        .spawn_scoped(scope, || scan.run(envs))
                        .is_ok_and(|worker| worker.join().is_ok())
                });
                scan.exhausted |= !completed;
            } else {
                scan.run(envs);
            }
        }
        if scan.invalid || scan.exhausted {
            let reason = if scan.exhausted {
                t!("core.err.guard_reason_script_limit", runner = self.runner)
            } else {
                t!("core.err.guard_reason_script_invalid", runner = self.runner)
            };
            let incomplete = scan.dynamic(
                reason.into_owned(),
                (self.snippet.to_owned(), self.snippet_span),
            );
            scan.findings.insert(0, incomplete);
        }
        scan.findings
    }
}

struct Scan<'a> {
    runner: &'a str,
    code: &'a str,
    workspace: &'a Path,
    fallback: (&'a str, Option<Span>),
    source: Option<ScriptSourceSpan>,
    env: &'a Environment,
    cwd_changed: bool,
    findings: Vec<DangerFinding>,
    remaining_bytes: usize,
    steps: usize,
    depth: usize,
    calls: usize,
    iterations: usize,
    invalid: bool,
    exhausted: bool,
}

impl<'a> Scan<'a> {
    fn use_env(&mut self, env: &'a Environment) {
        self.env = env;
        self.cwd_changed = false;
    }

    fn cwd(&self) -> Option<&Path> {
        if self.cwd_changed {
            None
        } else {
            self.env.cwd.as_deref()
        }
    }

    fn run(&mut self, envs: &'a [Environment]) {
        match self.runner {
            "node" | "deno" | "bun" => javascript::inspect(self, envs),
            "perl" | "ruby" => {
                for env in envs {
                    self.use_env(env);
                    other::inspect(self);
                }
            }
            _ => python::inspect(self, envs),
        }
    }

    fn python(&self) -> bool {
        self.runner.starts_with("python") || self.runner.starts_with("pypy")
    }

    // 同一脚本的全部环境、调用点和循环共享预算，嵌套循环不能相乘突破上限。
    fn step(&mut self) -> bool {
        self.steps += 1;
        self.exhausted |= self.steps > 32_768 || self.findings.len() >= 256;
        !self.exhausted
    }

    fn enter(&mut self) -> bool {
        self.exhausted |= self.depth >= 48;
        if !self.step() {
            return false;
        }
        self.depth += 1;
        true
    }

    fn leave(&mut self) {
        debug_assert!(self.depth > 0);
        self.depth -= 1;
    }

    fn call_step(&mut self) -> bool {
        self.calls += 1;
        self.exhausted |= self.calls > 256;
        self.step()
    }

    fn iteration(&mut self) -> bool {
        self.iterations += 1;
        self.exhausted |= self.iterations > 256;
        self.step()
    }

    fn snippet(&self, (start, end): Span) -> (String, Option<Span>) {
        if let Some(source) = self.source
            && let Some(slice) = self.code.get(start..end)
            && !slice.is_empty()
        {
            let from = source.content_char_start + self.code[..start].chars().count();
            return (slice.to_owned(), Some((from, from + slice.chars().count())));
        }
        (self.fallback.0.to_owned(), self.fallback.1)
    }

    fn dynamic(
        &self,
        reason: String,
        (snippet, snippet_span): (String, Option<Span>),
    ) -> DangerFinding {
        DangerFinding {
            summary: t!("core.err.guard_summary_dynamic").into_owned(),
            reason,
            snippet,
            snippet_span,
            source: "safety_guard:inline_script".into(),
            allow_session: true,
            kind: DangerKind::DeleteDynamic,
        }
    }

    fn unknown_code(&mut self, span: Span) {
        let reason = t!("core.err.guard_reason_script_dynamic", runner = self.runner).into_owned();
        self.findings.push(self.dynamic(reason, self.snippet(span)));
    }
}
