type Design = "native" | "adaptive" | "creative" | "legacy";
type Tag = { start: number; end: number };

// 不让 DOMParser 预加载作者资源，也不重新序列化作者文档。只认完整起始标签和独立属性。
export function widgetDesign(source: string, tailwind = true) {
  const tag = /<(\/?[a-z][\w:.-]*|!doctype)(?=[\s/>])((?:[^"'<>]|"[^"]*"|'[^']*')*)>/iy;
  const attr = /\s+([^\s"'<>/=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'<>`=]+)))?/gy;
  let root = true;
  let mode: Design = "legacy";
  let optIn = false;
  let external = false;
  let controls = false;
  let behavior = false;
  let custom = false;
  let html: Tag | undefined;
  let head: Tag | undefined;
  let doctype = 0;
  let title = false;
  let pos = 0;
  while (pos < source.length) {
    const start = source.indexOf("<", pos);
    if (start < 0) break;
    if (root && source.slice(pos, start).trim()) root = false;
    if (source.startsWith("<!--", start)) {
      const end = source.indexOf("-->", start + 4);
      if (end < 0) break;
      pos = end + 3;
      continue;
    }
    tag.lastIndex = start;
    const match = tag.exec(source);
    if (!match) {
      root = false;
      pos = start + 1;
      continue;
    }
    pos = tag.lastIndex;
    const name = match[1].toLowerCase();
    if (root && name === "!doctype") doctype = pos;
    if (root && name === "html") html = { start, end: pos };
    if (name === "head" && !head && (root || html)) head = { start, end: pos };
    if (name === "title") title = true;
    const attrs = match[2];
    let design: string | undefined;
    let tw: string | undefined;
    let valid = true;
    attr.lastIndex = 0;
    for (;;) {
      const offset = attr.lastIndex;
      const field = attr.exec(attrs);
      if (!field) {
        if (!/^\s*\/?$/.test(attrs.slice(offset))) valid = false;
        break;
      }
      const key = field[1].toLowerCase();
      const value = field[2] ?? field[3] ?? field[4] ?? "";
      if (key === "data-moc-design") {
        if (design !== undefined) valid = false;
        design = value;
      }
      if (key === "data-moc-tailwind") {
        if (tw !== undefined) valid = false;
        tw = value;
      }
      if (key === "src" && name === "script" && /tailwind/i.test(value)) external = true;
      if (
        key === "class" &&
        /(?:^|\s)moc-(?:button|segments|tabs|card|badge|tip|slider|table|terminal|compare|recommended)(?:\s|$)/.test(
          value,
        )
      )
        controls = true;
      if (key === "data-moc-interactive") behavior = true;
      if (key === "style") custom = true;
    }
    if (root && !/^(?:!doctype|\/?head|meta|base|link|script|style|title|noscript)$/.test(name)) {
      root = false;
      if (valid && (design === "creative" || design === "adaptive" || design === "native")) {
        mode = design;
        optIn = tw === "true";
      }
    }
    if (name === "style" || name === "link") custom = true;
    if (/^(?:script|style|title|textarea|noscript|xmp|iframe)$/.test(name)) {
      const close = new RegExp(`</${name}\\s*>`, "ig");
      close.lastIndex = pos;
      if (!close.exec(source)) break;
      pos = close.lastIndex;
    }
  }
  const creative = mode === "creative";
  const inject = !external && (creative ? optIn : tailwind);
  return {
    mode,
    creative,
    inject,
    expectTailwind: inject || external,
    controls,
    behavior,
    custom,
    html,
    head,
    doctype,
    title,
  };
}
