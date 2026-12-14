//! `@` 附件注入块的外壳标记与无状态解析函数。

/// 注入块的外壳标记。
pub const ATTACHMENT_OPEN: &str = "<moc-attachment";
pub const ATTACHMENT_CLOSE: &str = "</moc-attachment>";

/// `<moc-attachment>` 注入块的解析视图。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attachment<'a> {
    /// 解析后的绝对路径；图片标签块没有路径。
    pub path: Option<&'a str>,
    /// `file` / `dir` / `image`。
    pub kind: &'a str,
    /// 本条消息内的 `#` 引用名：按路径引用的文件是 `#<name>`，图片标签是 `#<序号>`。
    pub reference: Option<&'a str>,
    pub body: &'a str,
}

/// 生成一个注入块：`path` 用解析后的绝对路径，`kind` 是 `file`/`dir`。
pub fn wrap_attachment(path: &str, kind: &str, body: &str) -> String {
    let escaped = path.replace('"', "");
    format!("{ATTACHMENT_OPEN} path=\"{escaped}\" kind=\"{kind}\">\n{body}\n{ATTACHMENT_CLOSE}")
}

/// 文件引用标签；媒体原文只在对应的内容块中提供。
pub fn wrap_reference(path: &str, name: &str, size: u64, media: bool) -> String {
    let path = path.replace('"', "");
    let name = name.replace('"', "");
    let note = if media {
        ""
    } else {
        "Attached by reference and not inlined; read it with tools if needed.\n"
    };
    format!(
        "{ATTACHMENT_OPEN} path=\"{path}\" kind=\"file\" ref=\"#{name}\">\n[#{name}] {path} ({size} bytes)\n{note}{ATTACHMENT_CLOSE}"
    )
}

/// 图片标签：紧挨在第 `index` 张图片前面，让正文里的 `#index` 有明确指向。
pub fn wrap_image_label(index: usize) -> String {
    format!(
        "{ATTACHMENT_OPEN} kind=\"image\" ref=\"#{index}\">\n[Image #{index}]\n{ATTACHMENT_CLOSE}"
    )
}

/// 剥掉注入块外壳；非注入块返回 `None`。
pub fn parse_attachment(text: &str) -> Option<Attachment<'_>> {
    let text = text.strip_prefix(ATTACHMENT_OPEN)?;
    let (header, rest) = text.split_once(">\n")?;
    let body = rest.strip_suffix(&format!("\n{ATTACHMENT_CLOSE}"))?;
    Some(Attachment {
        path: attr(header, "path"),
        kind: attr(header, "kind")?,
        reference: attr(header, "ref"),
        body,
    })
}

/// 是不是注入块（不要求内容完整可解析）。
pub fn is_attachment(text: &str) -> bool {
    text.starts_with(ATTACHMENT_OPEN) && text.ends_with(ATTACHMENT_CLOSE)
}

/// 分页投影用的占位 stub：保留头尾外壳让附件仍可被解析成 chip，
/// 正文压成一行省略号，避免注入内容挤占整个消息的字节预算。
pub fn stub_attachment(text: &str) -> Option<String> {
    if !is_attachment(text) {
        return None;
    }
    let header_end = text.find(">\n")?;
    let header = &text[..header_end + 1];
    Some(format!("{header}\n…\n{ATTACHMENT_CLOSE}"))
}

fn attr<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let start = header.find(&key)? + key.len();
    let end = header[start..].find('"')? + start;
    Some(&header[start..end])
}
