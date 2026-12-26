//! JS 与 Python 共用的路径函数和删除调用。

use super::path_ops::{self, absolute};
use super::paths::{self, BoundedTempPath, ResolvedPath};
use super::value::{Builtin, Value};
use super::{Scan, Span};

impl Scan<'_> {
    pub(super) fn call(
        &mut self,
        callee: Value,
        mut args: Vec<Value>,
        keywords: &[(&str, Value)],
        span: Span,
    ) -> Value {
        let function = match callee {
            Value::Builtin(f) => f,
            Value::Method(receiver, f) => {
                args.insert(0, Value::from(*receiver));
                f
            }
            _ => return Value::Unknown,
        };
        let arg = |index: usize, key: &str| {
            args.get(index)
                .or_else(|| keywords.iter().find(|(k, _)| *k == key).map(|(_, v)| v))
        };
        match function {
            Builtin::Delete(name) => {
                // dir_fd 改变了相对路径的基准，**kwargs 可能隐含它。
                let target = arg(0, "path").cloned().unwrap_or_default();
                let uncertain = keywords
                    .iter()
                    .any(|(key, _)| matches!(*key, "dir_fd" | "**"))
                    && !target.text().is_some_and(absolute);
                self.delete(name, if uncertain { Value::Unknown } else { target }, span);
            }
            Builtin::Dynamic => self.unknown_code(span),
            Builtin::Require => {
                return args
                    .first()
                    .and_then(Value::text)
                    .map(Value::js_module)
                    .unwrap_or_default();
            }
            Builtin::Chdir => self.cwd_changed = true,
            Builtin::Cwd if args.is_empty() => return self.cwd_value(),
            Builtin::TempDir if args.is_empty() => {
                return self
                    .tempdir()
                    .map(|p| Value::Exact(p.display_string()))
                    .unwrap_or_default();
            }
            Builtin::Join | Builtin::PyPath | Builtin::Resolve => {
                if !keywords.is_empty() {
                    return Value::Unknown;
                }
                let resolve = matches!(function, Builtin::Resolve);
                if resolve {
                    if self.python() && args.len() != 1 {
                        return Value::Unknown;
                    }
                    args.insert(0, self.cwd_value());
                }
                let joined = self.join(args, resolve || self.python());
                if resolve || !self.python() {
                    return joined
                        .path()
                        .map(|p| path_ops::normalize(p, !resolve))
                        .unwrap_or_default();
                }
                return joined;
            }
            Builtin::MkTemp => {
                if let Some(Value::Exact(prefix)) = args.first()
                    && let Some(prefix) = self.physical(prefix, prefix.ends_with(['/', '\\']))
                    && let Some((parent, hint)) = paths::resolve_mktemp_parent_and_hint(
                        &prefix,
                        true,
                        self.workspace,
                        self.workspace,
                    )
                {
                    return Value::Bounded(BoundedTempPath::new(parent, hint, false));
                }
            }
            Builtin::PyTemp => {
                if keywords.iter().any(|(key, _)| *key == "**") {
                    return Value::Unknown;
                }
                let part = |value: Option<&Value>| match value {
                    None | Some(Value::Null) => Some(String::new()),
                    Some(Value::Exact(s)) if !s.contains(['/', '\\']) => Some(s.clone()),
                    _ => None,
                };
                let parent = match arg(2, "dir") {
                    None | Some(Value::Null) => self.tempdir(),
                    Some(Value::Exact(dir)) => self.physical(dir, true).and_then(|s| {
                        paths::normalize_target(&s, false, self.workspace, self.workspace)
                    }),
                    _ => None,
                };
                if let (Some(parent), Some(prefix), Some(_)) =
                    (parent, part(arg(1, "prefix")), part(arg(0, "suffix")))
                {
                    return Value::Bounded(BoundedTempPath::new(parent, prefix, false));
                }
            }
            _ => {
                let Some(path) = args.first().cloned().and_then(Value::path) else {
                    return Value::Unknown;
                };
                let js = !self.python();
                match function {
                    Builtin::Dirname if args.len() == 1 => return path_ops::dirname(path, js, !js),
                    Builtin::Basename if args.len() == 1 => {
                        return path_ops::basename(path, None, js);
                    }
                    Builtin::Basename
                        if js
                            && args.len() == 2
                            && let Some(ext) = args[1].text() =>
                    {
                        return path_ops::basename(path, Some(ext), true);
                    }
                    Builtin::Normalize if args.len() == 1 => return path_ops::normalize(path, js),
                    Builtin::ExpandUser if args.len() == 1 => {
                        return path_ops::expanduser(
                            path,
                            self.env.home.as_ref().map(Option::as_ref),
                        );
                    }
                    _ => {}
                }
            }
        }
        Value::Unknown
    }

    fn cwd_value(&self) -> Value {
        self.cwd()
            .and_then(|cwd| cwd.to_str())
            .map(|s| Value::Exact(s.to_owned()))
            .unwrap_or_default()
    }

    fn tempdir(&self) -> Option<paths::NormalizedPath> {
        self.env.tmpdir.clone().unwrap_or_else(paths::host_temp_dir)
    }

    pub(super) fn join(&mut self, mut args: Vec<Value>, reset: bool) -> Value {
        if args.is_empty() {
            return Value::Exact(".".into());
        }
        if reset
            && let Some(last) = args
                .iter()
                .rposition(|v| matches!(v, Value::Bounded(_)) || v.text().is_some_and(absolute))
        {
            args.drain(..last);
        }
        if !self.check_size(&args) {
            return Value::Unknown;
        }
        let Some(paths) = args
            .into_iter()
            .map(Value::path)
            .collect::<Option<Vec<_>>>()
        else {
            return Value::Unknown;
        };
        path_ops::join(paths, reset)
    }

    pub(super) fn concat(&mut self, parts: Vec<Value>) -> Value {
        if !self.check_size(&parts) {
            return Value::Unknown;
        }
        parts
            .into_iter()
            .try_fold(ResolvedPath::Exact(String::new()), |a, b| {
                path_ops::concat(a, b.path()?)
            })
            .map(Value::from)
            .unwrap_or_default()
    }

    fn check_size(&mut self, parts: &[Value]) -> bool {
        let bytes = parts
            .iter()
            .map(|v| match v {
                Value::Exact(s) => s.len(),
                Value::Bounded(path) => path.display_string().len(),
                _ => 0,
            })
            .sum::<usize>()
            + parts.len();
        if bytes > 8192 || bytes > self.remaining_bytes {
            self.exhausted = true;
            return false;
        }
        self.remaining_bytes -= bytes;
        true
    }
}
