// 此模块以原始脚本嵌进已有沙盒。只读当前布局，不创建探测节点。
function inspectWidget({ mode, custom, canvas, palettes, failed }) {
  const findings = new Map();
  const add = (rule, index) => {
    if (!findings.has(rule)) findings.set(rule, index);
  };
  const html = document.documentElement;
  const body = document.body;
  if (failed) add("script", 0);
  if (!body) return { issues: [], partial: true };
  const walker = document.createTreeWalker(body, 1);
  const entries = [];
  const byNode = new Map();
  let standard = custom;
  let partial = false;
  const groups = new Map();
  const scrolling = (value) => value === "auto" || value === "scroll";
  const clipped = (value) => value === "clip" || value === "hidden";
  const complex = (v) => v && v !== "none";
  const isNative = mode === "native";
  const wide = html.clientWidth && html.scrollWidth > html.clientWidth + 2;
  const rootStyle = getComputedStyle(html);
  for (let node = body; node; node = walker.nextNode()) {
    if (entries.length === 199) {
      partial = true;
      break;
    }
    const parent = byNode.get(node.parentElement);
    const index = entries.length + 1;
    const css = getComputedStyle(node);
    const hidden =
      parent?.hidden ||
      node.hidden === true ||
      css.display === "none" ||
      css.visibility === "hidden" ||
      css.opacity === "0" ||
      node.getAttribute("aria-hidden") === "true";
    const uncertain =
      parent?.uncertain ||
      complex(css.transform) ||
      complex(css.filter) ||
      complex(css.clipPath) ||
      (css.opacity && css.opacity !== "1") ||
      (css.mixBlendMode && css.mixBlendMode !== "normal");
    const entry = { node, css, index, hidden, uncertain, parent };
    byNode.set(node, entry);
    entries.push(entry);
    if (hidden) continue;
    if (
      node.matches("svg,table,button,input,select,textarea,[role],[style],[onclick],a[href],style")
    )
      standard = true;
    if (
      node.matches(".moc-segments,.moc-tabs") ||
      (isNative && node.matches('[role="tablist"],[role="radiogroup"]'))
    )
      groups.set(node, []);
    if (
      node.matches("button,[role=tab],[role=radio]") &&
      !node.matches(":disabled,[aria-disabled=true]")
    )
      groups.get(node.parentElement)?.push(entry);
    const local =
      node.matches(
        ".moc-segments,.moc-tabs,.moc-button,.moc-card,.moc-slider,.moc-table,.moc-terminal,.moc-badge,.moc-tip,.moc-compare",
      ) || groups.has(node.parentElement);
    if (
      node === body &&
      wide &&
      ![rootStyle, css].some((s) => scrolling(s.overflowX) || scrolling(s.overflow))
    )
      add("overflow", 0);
    if (isNative || mode === "adaptive" || local) {
      for (const key of [
        "color",
        "backgroundColor",
        "background",
        "borderColor",
        "fill",
        "stroke",
      ]) {
        const ref = /^var\(\s*(--[\w-]+)\s*\)$/.exec(node.style?.[key]);
        if (ref && !css.getPropertyValue(ref[1]).trim()) add("variable", index);
      }
    }
  }
  const pairs = [];
  for (const [group, buttons] of groups) {
    if (
      !buttons.length ||
      group.getAttribute("aria-multiselectable") === "true" ||
      (partial && group.contains(entries.at(-1).node))
    )
      continue;
    const selected = buttons.filter(({ node }) =>
      node.matches('[aria-pressed="true"],[aria-selected="true"],[aria-checked="true"]'),
    );
    if (
      selected.length > 1 ||
      (!selected.length && group.matches("[data-moc-interactive],[role=tablist]"))
    )
      add("state", byNode.get(group).index);
    if (selected.length === 1 && buttons.length > 1)
      pairs.push([selected[0], buttons.find((b) => b !== selected[0])]);
  }
  if (standard || findings.size) {
    for (const [a, b] of pairs) {
      if (
        a.uncertain ||
        b.uncertain ||
        a.node.childElementCount ||
        b.node.childElementCount ||
        !a.node.clientWidth ||
        !b.node.clientWidth
      )
        continue;
      if (a.node.parentElement.matches('[aria-multiselectable="true"]')) continue;
      if (a.node.matches(":focus,:hover") || b.node.matches(":focus,:hover")) continue;
      if (
        [
          "color",
          "backgroundColor",
          "backgroundImage",
          "border",
          "outline",
          "boxShadow",
          "fontWeight",
          "fontStyle",
          "textDecoration",
          "opacity",
        ].every((key) => a.css[key] === b.css[key]) &&
        !complex(a.css.backgroundImage) &&
        (isNative || a.node.parentElement.matches("[data-moc-interactive]"))
      )
        add("selection", a.index);
    }
    const base = backdrop(rootStyle, color(canvas));
    for (const entry of entries) {
      const { node, css, index, hidden, uncertain, parent } = entry;
      if (hidden || uncertain) continue;
      entry.bg = backdrop(css, parent ? parent.bg : base);
      if (node.localName === "svg") {
        if (svgOverflow(node, css)) add("svg", index);
        continue;
      }
      if (
        node.namespaceURI !== "http://www.w3.org/1999/xhtml" ||
        node.matches("script,style,canvas,template,textarea,select,input,video,pre,code")
      )
        continue;
      const { clientWidth: w, clientHeight: h } = node;
      if (
        !parent?.parent &&
        !scrolling(css.overflowX) &&
        ((node.style.minWidth.endsWith("px") && parseFloat(node.style.minWidth) > 360) ||
          (node.style.width.endsWith("px") &&
            parseFloat(node.style.width) > 360 &&
            !node.style.maxWidth))
      )
        add("narrow", index);
      if ((!w || !h) && (css.display !== "inline" || !node.getClientRects().length)) continue;
      // 只检查直接文字，不把子图标、表格或滚动内容当成被裁剪的文字。
      let hasText = false;
      let count = 0;
      for (let child = node.firstChild; child; child = child.nextSibling) {
        if (++count > 32) {
          partial = true;
          break;
        }
        if (child.nodeType === 3 && /\S/.test(child.nodeValue.slice(0, 256))) {
          hasText = true;
          break;
        }
      }
      if (!hasText) continue;
      const cutX = clipped(css.overflowX) || clipped(css.overflow);
      const cutY = clipped(css.overflowY) || clipped(css.overflow);
      if (
        !node.childElementCount &&
        css.textOverflow !== "ellipsis" &&
        !(parseInt(css.webkitLineClamp, 10) > 0) &&
        !complex(css.maskImage) &&
        ((cutX && node.scrollWidth > w + 2) || (cutY && node.scrollHeight > h + 2))
      )
        add("clip", index);
      const size = parseFloat(css.fontSize);
      const shadow = complex(css.textShadow) && color(css.textShadow)?.[3] !== 0;
      if (!(size > 0) || shadow || node.matches(":disabled,[aria-disabled=true]") || !entry.bg)
        continue;
      const min = size >= 24 || (size >= 18.66 && parseFloat(css.fontWeight) >= 700) ? 3 : 4.5;
      if (poorContrast(color(css.color), entry.bg, min)) add("contrast", index);
      // 只推算直接引用的已知令牌对，不切换主题、不拿静态推算当实测。
      if (isNative || mode === "adaptive") {
        const fg = /^var\((--[\w-]+)\)$/.exec(node.style.color)?.[1];
        const bg = /^var\((--[\w-]+)\)$/.exec(
          node.style.backgroundColor || node.style.background,
        )?.[1];
        if (
          fg &&
          bg &&
          palettes.some((p) =>
            poorContrast(color(p[fg]), over(color(p[bg]), color(p["--widget-stage"])), min),
          )
        )
          add("palette", index);
      }
    }
  }
  const issues = [...findings]
    .sort(
      ([a], [b]) =>
        Number(a === "narrow" || a === "palette") - Number(b === "narrow" || b === "palette"),
    )
    .slice(0, 5);
  return { issues, partial: partial || findings.size > 5 };
}

