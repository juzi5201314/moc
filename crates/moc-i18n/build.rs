//! 零依赖线性解析工作区 `locales/*.toml`，生成单份按 key 字典序排列的静态翻译表。
//!
//! `moc-i18n` 位于工作区依赖树最底端（阻塞 `moc-llm-types` / `moc-protocol` / 全前端与内核），
//! 去掉 `toml` 构建依赖后脚本编译耗时由数秒降至百毫秒级；运行时仍保持静态数组 $O(\log N)$
//! 零堆分配二分查找。

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("cargo 总会设置 CARGO_MANIFEST_DIR"),
    );
    let locales_dir = manifest_dir
        .join("../../locales")
        .canonicalize()
        .expect("工作区根 locales/ 目录必须存在");

    println!("cargo:rerun-if-changed={}", locales_dir.display());

    let mut files: Vec<PathBuf> = fs::read_dir(&locales_dir)
        .expect("读取 locales/ 目录失败")
        .filter_map(|entry| {
            let path = entry.expect("读取 locales/ 目录项失败").path();
            (path.extension().and_then(|ext| ext.to_str()) == Some("toml")).then_some(path)
        })
        .collect();
    files.sort();

    let mut catalog: BTreeMap<String, (String, String)> = BTreeMap::new();
    for path in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        let text = fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("读取 {} 失败：{error}", path.display()));
        parse_locale_file(path, &text, &mut catalog);
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("cargo 总会设置 OUT_DIR"));
    let blob_path = out_dir.join("catalog.txt");
    let out_path = out_dir.join("catalog.rs");

    // 扁平字节池 + u32 偏移表：彻底消除 3×N 条 static-PIE 指针重定位与 .data.rel.ro 脏页，
    // 仍保持 O(log N) 零堆分配二分查找。
    let mut blob = String::with_capacity(384 * 1024);
    let mut offsets: Vec<u32> = Vec::with_capacity(catalog.len() * 3 + 1);
    for (key, (zh, en)) in &catalog {
        offsets.push(u32::try_from(blob.len()).expect("locale blob 超过 u32"));
        blob.push_str(key);
        offsets.push(u32::try_from(blob.len()).expect("locale blob 超过 u32"));
        blob.push_str(zh);
        offsets.push(u32::try_from(blob.len()).expect("locale blob 超过 u32"));
        blob.push_str(en);
    }
    offsets.push(u32::try_from(blob.len()).expect("locale blob 超过 u32"));
    fs::write(&blob_path, &blob).expect("写入 catalog.txt 失败");

    let file = File::create(&out_path)
        .unwrap_or_else(|error| panic!("创建 {} 失败：{error}", out_path.display()));
    let mut writer = BufWriter::new(file);
    writeln!(
        writer,
        "// 由 crates/moc-i18n/build.rs 自动生成，切勿手改。\n\
         // 严格按 key 字典序排列，供运行时零重定位、零分配二分查找。\n\
         pub(crate) const ENTRY_COUNT: usize = {};\n\
         pub(crate) static BLOB: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/catalog.txt\"));\n\
         pub(crate) static OFFSETS: &[u32] = &[",
        catalog.len()
    )
    .expect("写入 catalog 头部失败");
    for chunk in offsets.chunks(16) {
        write!(writer, "    ").expect("写入缩进失败");
        for offset in chunk {
            write!(writer, "{offset},").expect("写入偏移失败");
        }
        writeln!(writer).expect("写入换行失败");
    }
    writeln!(writer, "];").expect("写入 catalog 尾部失败");
    writer.flush().expect("刷新 catalog.rs 失败");
}

struct PendingLeaf {
    key: String,
    zh: Option<String>,
    en: Option<String>,
}

fn flush_leaf(
    path: &Path,
    pending: &mut Option<PendingLeaf>,
    catalog: &mut BTreeMap<String, (String, String)>,
) {
    let Some(leaf) = pending.take() else {
        return;
    };
    let zh = leaf
        .zh
        .unwrap_or_else(|| panic!("{}: 键 `{}` 缺少源语言 `zh`", path.display(), leaf.key));
    let en = leaf.en.unwrap_or_default();
    if catalog.insert(leaf.key.clone(), (zh, en)).is_some() {
        panic!("{}: 重复的本地化键 `{}`", path.display(), leaf.key);
    }
}

