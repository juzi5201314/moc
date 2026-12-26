//! 只保留与路径、容器取值和已知 API 有关的值。容器在多次参数绑定间共享。

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use super::path_ops;
use super::paths::{BoundedTempPath, ResolvedPath};

#[derive(Clone, Copy)]
pub(super) enum Module {
    Fs,
    Promises,
    Os,
    OsPath,
    Path,
    Process,
    Deno,
    Shutil,
    Tempfile,
    Pathlib,
}

#[derive(Clone, Copy)]
pub(super) enum Builtin {
    Require,
    TempDir,
    Cwd,
    Chdir,
    Join,
    Resolve,
    Dirname,
    Basename,
    Normalize,
    ExpandUser,
    MkTemp,
    PyTemp,
    PyPath,
    Delete(&'static str),
    Dynamic,
}

/// 只共享初始快照；任一别名写入后，所有引用都不能继续使用旧值。
pub(super) struct Container<T> {
    data: T,
    changed: Cell<bool>,
}

impl<T> Container<T> {
    fn new(data: T) -> Rc<Self> {
        Rc::new(Self {
            data,
            changed: Cell::new(false),
        })
    }

    fn get(&self) -> Option<&T> {
        (!self.changed.get()).then_some(&self.data)
    }
}

#[derive(Clone, Default)]
pub(super) enum Value {
    Exact(String),
    Bounded(BoundedTempPath),
    Module(Module),
    Builtin(Builtin),
    Method(Box<ResolvedPath>, Builtin),
    Sequence(Rc<Container<Vec<Value>>>),
    Object(Rc<Container<HashMap<String, Value>>>),
    Choice(Rc<[Value; 2]>),
    Null,
    #[default]
    Unknown,
}

impl From<ResolvedPath> for Value {
    fn from(path: ResolvedPath) -> Self {
        match path {
            ResolvedPath::Exact(s) => Self::Exact(s),
            ResolvedPath::Bounded(b) => Self::Bounded(b),
        }
    }
}

impl Value {
    pub(super) fn sequence(items: Vec<Value>) -> Self {
        Self::Sequence(Container::new(items))
    }

    pub(super) fn object(items: HashMap<String, Value>) -> Self {
        Self::Object(Container::new(items))
    }

    pub(super) fn elements(&self) -> Option<&[Self]> {
        let Self::Sequence(items) = self else {
            return None;
        };
        Some(items.get()?.as_slice())
    }

    pub(super) fn invalidate(&self) {
        match self {
            Self::Sequence(items) => items.changed.set(true),
            Self::Object(items) => items.changed.set(true),
            _ => {}
        }
    }

    pub(super) fn path(self) -> Option<ResolvedPath> {
        match self {
            Self::Exact(s) => Some(ResolvedPath::Exact(s)),
            Self::Bounded(b) => Some(ResolvedPath::Bounded(b)),
            _ => None,
        }
    }

    pub(super) fn text(&self) -> Option<&str> {
        if let Self::Exact(s) = self {
            Some(s)
        } else {
            None
        }
    }

    pub(super) fn js_module(spec: &str) -> Self {
        Self::Module(match spec.strip_prefix("node:").unwrap_or(spec) {
            "fs" => Module::Fs,
            "fs/promises" => Module::Promises,
            "os" => Module::Os,
            "path" | "path/posix" | "path/win32" => Module::Path,
            "process" => Module::Process,
            "Deno" => Module::Deno,
            "require" => return Self::Builtin(Builtin::Require),
            "eval" | "Function" => return Self::Builtin(Builtin::Dynamic),
            _ => return Self::delete_api(spec),
        })
    }

    pub(super) fn py_module(name: &str) -> Self {
        Self::Module(match name {
            "os" => Module::Os,
            "os.path" => Module::OsPath,
            "shutil" => Module::Shutil,
            "tempfile" => Module::Tempfile,
            "pathlib" => Module::Pathlib,
            "Path" => return Self::Builtin(Builtin::PyPath),
            "eval" | "exec" => return Self::Builtin(Builtin::Dynamic),
            _ => return Self::delete_api(name),
        })
    }