function color(value) {
  if (!value) return null;
  if (value === "transparent") return [0, 0, 0, 0];
  if (/^#[0-9a-f]{6}$/i.test(value))
    return [1, 3, 5].map((i) => parseInt(value.slice(i, i + 2), 16)).concat(1);
  const match = /^rgba?\(\s*([\d.]+)[, ]+([\d.]+)[, ]+([\d.]+)(?:\s*[,/]\s*([\d.]+))?\s*\)$/.exec(
    value,
  );
  return match ? [+match[1], +match[2], +match[3], +(match[4] ?? 1)] : null;
}
function over(fg, bg) {
  if (!fg || fg[3] === 1) return fg;
  if (!bg || bg[3] !== 1) return null;
  return [0, 1, 2].map((i) => fg[i] * fg[3] + bg[i] * (1 - fg[3])).concat(1);
}
function backdrop(css, bg) {
  if (
    (css.backgroundImage && css.backgroundImage !== "none") ||
    (css.backdropFilter && css.backdropFilter !== "none")
  )
    return null;
  return over(color(css.backgroundColor), bg);
}
function poorContrast(fg, bg, min) {
  if (!fg || !bg || !fg[3]) return false;
  function luminance(rgb) {
    const [r, g, b] = rgb
      .map((n) => n / 255)
      .map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
    return r * 0.2126 + g * 0.7152 + b * 0.0722 + 0.05;
  }
  const ratio = luminance(over(fg, bg)) / luminance(bg);
  return Math.max(ratio, 1 / ratio) < min;
}
function svgOverflow(node, css) {
  if (!node.hasAttribute("viewBox")) return false;
  const box = node.viewBox?.baseVal;
  if (!box) return false;
  if (box.width <= 0 || box.height <= 0) return true;
  if (css.overflow === "visible" || !node.matches('[role="img"], [aria-label]') || !node.getBBox)
    return false;
  try {
    const b = node.getBBox();
    return (
      b.width > 0 &&
      b.height > 0 &&
      (b.x < box.x - 1 ||
        b.y < box.y - 1 ||
        b.x + b.width > box.x + box.width + 1 ||
        b.y + b.height > box.y + box.height + 1)
    );
  } catch {
    return false;
  }
}
