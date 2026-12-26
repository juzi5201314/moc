//! 只消费解释器选项。脚本文件、模块名或脚本自己的参数都不是源码。

pub(in crate::guard) enum Input {
    Code { index: usize, skip: usize },
    Stdin,
    Other,
}

pub(in crate::guard) fn input<S: AsRef<str>>(
    runner: &str,
    len: usize,
    get: impl Fn(usize) -> Option<S>,
) -> Input {
    let python = runner.starts_with("python") || runner.starts_with("pypy");
    let mut deno_eval = false;
    let mut i = 0;
    while i < len {
        let Some(value) = get(i) else {
            return if deno_eval {
                Input::Code { index: i, skip: 0 }
            } else {
                Input::Other
            };
        };
        let arg = value.as_ref();
        if arg == "--" {
            return if deno_eval && i + 1 < len {
                Input::Code {
                    index: i + 1,
                    skip: 0,
                }
            } else if i + 1 == len || get(i + 1).is_some_and(|s| s.as_ref() == "-") {
                Input::Stdin
            } else {
                Input::Other
            };
        }
        if runner == "deno" && arg == "eval" && !deno_eval {
            deno_eval = true;
        } else if arg == "-" {
            return Input::Stdin;
        } else if !arg.starts_with('-') {
            return if deno_eval {
                Input::Code { index: i, skip: 0 }
            } else {
                Input::Other
            };
        } else if (python && arg == "-c") || (!python && matches!(arg, "-e" | "--eval")) {
            return if i + 1 < len {
                Input::Code {
                    index: i + 1,
                    skip: 0,
                }
            } else {
                Input::Other
            };
        } else if !python && arg.starts_with("--eval=") {
            return Input::Code {
                index: i,
                skip: "--eval=".len(),
            };
        } else if (python && arg.starts_with("-c")) || (!python && arg.starts_with("-e")) {
            return Input::Code { index: i, skip: 2 };
        } else if python && arg.starts_with("-m") {
            return Input::Other;
        } else if matches!(
            arg,
            "--input-type"
                | "-W"
                | "-X"
                | "-r"
                | "--require"
                | "--loader"
                | "--import"
                | "--ext"
                | "--config"
                | "--import-map"
        ) {
            i += 1;
        }
        i += 1;
    }
    Input::Stdin
}