/// 解析受限 TOML 子集：表头 `[a.b]`、内联叶子 `k = { zh = "...", en = "..." }`、
/// 展开叶子（表内直接 `zh = "..."` / `en = "..."`）以及顶层 `_version = N`。
fn parse_locale_file(path: &Path, text: &str, catalog: &mut BTreeMap<String, (String, String)>) {
    let mut current_table = String::new();
    let mut pending_leaf: Option<PendingLeaf> = None;

    for (index, raw_line) in text.lines().enumerate() {
        let line_no = index + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if line.starts_with('[') {
            flush_leaf(path, &mut pending_leaf, catalog);
            let mut cursor = Cursor::new(path, line_no, &line[1..]);
            cursor.skip_ws();
            let header = cursor.parse_key_path();
            cursor.skip_ws();
            cursor.expect_byte(b']');
            cursor.expect_eol();
            current_table = header;
            continue;
        }

        let mut cursor = Cursor::new(path, line_no, line);
        let key = cursor.parse_key_path();
        cursor.skip_ws();
        cursor.expect_byte(b'=');
        cursor.skip_ws();

        if current_table.is_empty() && key == "_version" {
            continue;
        }

        if cursor.peek() == Some(b'{') {
            flush_leaf(path, &mut pending_leaf, catalog);
            let full_key = join_key(&current_table, &key);
            let (zh, en) = parse_inline_leaf(&mut cursor, path, &full_key);
            cursor.expect_eol();
            if catalog.insert(full_key.clone(), (zh, en)).is_some() {
                panic!("{}: 重复的本地化键 `{full_key}`", path.display());
            }
        } else if matches!(cursor.peek(), Some(b'"' | b'\'')) {
            if current_table.is_empty() {
                panic!(
                    "{}:{line_no}: 顶层键 `{key}` 期望表结构，不能直接为字符串",
                    path.display()
                );
            }
            let value = cursor.parse_string();
            cursor.expect_eol();
            let entry = pending_leaf.get_or_insert_with(|| PendingLeaf {
                key: current_table.clone(),
                zh: None,
                en: None,
            });
            match key.as_str() {
                "zh" => {
                    if entry.zh.replace(value).is_some() {
                        panic!(
                            "{}:{line_no}: 键 `{}` 重复声明 `zh`",
                            path.display(),
                            entry.key
                        );
                    }
                }
                "en" => {
                    if entry.en.replace(value).is_some() {
                        panic!(
                            "{}:{line_no}: 键 `{}` 重复声明 `en`",
                            path.display(),
                            entry.key
                        );
                    }
                }
                other => panic!(
                    "{}:{line_no}: 键 `{}` 包含未支持的语言 `{other}`（仅允许 zh/en）",
                    path.display(),
                    entry.key
                ),
            }
        } else {
            panic!(
                "{}:{line_no}: 键 `{key}` 包含不支持的 TOML 值语法",
                path.display()
            );
        }
    }

    flush_leaf(path, &mut pending_leaf, catalog);
}

fn join_key(prefix: &str, suffix: &str) -> String {
    if prefix.is_empty() {
        suffix.to_owned()
    } else {
        format!("{prefix}.{suffix}")
    }
}

fn parse_inline_leaf(cursor: &mut Cursor<'_>, path: &Path, full_key: &str) -> (String, String) {
    cursor.expect_byte(b'{');
    let mut zh: Option<String> = None;
    let mut en: Option<String> = None;

    loop {
        cursor.skip_ws();
        if cursor.peek() == Some(b'}') {
            cursor.pos += 1;
            break;
        }
        let locale = cursor.parse_key_segment();
        cursor.skip_ws();
        cursor.expect_byte(b'=');
        cursor.skip_ws();
        let value = cursor.parse_string();
        match locale.as_str() {
            "zh" => {
                if zh.replace(value).is_some() {
                    panic!("{}: 键 `{full_key}` 重复声明 `zh`", path.display());
                }
            }
            "en" => {
                if en.replace(value).is_some() {
                    panic!("{}: 键 `{full_key}` 重复声明 `en`", path.display());
                }
            }
            other => panic!(
                "{}: 键 `{full_key}` 包含未支持的语言 `{other}`（仅允许 zh/en）",
                path.display()
            ),
        }
        cursor.skip_ws();
        match cursor.peek() {
            Some(b',') => cursor.pos += 1,
            Some(b'}') => {
                cursor.pos += 1;
                break;
            }
            _ => cursor.fail("内联表内期望 `,` 或 `}`"),
        }
    }

    let zh = zh.unwrap_or_else(|| panic!("{}: 键 `{full_key}` 缺少源语言 `zh`", path.display()));
    (zh, en.unwrap_or_default())
}

