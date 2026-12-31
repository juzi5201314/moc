//! 在每次轮询和阻塞调用期间安装只读快照，绝不写入进程环境。
use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::Arc;

// 不实现 Debug 或序列化：快照可包含启动端的完整凭据。
pub struct Environment {
    pub id: u64,
    pub cwd: PathBuf,
    vars: Vec<(OsString, OsString)>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Arc<Environment>>> = const { RefCell::new(None) };
}

struct Restore(Option<Arc<Environment>>);
impl Drop for Restore {
    fn drop(&mut self) {
        ACTIVE.replace(self.0.take());
    }
}

pub fn current() -> Option<Arc<Environment>> {
    ACTIVE.with_borrow(Clone::clone)
}

pub fn scope<T>(env: Option<Arc<Environment>>, f: impl FnOnce() -> T) -> T {
    let _guard = Restore(ACTIVE.replace(env));
    f()
}

pub async fn run<F: Future>(env: Option<Arc<Environment>>, task: F) -> F::Output {
    let mut task = std::pin::pin!(task);
    std::future::poll_fn(|cx| scope(env.clone(), || task.as_mut().poll(cx))).await
}

pub fn vars() -> Vec<(OsString, OsString)> {
    current().map_or_else(|| std::env::vars_os().collect(), |env| env.vars.clone())
}

pub fn var_os(name: &str) -> Option<OsString> {
    let Some(env) = current() else {
        return std::env::var_os(name);
    };
    env.vars
        .iter()
        .find(|(key, _)| {
            if cfg!(windows) {
                key.eq_ignore_ascii_case(OsStr::new(name))
            } else {
                key == name
            }
        })
        .map(|(_, value)| value.clone())
}

pub fn configure(cmd: &mut std::process::Command) {
    if let Some(env) = current() {
        cmd.env_clear().envs(env.vars.iter().map(|(k, v)| (k, v)));
    }
}

impl Environment {
    pub fn new(id: u64, cwd: PathBuf, vars: Vec<(OsString, OsString)>) -> Arc<Self> {
        Arc::new(Self { id, cwd, vars })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_nested_environments_without_falling_back_to_host() {
        let a = Environment::new(1, PathBuf::new(), vec![("PATH".into(), "A".into())]);
        let b = Environment::new(2, PathBuf::new(), vec![]);
        scope(Some(a), || {
            scope(Some(b), || assert!(var_os("PATH").is_none()));
            assert_eq!(var_os("PATH").unwrap(), "A");
        });
        assert!(current().is_none());
    }
}
