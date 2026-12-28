use std::path::PathBuf;

use clap::{Parser, ValueEnum};
use moc_i18n::t;
use moc_protocol::methods::SessionEngine;

#[derive(Debug, Parser)]
#[command(name = "moc", version = crate::VERSION, about = t!("cli.args.about").into_owned())]
pub struct CliArgs {
    #[arg(help = t!("cli.args.prompt").into_owned())]
    pub prompt: Option<String>,
    #[arg(long, help = t!("cli.args.model").into_owned())]
    pub model: Option<String>,
    #[arg(long, value_enum, default_value_t = EngineArg::Standard, help = t!("cli.args.engine").into_owned())]
    pub engine: EngineArg,
    #[arg(long, help = t!("cli.args.plan").into_owned())]
    pub plan: bool,
    #[arg(long, help = t!("cli.args.cwd").into_owned())]
    pub cwd: Option<PathBuf>,
    #[arg(long = "config", value_name = "FILE", action = clap::ArgAction::Append, help = t!("cli.args.config").into_owned())]
    pub config_files: Vec<PathBuf>,
    #[arg(long, num_args = 0..=1, default_missing_value = "", conflicts_with = "continue_session", help = t!("cli.args.resume").into_owned())]
    pub resume: Option<String>,
    #[arg(long = "continue", conflicts_with = "resume", help = t!("cli.args.continue").into_owned())]
    pub continue_session: bool,
    #[arg(long, conflicts_with = "models", help = t!("cli.args.list").into_owned())]
    pub list: bool,
    #[arg(long, help = t!("cli.args.models").into_owned())]
    pub models: bool,
    #[arg(long = "print", help = t!("cli.args.print").into_owned())]
    pub print: bool,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text, requires = "print", help = t!("cli.args.output_format").into_owned())]
    pub output_format: OutputFormat,
    #[arg(long, requires = "print", help = t!("cli.args.max_turns").into_owned())]
    pub max_turns: Option<u32>,
    #[arg(long = "allow-tools", value_name = "TOOL", value_delimiter = ',', requires = "print", help = t!("cli.args.allow_tools").into_owned())]
    pub allow_tools: Vec<String>,
    #[arg(long = "allow-dangerous", requires = "print", help = t!("cli.args.allow_dangerous").into_owned())]
    pub allow_dangerous: bool,
    #[arg(long = "repl", help = t!("cli.args.repl").into_owned())]
    pub repl: bool,
    #[arg(long, help = t!("cli.args.hide_thinking").into_owned())]
    pub hide_thinking: bool,
    #[arg(long, value_enum, help = t!("cli.args.detail").into_owned())]
    pub detail: Option<DetailArg>,
    #[arg(long, help = t!("cli.args.session_dir").into_owned())]
    pub session_dir: Option<PathBuf>,
    #[arg(long, help = t!("cli.args.port").into_owned())]
    pub port: Option<u16>,
    /// `None` 免登录，`Some(None)` 随机生成，`Some(Some(v))` 使用指定令牌。
    #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new(), help = t!("cli.args.token").into_owned())]
    pub token: Option<Option<String>>,
    #[arg(long, help = t!("cli.args.no_open").into_owned())]
    pub no_open: bool,
    /// 在受管 Git worktree 中打开新会话；省略值时以当前分支为基线。
    #[arg(short = 'w', long = "worktree", num_args = 0..=1, default_missing_value = "", value_name = "BASE", conflicts_with_all = ["resume", "continue_session"], help = t!("cli.args.worktree").into_owned())]
    pub worktree: Option<String>,
    /// 为 `--worktree` 指定分支名。
    #[arg(long = "worktree-branch", value_name = "NAME", requires = "worktree", help = t!("cli.args.worktree_branch").into_owned())]
    pub worktree_branch: Option<String>,
    /// 配合 `--worktree` 带入主仓库当前未提交改动（复制，不清空主目录）。
    #[arg(long = "worktree-carry-dirty", requires = "worktree", help = t!("cli.args.worktree_carry_dirty").into_owned())]
    pub worktree_carry_dirty: bool,
}

impl CliArgs {
    /// 将 CLI worktree 参数转换为 `session/new` 的 [`moc_protocol::methods::SessionNewWorktreeSpec`]。
    pub fn worktree_spec(&self) -> Option<moc_protocol::methods::SessionNewWorktreeSpec> {
        let base = self.worktree.as_ref()?;
        Some(moc_protocol::methods::SessionNewWorktreeSpec {
            base_branch: (!base.trim().is_empty()).then(|| base.trim().to_owned()),
            remote: false,
            branch: self
                .worktree_branch
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned),
            carry_dirty: self.worktree_carry_dirty,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EngineArg {
    Standard,
    Ptc,
    #[value(name = "clm")]
    ClmExperimental,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DetailArg {
    Hidden,
    Brief,
    Full,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    #[default]
    #[value(help = t!("cli.output_format.text").into_owned())]
    Text,
    #[value(help = t!("cli.output_format.json").into_owned())]
    Json,
    #[value(help = t!("cli.output_format.stream_json").into_owned())]
    StreamJson,
}

#[cfg(feature = "tui")]
impl From<DetailArg> for moc_tui::DetailLevel {
    fn from(detail: DetailArg) -> Self {
        match detail {
            DetailArg::Hidden => Self::Hidden,
            DetailArg::Brief => Self::Brief,
            DetailArg::Full => Self::Full,
        }
    }
}

impl From<EngineArg> for SessionEngine {
    fn from(engine: EngineArg) -> Self {
        match engine {
            EngineArg::Standard => Self::Standard,
            EngineArg::Ptc => Self::Ptc,
            EngineArg::ClmExperimental => Self::ClmExperimental,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_token_distinguishes_omitted_generated_and_explicit() {
        assert_eq!(CliArgs::parse_from(["moc"]).token, None);
        let args = CliArgs::parse_from(["moc", "--token", "--no-open"]);
        assert_eq!(args.token, Some(None));
        assert!(args.no_open);
        assert_eq!(
            CliArgs::parse_from(["moc", "--token", "a+b"]).token,
            Some(Some("a+b".into()))
        );
        assert!(CliArgs::try_parse_from(["moc", "--token="]).is_err());
    }

    #[test]
    fn worktree_flags_parse_optional_base_branch_and_conflicts() {
        assert!(CliArgs::parse_from(["moc"]).worktree_spec().is_none());

        let bare = CliArgs::parse_from(["moc", "-w"]);
        assert_eq!(
            bare.worktree_spec(),
            Some(moc_protocol::methods::SessionNewWorktreeSpec {
                base_branch: None,
                remote: false,
                branch: None,
                carry_dirty: false,
            })
        );

        let full = CliArgs::parse_from([
            "moc",
            "--worktree",
            "origin/main",
            "--worktree-branch",
            "feat/wt-1",
            "--worktree-carry-dirty",
        ]);
        assert_eq!(
            full.worktree_spec(),
            Some(moc_protocol::methods::SessionNewWorktreeSpec {
                base_branch: Some("origin/main".into()),
                remote: false,
                branch: Some("feat/wt-1".into()),
                carry_dirty: true,
            })
        );

        assert!(CliArgs::try_parse_from(["moc", "-w", "--continue"]).is_err());
        assert!(CliArgs::try_parse_from(["moc", "--worktree-carry-dirty"]).is_err());
    }
}