struct Cursor<'a> {
    path: &'a Path,
    line_no: usize,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(path: &'a Path, line_no: usize, src: &'a str) -> Self {
        Self {
            path,
            line_no,
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn fail(&self, msg: &str) -> ! {
        panic!("{}:{}: {msg}", self.path.display(), self.line_no);
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn expect_byte(&mut self, expected: u8) {
        if self.peek() == Some(expected) {
            self.pos += 1;
        } else {
            self.fail(&format!("期望字符 `{}`", expected as char));
        }
    }

    fn expect_eol(&mut self) {
        self.skip_ws();
        match self.peek() {
            None | Some(b'#') => {}
            Some(_) => self.fail("行尾存在未预期的多余字符"),
        }
    }

    fn parse_key_path(&mut self) -> String {
        let mut path = self.parse_key_segment();
        loop {
            self.skip_ws();
            if self.peek() != Some(b'.') {
                break;
            }
            self.pos += 1;
            self.skip_ws();
            path.push('.');
            path.push_str(&self.parse_key_segment());
        }
        path
    }

    fn parse_key_segment(&mut self) -> String {
        match self.peek() {
            Some(b'"' | b'\'') => self.parse_string(),
            Some(_) => {
                let start = self.pos;
                while matches!(
                    self.peek(),
                    Some(b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-')
                ) {
                    self.pos += 1;
                }
                if self.pos == start {
                    self.fail("期望合法 TOML 键名");
                }
                self.src[start..self.pos].to_owned()
            }
            None => self.fail("意外行尾，期望 TOML 键名"),
        }
    }

    fn parse_string(&mut self) -> String {
        match self.peek() {
            Some(b'\'') => {
                self.pos += 1;
                let start = self.pos;
                while let Some(b) = self.peek() {
                    if b == b'\'' {
                        let out = self.src[start..self.pos].to_owned();
                        self.pos += 1;
                        return out;
                    }
                    self.pos += 1;
                }
                self.fail("未闭合的单引号字符串");
            }
            Some(b'"') => {
                self.pos += 1;
                let mut out = String::new();
                while let Some(b) = self.peek() {
                    if b == b'"' {
                        self.pos += 1;
                        return out;
                    }
                    if b == b'\\' {
                        self.pos += 1;
                        let Some(esc) = self.peek() else {
                            self.fail("字符串转义不完整");
                        };
                        self.pos += 1;
                        match esc {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'b' => out.push('\u{0008}'),
                            b'f' => out.push('\u{000C}'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => out.push(self.parse_unicode_escape(4)),
                            b'U' => out.push(self.parse_unicode_escape(8)),
                            other => self.fail(&format!("未知转义符 `\\{}`", other as char)),
                        }
                    } else {
                        let ch = self.src[self.pos..].chars().next().expect("UTF-8 边界有效");
                        out.push(ch);
                        self.pos += ch.len_utf8();
                    }
                }
                self.fail("未闭合的双引号字符串");
            }
            _ => self.fail("期望字符串字面量"),
        }
    }

    fn parse_unicode_escape(&mut self, digits: usize) -> char {
        let end = self.pos + digits;
        if end > self.bytes.len() {
            self.fail("Unicode 转义位数不足");
        }
        let hex = &self.src[self.pos..end];
        self.pos = end;
        let code = u32::from_str_radix(hex, 16)
            .unwrap_or_else(|_| self.fail(&format!("无效 Unicode 转义 `{hex}`")));
        char::from_u32(code).unwrap_or_else(|| self.fail(&format!("非法 Unicode 标量值 `{hex}`")))
    }
}