    pub(super) fn delete_api(name: &str) -> Self {
        let api = match name {
            "rmSync" => "rmSync",
            "rm" => "rm",
            "rmdirSync" => "rmdirSync",
            "rmdir" => "rmdir",
            "unlink" => "unlink",
            "unlinkSync" => "unlinkSync",
            "rmtree" => "rmtree",
            "rm_rf" => "rm_rf",
            "rm_r" => "rm_r",
            _ => return Self::Unknown,
        };
        Self::Builtin(Builtin::Delete(api))
    }

    pub(super) fn member(self, name: &str) -> Self {
        use Builtin::*;
        use Module::*;
        match self {
            Self::Object(ref map) => {
                if let Some(item) = map.get().and_then(|items| items.get(name)) {
                    return item.clone();
                }
                if matches!(
                    name,
                    "clear" | "pop" | "popitem" | "setdefault" | "update" | "__setitem__"
                ) {
                    self.invalidate();
                }
                Self::Unknown
            }
            Self::Sequence(ref items) => {
                if matches!(
                    name,
                    "push"
                        | "pop"
                        | "shift"
                        | "unshift"
                        | "splice"
                        | "sort"
                        | "reverse"
                        | "fill"
                        | "copyWithin"
                        | "append"
                        | "extend"
                        | "insert"
                        | "clear"
                        | "remove"
                        | "__setitem__"
                ) {
                    self.invalidate();
                }
                name.parse::<usize>()
                    .ok()
                    .and_then(|n| items.get()?.get(n))
                    .cloned()
                    .unwrap_or_default()
            }
            Self::Module(module) => Self::Builtin(match (module, name) {
                (Fs, "promises") => return Self::Module(Promises),
                (Fs, "mkdtempSync") | (Promises, "mkdtemp") => MkTemp,
                (Deno | Os, "remove") => Delete("remove"),
                (Deno, "removeSync") => Delete("removeSync"),
                (Os, "tmpdir") | (Tempfile, "gettempdir") => TempDir,
                (Os, "getcwd") | (Process | Deno, "cwd") => Cwd,
                (Os | Process | Deno, "chdir") | (Os, "fchdir") => Chdir,
                (Os, "path") => return Self::Module(OsPath),
                (Path | OsPath, "join") => Join,
                (Path, "resolve") | (OsPath, "abspath") => Resolve,
                (Path | OsPath, "dirname") => Dirname,
                (Path | OsPath, "basename") => Basename,
                (Path, "normalize") | (OsPath, "normpath") => Normalize,
                (OsPath, "expanduser") => ExpandUser,
                (Tempfile, "mkdtemp" | "TemporaryDirectory") => PyTemp,
                (Pathlib, "Path") => PyPath,
                _ => return Self::delete_api(name),
            }),
            Self::Exact(_) | Self::Bounded(_) => {
                let path = self.path().unwrap();
                match name {
                    "parent" => path_ops::dirname(path, true, false),
                    "name" => path_ops::basename(path, None, true),
                    "joinpath" => Self::Method(Box::new(path), Join),
                    "expanduser" => Self::Method(Box::new(path), ExpandUser),
                    "unlink" => Self::Method(Box::new(path), Delete("unlink")),
                    "rmdir" => Self::Method(Box::new(path), Delete("rmdir")),
                    _ => Self::delete_api(name),
                }
            }
            _ => Self::delete_api(name),
        }
    }

    pub(super) fn index(self, key: Self) -> Self {
        if let Some(name) = key.text() {
            self.member(name)
        } else if matches!(
            self,
            Self::Module(
                Module::Fs | Module::Promises | Module::Deno | Module::Shutil | Module::Os
            )
        ) {
            Self::Builtin(Builtin::Dynamic)
        } else {
            Self::Unknown
        }
    }
}
