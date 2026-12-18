// Isolated World 感知与定位代理：注入目标页独立 V8 World，零污染页面全局对象。
(() => {
  if (globalThis.__mocPageAgent && globalThis.__mocPageAgent.__version === 3) {
    return;
  }

  // —— 事务级 DOM 缓存：避免 snapshot / evalChain 期间重复触发 getComputedStyle / getBoundingClientRect 回流 ——
  let activeDomCache = null;

  function withDomCache(fn) {
    if (activeDomCache) return fn();
    activeDomCache = {
      styles: new WeakMap(),
      rects: new WeakMap(),
      inert: new WeakMap(),
    };
    try {
      return fn();
    } finally {
      activeDomCache = null;
    }
  }

  function cachedStyle(el) {
    if (activeDomCache && activeDomCache.styles.has(el)) {
      return activeDomCache.styles.get(el);
    }
    let st = null;
    try {
      st = getComputedStyle(el);
    } catch {
      st = null;
    }
    if (activeDomCache) activeDomCache.styles.set(el, st);
    return st;
  }

  function cachedRect(el) {
    if (activeDomCache && activeDomCache.rects.has(el)) {
      return activeDomCache.rects.get(el);
    }
    const r = el.getBoundingClientRect();
    if (activeDomCache) activeDomCache.rects.set(el, r);
    return r;
  }

  function isInert(el) {
    if (!el || !(el instanceof Element)) return false;
    if (activeDomCache && activeDomCache.inert.has(el)) {
      return activeDomCache.inert.get(el);
    }
    let inert = false;
    try {
      inert = Boolean(el.inert || (typeof el.closest === "function" && el.closest("[inert]")));
    } catch {
      inert = false;
    }
    if (activeDomCache) activeDomCache.inert.set(el, inert);
    return inert;
  }

  function normalizedUrlKey() {
    try {
      return `${location.origin}${location.pathname}`;
    } catch {
      return "";
    }
  }

  // —— 工具函数：哈希、文本净化与正则反序列化 ——

  function fnv1a(str) {
    let h = 0x811c9dc5;
    for (let i = 0; i < str.length; i++) {
      h ^= str.charCodeAt(i);
      h = Math.imul(h, 0x01000193);
    }
    return (h >>> 0).toString(16);
  }

  // 剔除不可见控制/零宽/Unicode Tag 字符，并转义伪造内容边界标签，缓解网页提示注入。
  function sanitizeText(raw, maxLen = 200) {
    if (raw == null) return "";
    let s = String(raw);
    // 剔除零宽字符、双向覆盖符、BOM 与 Unicode Tag 区块 (U+E0000..U+E007F)
    s = s.replace(/[\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/g, "");
    s = s.replace(/\uDB40[\uDC00-\uDC7F]/g, "");
    s = s.replace(/[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]/g, "");
    s = s.replace(/\s+/g, " ").trim();
    s = s.replace(/<\/?untrusted_page_content>/gi, (m) => m.replace(/</g, "&lt;").replace(/>/g, "&gt;"));
    if (maxLen > 0 && s.length > maxLen) {
      s = s.slice(0, maxLen) + "…";
    }
    return s;
  }

  function yamlQuote(str) {
    return JSON.stringify(str);
  }

  function makeMatcher(pattern, exact = false) {
    if (pattern == null) return null;
    if (typeof pattern === "object" && typeof pattern.__regex === "string") {
      try {
        const re = new RegExp(pattern.__regex, typeof pattern.flags === "string" ? pattern.flags : "");
        return (value) => re.test(String(value ?? ""));
      } catch {
        return () => false;
      }
    }
    const needle = String(pattern).trim();
    if (exact) {
      return (value) => String(value ?? "").trim() === needle;
    }
    const lower = needle.toLowerCase();
    return (value) => String(value ?? "").toLowerCase().includes(lower);
  }

  // —— 稳定 WeakRef 引用表（同一 DOM 节点跨快照保持相同 ref=eN；跨域 iframe 使用 fN） ——

  let nextRefNum = 1;
  const elToRef = new WeakMap();
  const refTable = new Map(); // ref -> { weak: WeakRef<Element>, sig, role, name, urlKey }
  let refBoundUrlKey = normalizedUrlKey();

  function syncRefUrlBinding() {
    const cur = normalizedUrlKey();
    if (cur && refBoundUrlKey && cur !== refBoundUrlKey) {
      refTable.clear();
    }
    if (cur) refBoundUrlKey = cur;
  }

  let nextFrameNum = 1;
  const iframeToId = new WeakMap();
  const iframeTable = new Map(); // fN -> WeakRef<HTMLIFrameElement>

  function assignIframeId(iframe) {
    const existing = iframeToId.get(iframe);
    if (existing) {
      iframeTable.set(existing, new WeakRef(iframe));
      return existing;
    }
    const id = `f${nextFrameNum++}`;
    iframeToId.set(iframe, id);
    iframeTable.set(id, new WeakRef(iframe));
    return id;
  }

  function resolveIframe(frameId) {
    const weak = iframeTable.get(frameId);
    if (!weak) return null;
    const el = weak.deref();
    return el && el.isConnected ? el : null;
  }

  function assignRef(el, role, name) {
    syncRefUrlBinding();
    const ref = elToRef.get(el) || `e${nextRefNum++}`;
    elToRef.set(el, ref);
    refTable.set(ref, {
      weak: new WeakRef(el),
      sig: fnv1a(`${role}\0${name}`),
      role,
      name,
      urlKey: refBoundUrlKey,
    });
    return ref;
  }

  // —— DOM / Shadow DOM / 同源 iframe 语义解析 ——

  const INTERACTIVE_ROLES = new Set([
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "listbox",
    "option",
    "checkbox",
    "radio",
    "switch",
    "slider",
    "spinbutton",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "treeitem",
  ]);

  const STRUCTURAL_ROLES = new Set([
    "heading",
    "navigation",
    "main",
    "banner",
    "contentinfo",
    "complementary",
    "form",
    "region",
    "search",
    "dialog",
    "alertdialog",
    "alert",
    "status",
    "list",
    "listitem",
    "table",
    "row",
    "cell",
    "columnheader",
    "rowheader",
    "tablist",
    "tabpanel",
    "menu",
    "menubar",
    "toolbar",
    "img",
    "article",
    "section",
  ]);

  const SKIP_TAGS = new Set([
    "SCRIPT",
    "STYLE",
    "NOSCRIPT",
    "TEMPLATE",
    "META",
    "LINK",
    "HEAD",
    "TITLE",
    "BR",
    "WBR",
  ]);

  function implicitRole(el) {
    const explicit = el.getAttribute("role");
    if (explicit) {
      const first = explicit.trim().split(/\s+/)[0].toLowerCase();
      if (first) return first;
    }
    const tag = el.tagName;
    switch (tag) {
      case "A":
        return el.hasAttribute("href") ? "link" : null;
      case "BUTTON":
      case "SUMMARY":
        return "button";
      case "INPUT": {
        const type = (el.getAttribute("type") || "text").toLowerCase();
        if (type === "hidden") return null;
        if (type === "button" || type === "submit" || type === "reset" || type === "image") return "button";
        if (type === "checkbox") return "checkbox";
        if (type === "radio") return "radio";
        if (type === "range") return "slider";
        if (type === "number") return "spinbutton";
        if (type === "search") return "searchbox";
        return "textbox";
      }
      case "TEXTAREA":
        return "textbox";
      case "SELECT":
        return el.multiple || Number(el.size) > 1 ? "listbox" : "combobox";
      case "OPTION":
        return "option";
      case "H1":
      case "H2":
      case "H3":
      case "H4":
      case "H5":
      case "H6":
        return "heading";
      case "NAV":
        return "navigation";
      case "MAIN":
        return "main";
      case "HEADER":
        return "banner";
      case "FOOTER":
        return "contentinfo";
      case "ASIDE":
        return "complementary";
      case "FORM":
        return "form";
      case "DIALOG":
        return "dialog";
      case "UL":
      case "OL":
        return "list";
      case "LI":
        return "listitem";
      case "TABLE":
        return "table";
      case "TR":
        return "row";
      case "TD":
        return "cell";
      case "TH":
        return "columnheader";
      case "IMG":
        return el.getAttribute("alt") ? "img" : null;
      case "ARTICLE":
        return "article";
      case "SECTION":
        return el.hasAttribute("aria-label") || el.hasAttribute("aria-labelledby") ? "region" : null;
      default:
        break;
    }
    if (el.isContentEditable) return "textbox";
    if (isClickableFallback(el)) return "button";
    return null;
  }

  function hasInteractiveAncestor(el) {
    let cur = el.parentElement;
    let steps = 0;
    while (cur && steps < 12) {
      steps++;
      const tag = cur.tagName;
      if (
        tag === "BUTTON" ||
        tag === "SUMMARY" ||
        tag === "SELECT" ||
        tag === "TEXTAREA" ||
        tag === "INPUT" ||
        (tag === "A" && cur.hasAttribute("href"))
      ) {
        return true;
      }
      const explicit = cur.getAttribute("role");
      if (explicit) {
        const first = explicit.trim().split(/\s+/)[0].toLowerCase();
        if (INTERACTIVE_ROLES.has(first)) return true;
      }
      if (
        cur.hasAttribute("onclick") ||
        cur.hasAttribute("data-action") ||
        cur.hasAttribute("jsaction") ||
        (cur.hasAttribute("tabindex") && Number(cur.getAttribute("tabindex")) >= 0)
      ) {
        return true;
      }
      try {
        // cursor: pointer 会向子孙继承；若父元素同样为 pointer 且尺寸合理，不再给子元素重复标 button
        const pStyle = cachedStyle(cur);
        if (pStyle && pStyle.cursor === "pointer") {
          const pRect = cachedRect(cur);
          if (pRect.width > 0 && pRect.height > 0 && pRect.width <= 640 && pRect.height <= 180) {
            return true;
          }
        }
      } catch {
        // ignore
      }
      cur = cur.parentElement;
    }
    return false;
  }

  function isClickableFallback(el) {
    if (
      el.hasAttribute("onclick") ||
      el.hasAttribute("data-action") ||
      el.hasAttribute("jsaction") ||
      (el.hasAttribute("tabindex") && Number(el.getAttribute("tabindex")) >= 0)
    ) {
      return true;
    }
    try {
      const style = cachedStyle(el);
      if (style && style.cursor === "pointer") {
        // 避免把大容器 div 或可点击容器内部继承了 pointer 的 span/svg 误标为重复按钮
        if (hasInteractiveAncestor(el)) {
          return false;
        }
        const rect = cachedRect(el);
        if (rect.width > 0 && rect.height > 0 && rect.width <= 640 && rect.height <= 180) {
          return true;
        }
      }
    } catch {
      // 忽略离屏/跨文档样式异常
    }
    return false;
  }

  function isSensitiveInput(el) {
    if (el.tagName !== "INPUT") return false;
    const type = (el.getAttribute("type") || "").toLowerCase();
    if (type === "password") return true;
    const ac = (el.getAttribute("autocomplete") || "").toLowerCase();
    if (
      ac.includes("password") ||
      ac.includes("cc-") ||
      ac.includes("one-time-code") ||
      ac.includes("webauthn")
    ) {
      return true;
    }
    return false;
  }

  function labelForElement(el) {
    const root = el.getRootNode();
    const id = el.getAttribute("id");
    if (id && root && typeof root.querySelector === "function") {
      try {
        const lbl = root.querySelector(`label[for="${CSS.escape(id)}"]`);
        if (lbl) return sanitizeText(lbl.innerText || lbl.textContent || "", 160);
      } catch {
        // ignore selector escape error
      }
    }
    const wrapping = el.closest && el.closest("label");
    if (wrapping) {
      return sanitizeText(wrapping.innerText || wrapping.textContent || "", 160);
    }
    return "";
  }

  function accessibleName(el) {
    const labelledBy = el.getAttribute("aria-labelledby");
    if (labelledBy) {
      const root = el.getRootNode();
      const parts = labelledBy
        .trim()
        .split(/\s+/)
        .map((id) => {
          const target = root && typeof root.getElementById === "function" ? root.getElementById(id) : document.getElementById(id);
          return target ? sanitizeText(target.innerText || target.textContent || "", 120) : "";
        })
        .filter(Boolean);
      if (parts.length) return sanitizeText(parts.join(" "), 180);
    }
    const ariaLabel = el.getAttribute("aria-label");
    if (ariaLabel && ariaLabel.trim()) return sanitizeText(ariaLabel, 180);

    const tag = el.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
      const lbl = labelForElement(el);
      if (lbl) return lbl;
      const placeholder = el.getAttribute("placeholder");
      if (placeholder && placeholder.trim()) return sanitizeText(placeholder, 160);
      if (tag === "INPUT") {
        const type = (el.getAttribute("type") || "text").toLowerCase();
        if (type === "button" || type === "submit" || type === "reset") {
          const val = el.value;
          if (val) return sanitizeText(val, 160);
        }
      }
      const title = el.getAttribute("title");
      if (title && title.trim()) return sanitizeText(title, 160);
      const nameAttr = el.getAttribute("name");
      if (nameAttr && nameAttr.trim()) return sanitizeText(nameAttr, 120);
      return "";
    }
    if (tag === "IMG") {
      return sanitizeText(el.getAttribute("alt") || el.getAttribute("title") || "", 160);
    }
    const title = el.getAttribute("title");
    const text = sanitizeText(directOrCompactText(el), 160);
    return text || sanitizeText(title || "", 160);
  }

  function directOrCompactText(el) {
    if (el.tagName === "SELECT") return "";
    const txt = (el.innerText ?? el.textContent ?? "").trim();
    return txt;
  }

  function isElementVisible(el) {
    if (!el || !el.isConnected) return false;
    if (el.hasAttribute("hidden")) return false;
    if (el.getAttribute("aria-hidden") === "true") return false;
    if (isInert(el)) return false;
    const style = cachedStyle(el);
    if (!style || style.display === "none" || style.visibility === "hidden" || style.visibility === "collapse") {
      return false;
    }
    if (parseFloat(style.opacity) === 0) return false;
    const rect = cachedRect(el);
    if (rect.width <= 0 && rect.height <= 0) return false;
    return true;
  }

  function frameChainOffset(el) {
    let ox = 0;
    let oy = 0;
    try {
      let win = el.ownerDocument && el.ownerDocument.defaultView;
      let hops = 0;
      while (win && win !== window && hops < 8) {
        hops++;
        const fe = win.frameElement;
        if (!fe) break;
        const fr = fe.getBoundingClientRect();
        ox += fr.left;
        oy += fr.top;
        win = fe.ownerDocument && fe.ownerDocument.defaultView;
      }
    } catch {
      // 跨域 frame 由宿主侧叠加偏移
    }
    return { x: ox, y: oy };
  }

  function elementGeom(el) {
    const rawRect = cachedRect(el);
    const off = frameChainOffset(el);
    const rect = {
      left: rawRect.left + off.x,
      top: rawRect.top + off.y,
      right: rawRect.right + off.x,
      bottom: rawRect.bottom + off.y,
      width: rawRect.width,
      height: rawRect.height,
    };
    const vw = window.innerWidth || document.documentElement.clientWidth || 1280;
    const vh = window.innerHeight || document.documentElement.clientHeight || 800;
    const offscreen = rect.bottom < 0 || rect.top > vh || rect.right < 0 || rect.left > vw;
    const docWin = (el.ownerDocument && el.ownerDocument.defaultView) || window;
    const localVw = docWin.innerWidth || vw;
    const localVh = docWin.innerHeight || vh;
    const localCx = Math.min(Math.max(rawRect.left + rawRect.width / 2, 0), Math.max(0, localVw - 1));
    const localCy = Math.min(Math.max(rawRect.top + rawRect.height / 2, 0), Math.max(0, localVh - 1));
    let occluded = false;
    if (!offscreen && rawRect.width > 0 && rawRect.height > 0) {
      try {
        const root = el.getRootNode();
        const doc = el.ownerDocument || document;
        const stack =
          root && typeof root.elementsFromPoint === "function"
            ? root.elementsFromPoint(localCx, localCy)
            : doc.elementsFromPoint(localCx, localCy);
        if (stack && stack.length > 0) {
          const top = stack.find((node) => !node.hasAttribute || !node.hasAttribute("data-moc-ignore"));
          if (top && top !== el && !el.contains(top) && !top.contains(el)) {
            occluded = true;
          }
        }
      } catch {
        // 忽略跨 shadow/frame 检测失败
      }
    }
    return {
      rect: {
        x: Math.round(rect.left * 10) / 10,
        y: Math.round(rect.top * 10) / 10,
        width: Math.round(rect.width * 10) / 10,
        height: Math.round(rect.height * 10) / 10,
      },
      center: {
        x: Math.round((rect.left + rect.width / 2) * 10) / 10,
        y: Math.round((rect.top + rect.height / 2) * 10) / 10,
      },
      offscreen,
      occluded,
    };
  }

  function childElements(node) {
    const out = [];
    if (node instanceof Element) {
      if (node.tagName === "SLOT" && typeof node.assignedElements === "function") {
        const assigned = node.assignedElements({ flatten: true });
        if (assigned.length) return assigned;
      }
      if (node.shadowRoot) {
        for (const child of node.shadowRoot.children) out.push(child);
      }
      if (node.tagName === "IFRAME") {
        try {
          if (node.contentDocument && node.contentDocument.body) {
            out.push(node.contentDocument.body);
          }
        } catch {
          // 跨域 iframe 由 CDP OOPIF 单独处理，此处静默跳过
        }
      }
    }
    if (node.children) {
      for (const child of node.children) out.push(child);
    }
    return out;
  }

  function collectAllElements(root, out = []) {
    const start = root || document.body || document.documentElement;
    if (!start) return out;
    const stack = [start];
    while (stack.length) {
      const cur = stack.pop();
      if (!(cur instanceof Element)) continue;
      if (SKIP_TAGS.has(cur.tagName)) continue;
      out.push(cur);
      const children = childElements(cur);
      for (let i = children.length - 1; i >= 0; i--) {
        stack.push(children[i]);
      }
    }
    return out;
  }

  // —— 紧凑 ARIA YAML 快照 ——

  function snapshot(opts = {}) {
    return withDomCache(() => snapshotInner(opts));
  }

  function snapshotInner(opts = {}) {
    syncRefUrlBinding();
    // 稳定引用只保留当前仍挂载的节点，避免长会话积累已离开页面的弱引用条目。
    for (const [ref, entry] of refTable) if (!entry.weak.deref()?.isConnected) refTable.delete(ref);
    for (const [ref, entry] of iframeTable) if (!entry.deref()?.isConnected) iframeTable.delete(ref);
    const maxDepth = typeof opts.maxDepth === "number" ? opts.maxDepth : 14;
    const maxChars = typeof opts.maxChars === "number" ? opts.maxChars : 24000;
    const refPrefix = typeof opts.refPrefix === "string" ? opts.refPrefix : "";
    const maxSiblings = 60;
    let root = document.body || document.documentElement;
    const refToken =
      opts.ref ||
      (typeof opts.selector === "string" && /^e\d+$/.test(opts.selector.trim())
        ? opts.selector.trim()
        : null);
    if (refToken) {
      const found = resolveRef(refToken);
      if (!found) {
        throw new Error(`Snapshot ref "${refToken}" not found or detached`);
      }
      root = found;
    } else if (opts.selector) {
      const found = document.querySelector(opts.selector);
      if (!found) {
        throw new Error(`Snapshot selector "${opts.selector}" matched 0 elements`);
      }
      root = found;
    }

    const lines = [];
    const oopifs = [];
    let totalChars = 0;
    let truncated = false;
    const activeEl = deepActiveElement();

    function pushLine(line) {
      if (totalChars + line.length + 1 > maxChars) {
        truncated = true;
        return false;
      }
      lines.push(line);
      totalChars += line.length + 1;
      return true;
    }

    function directOwnText(el) {
      let buf = "";
      for (const node of el.childNodes) {
        if (node.nodeType === Node.TEXT_NODE) {
          buf += " " + (node.nodeValue || "");
        }
      }
      return sanitizeText(buf, 160);
    }

    function isEditable(el) {
      if (el.isContentEditable) return true;
      if (el.tagName === "TEXTAREA") return !el.disabled && !el.readOnly;
      if (el.tagName === "INPUT") {
        const type = (el.getAttribute("type") || "text").toLowerCase();
        return (
          !["checkbox", "radio", "button", "submit", "reset", "file", "image", "hidden"].includes(type) &&
          !el.disabled &&
          !el.readOnly
        );
      }
      return false;
    }

    function renderNode(el, depth, parentName) {
      if (truncated || depth > maxDepth) return;
      if (!(el instanceof Element) || SKIP_TAGS.has(el.tagName)) return;
      if (!isElementVisible(el)) return;

      // 所有 iframe 都由宿主按 CDP frameId 递归读取，避免跨 realm 类型判断与跨域盲区。
      if (el.tagName === "IFRAME") {
        const fid = assignIframeId(el);
        const title = sanitizeText(el.getAttribute("title") || el.getAttribute("name") || "", 120);
        const line = "  ".repeat(depth) + "- iframe " + yamlQuote(title) + " [frame=" + refPrefix + fid + "]";
        if (!pushLine(line)) return;
        oopifs.push({ frameId: fid, depth: depth + 1, lineIndex: lines.length - 1 });
        return;
      }

      const role = implicitRole(el);
      const isInteractive = role && INTERACTIVE_ROLES.has(role);
      const isStructural = role && STRUCTURAL_ROLES.has(role);
      const children = childElements(el);

      let nextDepth = depth;
      let nextParentName = parentName;

      if (isInteractive || isStructural) {
        const name = accessibleName(el);
        const flags = [];
        if (isInteractive) {
          const ref = assignRef(el, role, name);
          flags.push(`[ref=${refPrefix}${ref}]`);
          const geom = elementGeom(el);
          if (geom.offscreen) flags.push("[offscreen]");
          else if (geom.occluded) flags.push("[occluded]");
        } else if (role === "heading" && /^H([1-6])$/.test(el.tagName)) {
          flags.push(`[level=${el.tagName[1]}]`);
        }
        if (el === activeEl) flags.push("[active]");
        if (el.disabled || el.getAttribute("aria-disabled") === "true") flags.push("[disabled]");
        if (el.required || el.getAttribute("aria-required") === "true") flags.push("[required]");
        if (role === "checkbox" || role === "radio" || role === "switch") {
          const checked = el.checked || el.getAttribute("aria-checked") === "true";
          if (checked) flags.push("[checked]");
        }
        if (el.getAttribute("aria-selected") === "true" || el.selected) flags.push("[selected]");
        const expanded = el.getAttribute("aria-expanded");
        if (expanded === "true" || expanded === "false") flags.push(`[expanded=${expanded}]`);

        // 值呈现（密码与敏感输入脱敏）
        let valueStr = "";
        if (el.tagName === "INPUT" || el.tagName === "TEXTAREA") {
          const type = (el.getAttribute("type") || "text").toLowerCase();
          if (!["checkbox", "radio", "button", "submit", "reset", "image"].includes(type)) {
            const rawVal = el.value || "";
            if (rawVal) {
              valueStr = isSensitiveInput(el) ? "[REDACTED]" : sanitizeText(rawVal, 100);
            }
          }
        } else if (el.tagName === "SELECT" && el.selectedOptions && el.selectedOptions.length) {
          valueStr = sanitizeText(
            Array.from(el.selectedOptions)
              .map((o) => o.textContent || o.value)
              .join(", "),
            100,
          );
        }

        const indent = "  ".repeat(depth);
        let line = `${indent}- ${role}`;
        if (name && name !== parentName) {
          line += ` ${yamlQuote(name)}`;
        }
        if (valueStr) {
          line += ` value=${yamlQuote(valueStr)}`;
        }
        if (el.tagName === "A" && el.getAttribute("href")) {
          const href = sanitizeText(el.getAttribute("href"), 120);
          if (href && !href.startsWith("javascript:")) {
            line += ` href=${yamlQuote(href)}`;
          }
        }
        if (flags.length) {
          line += " " + flags.join(" ");
        }

        // 跳过既无名称又无标志且无子元素的空容器
        if (isStructural && !name && !flags.length && !valueStr && children.length === 0) {
          return;
        }
        if (!pushLine(line)) return;
        nextDepth = depth + 1;
        nextParentName = name || parentName;

        // 叶子交互元素不再重复展开内部纯文本子节点，避免 token 翻倍
        if (isInteractive && (el.tagName === "BUTTON" || el.tagName === "A" || el.tagName === "OPTION" || el.tagName === "INPUT" || el.tagName === "TEXTAREA")) {
          return;
        }
      } else {
        const own = directOwnText(el);
        if (own && own !== parentName) {
          const indent = "  ".repeat(depth);
          if (!pushLine(`${indent}- text: ${yamlQuote(own)}`)) return;
          nextParentName = own;
        }
      }

      // 超长同构兄弟列表折叠（>60 项：保留激活项、首 55 项、末 5 项）
      if (children.length > maxSiblings) {
        const visibleChildren = children.filter((c) => c instanceof Element && !SKIP_TAGS.has(c.tagName) && isElementVisible(c));
        if (visibleChildren.length > maxSiblings) {
          const keepIdx = new Set();
          for (let i = 0; i < 55 && i < visibleChildren.length; i++) keepIdx.add(i);
          for (let i = Math.max(0, visibleChildren.length - 5); i < visibleChildren.length; i++) keepIdx.add(i);
          for (let i = 0; i < visibleChildren.length; i++) {
            const c = visibleChildren[i];
            if (
              c === activeEl ||
              c.getAttribute("aria-selected") === "true" ||
              c.getAttribute("aria-current")
            ) {
              keepIdx.add(i);
            }
          }
          const sorted = Array.from(keepIdx).sort((a, b) => a - b);
          let prev = -1;
          for (const idx of sorted) {
            if (prev >= 0 && idx - prev > 1) {
              const omitted = idx - prev - 1;
              const indent = "  ".repeat(nextDepth);
              if (
                !pushLine(
                  `${indent}- [... ${omitted} more items omitted; query via page.getByRole(...) or scrollIntoViewIfNeeded()]`,
                )
              ) {
                return;
              }
            }
            renderNode(visibleChildren[idx], nextDepth, nextParentName);
            prev = idx;
          }
          return;
        }
      }

      for (const child of children) {
        renderNode(child, nextDepth, nextParentName);
        if (truncated) break;
      }
    }

    if (root) {
      renderNode(root, 0, "");
    }
    if (truncated) {
      lines.push("# [snapshot truncated to maxChars budget]");
    }

    return {
      url: location.href,
      title: sanitizeText(document.title || "", 200),
      viewport: {
        width: window.innerWidth || 0,
        height: window.innerHeight || 0,
      },
      scroll: {
        x: Math.round(window.scrollX || 0),
        y: Math.round(window.scrollY || 0),
      },
      yaml: lines.join("\n"),
      oopifs,
      truncated,
    };
  }

  function deepActiveElement() {
    let el = document.activeElement;
    while (el && el.shadowRoot && el.shadowRoot.activeElement) {
      el = el.shadowRoot.activeElement;
    }
    return el;
  }

  // —— Ref 解析与软恢复 ——

  function resolveRef(ref) {
    syncRefUrlBinding();
    const entry = refTable.get(ref);
    if (!entry) return null;
    const curUrl = normalizedUrlKey();
    if (entry.urlKey && curUrl && entry.urlKey !== curUrl) {
      refTable.delete(ref);
      return null;
    }
    const direct = entry.weak.deref();
    if (direct && direct.isConnected) return direct;
    // DOM 重渲染后尝试按 (role, name) 唯一软恢复
    const all = collectAllElements(document.body || document.documentElement);
    const recovered = [];
    for (const el of all) {
      if (!isElementVisible(el)) continue;
      const role = implicitRole(el) || "";
      if (role !== entry.role) continue;
      const name = accessibleName(el);
      if (fnv1a(`${role}\0${name}`) === entry.sig) {
        recovered.push(el);
      }
    }
    if (recovered.length === 1) {
      const target = recovered[0];
      elToRef.set(target, ref);
      entry.weak = new WeakRef(target);
      return target;
    }
    return null;
  }

  // —— 定位器查询引擎 ——

  function describeElement(el) {
    const role = implicitRole(el) || el.tagName.toLowerCase();
    const name = accessibleName(el);
    const ref = assignRef(el, role, name);
    const visible = isElementVisible(el);
    const geom = elementGeom(el);
    const disabled = Boolean(el.disabled || el.getAttribute("aria-disabled") === "true");
    const checked =
      el.tagName === "INPUT" && (el.type === "checkbox" || el.type === "radio")
        ? Boolean(el.checked)
        : el.getAttribute("aria-checked") === "true";
    const editable =
      el.isContentEditable ||
      el.tagName === "TEXTAREA" ||
      (el.tagName === "INPUT" &&
        !["checkbox", "radio", "button", "submit", "reset", "file", "image", "hidden"].includes(
          (el.getAttribute("type") || "text").toLowerCase(),
        ));
    let value = null;
    if (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.tagName === "SELECT") {
      value = isSensitiveInput(el) ? "[REDACTED]" : String(el.value ?? "");
    }
    return {
      ref,
      tag: el.tagName.toLowerCase(),
      role,
      name,
      visible,
      offscreen: geom.offscreen,
      occluded: geom.occluded,
      disabled,
      editable,
      checked,
      isSelect: el.tagName === "SELECT",
      isFileInput: el.tagName === "INPUT" && (el.getAttribute("type") || "").toLowerCase() === "file",
      rect: geom.rect,
      center: geom.center,
      value,
      text: sanitizeText(el.innerText || el.textContent || "", 200),
    };
  }

  function queryBase(step, roots) {
    const matched = [];
    const seen = new Set();
    const add = (el) => {
      if (el instanceof Element && !seen.has(el)) {
        seen.add(el);
        matched.push(el);
      }
    };

    switch (step.kind) {
      case "ref": {
        const el = resolveRef(step.value);
        if (el) add(el);
        break;
      }
      case "css": {
        for (const r of roots) {
          try {
            const list = r.querySelectorAll(step.selector);
            for (const el of list) add(el);
            // 也穿透 open shadowRoot
            if (r instanceof Element && r.shadowRoot) {
              for (const el of r.shadowRoot.querySelectorAll(step.selector)) add(el);
            }
          } catch (err) {
            throw new Error(`Invalid CSS selector "${step.selector}": ${err.message}`);
          }
        }
        break;
      }
      case "role": {
        const targetRole = String(step.role || "").toLowerCase();
        const nameMatcher = makeMatcher(step.name, Boolean(step.exact));
        for (const r of roots) {
          for (const el of collectAllElements(r)) {
            if (implicitRole(el) !== targetRole) continue;
            if (nameMatcher && !nameMatcher(accessibleName(el))) continue;
            if (typeof step.checked === "boolean") {
              const c = Boolean(el.checked || el.getAttribute("aria-checked") === "true");
              if (c !== step.checked) continue;
            }
            if (typeof step.disabled === "boolean") {
              const d = Boolean(el.disabled || el.getAttribute("aria-disabled") === "true");
              if (d !== step.disabled) continue;
            }
            add(el);
          }
        }
        break;
      }
      case "text": {
        const matcher = makeMatcher(step.text, Boolean(step.exact));
        for (const r of roots) {
          for (const el of collectAllElements(r)) {
            const txt = sanitizeText(el.innerText || el.textContent || "", 500);
            if (!txt || !matcher(txt)) continue;
            // 仅保留最内层匹配节点，避免整棵祖先链都被命中
            const childHasMatch = childElements(el).some((c) => {
              const ct = sanitizeText(c.innerText || c.textContent || "", 500);
              return ct && matcher(ct);
            });
            if (!childHasMatch) add(el);
          }
        }
        break;
      }
      case "label": {
        const matcher = makeMatcher(step.text, Boolean(step.exact));
        for (const r of roots) {
          for (const el of collectAllElements(r)) {
            if (!["INPUT", "TEXTAREA", "SELECT", "BUTTON"].includes(el.tagName) && !el.isContentEditable) {
              continue;
            }
            const lbl = labelForElement(el) || el.getAttribute("aria-label") || "";
            if (lbl && matcher(lbl)) add(el);
          }
        }
        break;
      }
      case "placeholder": {
        const matcher = makeMatcher(step.text, Boolean(step.exact));
        for (const r of roots) {
          for (const el of collectAllElements(r)) {
            const ph = el.getAttribute("placeholder");
            if (ph && matcher(ph)) add(el);
          }
        }
        break;
      }
      case "altText": {
        const matcher = makeMatcher(step.text, Boolean(step.exact));
        for (const r of roots) {
          for (const el of collectAllElements(r)) {
            const alt = el.getAttribute("alt");
            if (alt && matcher(alt)) add(el);
          }
        }
        break;
      }
      case "title": {
        const matcher = makeMatcher(step.text, Boolean(step.exact));
        for (const r of roots) {
          for (const el of collectAllElements(r)) {
            const title = el.getAttribute("title");
            if (title && matcher(title)) add(el);
          }
        }
        break;
      }
      case "testId": {
        const attr = step.attr || "data-testid";
        const matcher = makeMatcher(step.id, true);
        for (const r of roots) {
          for (const el of collectAllElements(r)) {
            const v = el.getAttribute(attr);
            if (v && matcher(v)) add(el);
          }
        }
        break;
      }
      case "filter": {
        const hasText = makeMatcher(step.hasText, false);
        const hasNotText = makeMatcher(step.hasNotText, false);
        const hasChain = Array.isArray(step.has) ? step.has : null;
        const hasNotChain = Array.isArray(step.hasNot) ? step.hasNot : null;
        for (const el of roots) {
          if (!(el instanceof Element)) continue;
          if (typeof step.visible === "boolean" && isElementVisible(el) !== step.visible) continue;
          const txt = sanitizeText(el.innerText || el.textContent || "", 1000);
          if (hasText && !hasText(txt)) continue;
          if (hasNotText && hasNotText(txt)) continue;
          if (hasChain && evalChainFrom([el], hasChain).length === 0) continue;
          if (hasNotChain && evalChainFrom([el], hasNotChain).length > 0) continue;
          add(el);
        }
        break;
      }
      case "and": {
        const otherEls = new Set(evalChain(step.chain || []));
        for (const el of roots) {
          if (otherEls.has(el)) add(el);
        }
        break;
      }
      case "or": {
        for (const el of evalChainFrom(roots, step.left || [])) add(el);
        for (const el of evalChainFrom(roots, step.right || [])) add(el);
        break;
      }
      case "nth": {
        const arr = roots;
        const idx = step.index < 0 ? arr.length + step.index : step.index;
        if (idx >= 0 && idx < arr.length) add(arr[idx]);
        break;
      }
      case "frame": {
        for (const r of roots) {
          try {
            const list = r.querySelectorAll(step.selector);
            for (const el of list) {
              if (el.tagName === "IFRAME") {
                try {
                  if (el.contentDocument && (el.contentDocument.documentElement || el.contentDocument.body)) {
                    add(el.contentDocument.documentElement || el.contentDocument.body);
                  }
                } catch {
                  // 跨域 iframe 交由 Rust 侧 OOPIF 路由
                }
              }
            }
          } catch (err) {
            throw new Error(`Invalid frame selector "${step.selector}": ${err.message}`);
          }
        }
        break;
      }
      default:
        throw new Error(`Unknown locator step kind: ${step.kind}`);
    }
    return matched;
  }

  function evalChainFrom(initialRoots, chain) {
    let current = initialRoots;
    for (const step of chain || []) {
      current = queryBase(step, current);
      if (current.length === 0) break;
    }
    return current;
  }

  function evalChain(chain) {
    return withDomCache(() => evalChainFrom([document.documentElement || document], chain));
  }

  function queryLocator(chain) {
    return withDomCache(() => {
      const els = evalChain(chain);
      return {
        count: els.length,
        matches: els.slice(0, 20).map(describeElement),
      };
    });
  }

  function isElementDisabled(el) {
    if (!el) return true;
    if (isInert(el)) return true;
    if (el.disabled || el.getAttribute("aria-disabled") === "true") return true;
    if (typeof el.closest === "function") {
      const fieldset = el.closest("fieldset:disabled");
      if (fieldset && !el.closest("legend")) return true;
    }
    return false;
  }

  function describeHitNode(node) {
    if (!(node instanceof Element)) return String(node);
    const tag = node.tagName.toLowerCase();
    const id = node.id ? `#${node.id}` : "";
    const cls =
      typeof node.className === "string" && node.className.trim()
        ? "." + node.className.trim().split(/\s+/).slice(0, 2).join(".")
        : "";
    return `<${tag}${id}${cls}>`;
  }

  function topHitElementAt(el, px, py) {
    const doc = el.ownerDocument || document;
    const off = frameChainOffset(el);
    let root = doc;
    let top = null;
    const localX = px - off.x;
    const localY = py - off.y;
    for (let depth = 0; depth < 12; depth++) {
      if (!root || typeof root.elementsFromPoint !== "function") break;
      const stack = root.elementsFromPoint(localX, localY);
      const hit = stack && stack.find((node) => !node.hasAttribute || !node.hasAttribute("data-moc-ignore"));
      if (!hit) break;
      top = hit;
      if (hit === el || el.contains(hit)) return hit;
      if (hit.shadowRoot && hit.shadowRoot !== root) {
        root = hit.shadowRoot;
        continue;
      }
      break;
    }
    return top;
  }

  function hitBelongsToTarget(top, el) {
    if (!top) return false;
    if (top === el || el.contains(top)) return true;
    // 关联 <label> 接收点击会转发到目标控件
    if (top.tagName === "LABEL" && top.control === el) return true;
    if (typeof top.closest === "function") {
      const lbl = top.closest("label");
      if (lbl && lbl.control === el) return true;
    }
    return false;
  }

  function checkActionability(el, opts = {}) {
    if (!el || !el.isConnected) {
      return { ok: false, retryable: true, code: "E_NOT_FOUND", message: "Element is detached from DOM" };
    }
    if (opts.scroll !== false) {
      try {
        el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
      } catch {
        // ignore
      }
    }
    const target = describeElement(el);
    if (opts.force) {
      return { ok: true, target };
    }

    const checkVisible = opts.checkVisible !== false;
    const checkEnabled = opts.checkEnabled === true;
    const checkHitTarget = opts.checkHitTarget === true;

    if (checkEnabled && isElementDisabled(el)) {
      return {
        ok: false,
        retryable: true,
        code: "E_DISABLED",
        message: `Element ${target.role} ${yamlQuote(target.name)} is disabled`,
      };
    }

    if (checkVisible) {
      if (!isElementVisible(el)) {
        return {
          ok: false,
          retryable: true,
          code: "E_NOT_VISIBLE",
          message: `Element ${target.role} ${yamlQuote(target.name)} is not visible`,
        };
      }
      const rawRect = el.getBoundingClientRect();
      const off = frameChainOffset(el);
      const rect = {
        left: rawRect.left + off.x,
        top: rawRect.top + off.y,
        right: rawRect.right + off.x,
        bottom: rawRect.bottom + off.y,
      };
      const vw = window.innerWidth || document.documentElement.clientWidth || 1280;
      const vh = window.innerHeight || document.documentElement.clientHeight || 800;
      const ix1 = Math.max(0, rect.left);
      const iy1 = Math.max(0, rect.top);
      const ix2 = Math.min(vw, rect.right);
      const iy2 = Math.min(vh, rect.bottom);
      if (ix2 <= ix1 || iy2 <= iy1) {
        return {
          ok: false,
          retryable: true,
          code: "E_NOT_VISIBLE",
          message: `Element ${target.role} ${yamlQuote(target.name)} is outside the viewport`,
        };
      }
      const px = Math.round(((ix1 + ix2) / 2) * 10) / 10;
      const py = Math.round(((iy1 + iy2) / 2) * 10) / 10;
      target.center = { x: px, y: py };

      if (checkHitTarget) {
        try {
          const style = getComputedStyle(el);
          if (style && style.pointerEvents === "none") {
            return {
              ok: false,
              retryable: true,
              code: "E_OCCLUDED",
              message: `Element ${target.role} ${yamlQuote(target.name)} has pointer-events: none`,
            };
          }
          const top = topHitElementAt(el, px, py);
          if (top && !hitBelongsToTarget(top, el)) {
            return {
              ok: false,
              retryable: true,
              code: "E_OCCLUDED",
              message: `Element ${target.role} ${yamlQuote(target.name)} is obscured by ${describeHitNode(top)}`,
            };
          }
        } catch {
          // 忽略跨 frame 命中查询异常
        }
      }
    }

    return { ok: true, target };
  }

  function resolveTarget(chain, opts = {}) {
    const els = evalChain(chain);
    if (els.length === 0) {
      return { ok: false, retryable: true, code: "E_NOT_FOUND", message: "Locator matched 0 elements" };
    }
    if (els.length > 1 && !opts.allowMultiple) {
      const preview = els
        .slice(0, 3)
        .map((e) => {
          const d = describeElement(e);
          return `${d.role} ${yamlQuote(d.name)} [ref=${d.ref}]`;
        })
        .join(", ");
      return {
        ok: false,
        retryable: false,
        code: "E_STRICT_MODE",
        message: `Strict mode violation: locator matched ${els.length} elements (${preview}). Narrow the locator or call .first() / .nth(i).`,
      };
    }
    return checkActionability(els[0], opts);
  }

  // —— 活跃等待注册表（支持 Rust 侧取消/超时立即停止页面内定时器和观察器） ——

  const activeWaits = new Map();

  function cancelWait(waitId) {
    if (!waitId) return false;
    const stop = activeWaits.get(waitId);
    if (!stop) return false;
    activeWaits.delete(waitId);
    try {
      stop();
    } catch {
      // ignore
    }
    return true;
  }

  function resolveActionable(chain, opts = {}) {
    const timeoutMs = typeof opts.timeout === "number" ? Math.max(0, opts.timeout) : 5000;
    const waitId = typeof opts.waitId === "string" ? opts.waitId : null;
    const immediate = resolveTarget(chain, opts);
    if (immediate.ok || immediate.retryable === false || timeoutMs === 0) {
      return Promise.resolve(immediate);
    }

    return new Promise((resolve) => {
      const started = Date.now();
      let lastResult = immediate;
      let done = false;
      let timer = null;

      const finish = (res) => {
        if (done) return;
        done = true;
        if (timer) clearInterval(timer);
        if (waitId) activeWaits.delete(waitId);
        resolve(res);
      };

      if (waitId) {
        activeWaits.set(waitId, () =>
          finish({ ok: false, code: "E_CANCELLED", message: "Actionability wait cancelled" }),
        );
      }

      timer = setInterval(() => {
        const res = resolveTarget(chain, opts);
        if (res.ok || res.retryable === false) {
          finish(res);
          return;
        }
        lastResult = res;
        if (Date.now() - started >= timeoutMs) {
          finish({
            ok: false,
            code: lastResult.code || "E_TIMEOUT",
            message: `${lastResult.message} (timed out after ${timeoutMs}ms)`,
          });
        }
      }, 60);
    });
  }

  function readValue(ref) {
    const el = resolveRef(ref);
    if (!el) return { found: false, value: null };
    if (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.tagName === "SELECT") {
      return {
        found: true,
        value: isSensitiveInput(el) ? "[REDACTED]" : String(el.value ?? ""),
        checked: Boolean(el.checked),
      };
    }
    return { found: true, value: el.innerText ?? el.textContent ?? "" };
  }

  function readAttr(chain, attr) {
    const r = resolveTarget(chain, {
      scroll: false,
      checkVisible: false,
      checkEnabled: false,
      checkHitTarget: false,
    });
    if (!r.ok) return r;
    const el = resolveRef(r.target.ref);
    return { ok: true, value: el ? el.getAttribute(attr) : null };
  }

  function readText(chain, kind) {
    const r = resolveTarget(chain, {
      scroll: false,
      checkVisible: false,
      checkEnabled: false,
      checkHitTarget: false,
    });
    if (!r.ok) return r;
    const el = resolveRef(r.target.ref);
    if (!el) return { ok: false, code: "E_NOT_FOUND", message: "Element detached" };
    const value =
      kind === "inputValue"
        ? isSensitiveInput(el)
          ? "[REDACTED]"
          : String(el.value ?? "")
        : kind === "innerHTML"
          ? String(el.innerHTML ?? "")
          : kind === "innerText"
            ? String(el.innerText ?? "")
            : String(el.textContent ?? "");
    return { ok: true, value };
  }

  function readAllText(chain, kind) {
    const els = evalChain(chain);
    const values = els.map((el) =>
      kind === "innerText" ? String(el.innerText ?? "") : String(el.textContent ?? ""),
    );
    return { ok: true, values };
  }

  function focusElement(chain) {
    const r = resolveTarget(chain, { scroll: true, checkVisible: false, checkEnabled: false, checkHitTarget: false });
    if (!r.ok) return r;
    const el = resolveRef(r.target.ref);
    if (!el) return { ok: false, code: "E_NOT_FOUND", message: "Element detached" };
    if (typeof el.focus === "function") el.focus();
    return { ok: true };
  }

  function blurElement(chain) {
    const r = resolveTarget(chain, { scroll: false, checkVisible: false, checkEnabled: false, checkHitTarget: false });
    if (!r.ok) return r;
    const el = resolveRef(r.target.ref);
    if (!el) return { ok: false, code: "E_NOT_FOUND", message: "Element detached" };
    if (typeof el.blur === "function") el.blur();
    return { ok: true };
  }

  function selectElementText(chain) {
    const r = resolveTarget(chain, { scroll: true, checkVisible: true, checkEnabled: false, checkHitTarget: false });
    if (!r.ok) return r;
    const el = resolveRef(r.target.ref);
    if (!el) return { ok: false, code: "E_NOT_FOUND", message: "Element detached" };
    if (typeof el.select === "function") {
      el.focus();
      el.select();
    } else {
      const range = document.createRange();
      range.selectNodeContents(el);
      const sel = window.getSelection();
      if (sel) {
        sel.removeAllRanges();
        sel.addRange(range);
      }
    }
    return { ok: true };
  }

  function dispatchDomEvent(chain, type, eventInit = {}) {
    const r = resolveTarget(chain, { scroll: false, checkVisible: false, checkEnabled: false, checkHitTarget: false });
    if (!r.ok) return r;
    const el = resolveRef(r.target.ref);
    if (!el) return { ok: false, code: "E_NOT_FOUND", message: "Element detached" };
    const init = Object.assign({ bubbles: true, cancelable: true }, eventInit || {});
    const evt = new CustomEvent(String(type), init);
    el.dispatchEvent(evt);
    return { ok: true };
  }

  // —— WebUI 右键命中、元素拾取（Inspect）与无闪烁页内查找 ——

  function deepElementFromPoint(x, y) {
    let root = document;
    let hit = null;
    for (let depth = 0; depth < 12; depth++) {
      if (!root || typeof root.elementFromPoint !== "function") break;
      const next = root.elementFromPoint(x, y);
      if (!next || next === hit) break;
      hit = next;
      if (hit.shadowRoot && hit.shadowRoot !== root) {
        root = hit.shadowRoot;
        continue;
      }
      break;
    }
    return hit;
  }

  function suggestLocator(el) {
    const testId = el.getAttribute("data-testid") || el.getAttribute("data-test-id");
    if (testId) return `page.getByTestId(${JSON.stringify(testId)})`;
    const role = implicitRole(el);
    const name = accessibleName(el);
    if (role && name) {
      return `page.getByRole(${JSON.stringify(role)}, { name: ${JSON.stringify(name)} })`;
    }
    if (el.id && /^[A-Za-z_][\w-]*$/.test(el.id)) {
      return `page.locator(${JSON.stringify("#" + el.id)})`;
    }
    if (el.tagName === "INPUT" || el.tagName === "TEXTAREA") {
      const ph = el.getAttribute("placeholder");
      if (ph) return `page.getByPlaceholder(${JSON.stringify(ph)})`;
    }
    const text = sanitizeText(el.innerText || el.textContent || "", 80);
    if (text && text.length <= 48 && el.children.length === 0) {
      return `page.getByText(${JSON.stringify(text)})`;
    }
    // 构造简短 CSS 路径回退
    const parts = [];
    let cur = el;
    for (let i = 0; i < 4 && cur && cur instanceof Element && cur !== document.body; i++) {
      let seg = cur.tagName.toLowerCase();
      if (cur.id) {
        seg = `#${CSS.escape(cur.id)}`;
        parts.unshift(seg);
        break;
      }
      const cls =
        typeof cur.className === "string"
          ? cur.className
              .trim()
              .split(/\s+/)
              .filter((c) => c && !/^(hover:|focus:|active:)/.test(c))
              .slice(0, 2)
          : [];
      if (cls.length) seg += "." + cls.map((c) => CSS.escape(c)).join(".");
      parts.unshift(seg);
      cur = cur.parentElement;
    }
    return `page.locator(${JSON.stringify(parts.join(" > ") || el.tagName.toLowerCase())})`;
  }

  function contextHit(x, y) {
    const el = deepElementFromPoint(x, y);
    const link = el && typeof el.closest === "function" ? el.closest("a[href]") : null;
    const img = el && el.tagName === "IMG" ? el : el && typeof el.closest === "function" ? el.closest("img[src]") : null;
    const editable = Boolean(
      el &&
        (el.isContentEditable ||
          el.tagName === "TEXTAREA" ||
          (el.tagName === "INPUT" &&
            !["checkbox", "radio", "button", "submit", "reset", "file", "image", "hidden"].includes(
              (el.getAttribute("type") || "text").toLowerCase(),
            ))),
    );
    const sel = document.getSelection ? document.getSelection().toString().trim() : "";
    return {
      linkUrl: link ? link.href || link.getAttribute("href") || "" : "",
      imageUrl: img ? img.currentSrc || img.src || "" : "",
      selectionText: sel.slice(0, 400),
      editable,
    };
  }

  function inspectAt(x, y) {
    const el = deepElementFromPoint(x, y);
    if (!el || el === document.documentElement) {
      return { found: false };
    }
    const rect = el.getBoundingClientRect();
    const role = implicitRole(el) || "";
    const name = accessibleName(el) || "";
    const text = sanitizeText(el.innerText || el.textContent || "", 160);
    return {
      found: true,
      tag: el.tagName.toLowerCase(),
      role,
      name,
      text,
      locator: suggestLocator(el),
      rect: {
        x: Math.round(rect.left * 10) / 10,
        y: Math.round(rect.top * 10) / 10,
        width: Math.round(rect.width * 10) / 10,
        height: Math.round(rect.height * 10) / 10,
      },
    };
  }

  let findState = { query: "", matchCase: false, ranges: [], index: -1 };
  let findStyleEl = null;

  function ensureFindStyle() {
    if (findStyleEl && findStyleEl.isConnected) return;
    const style = document.createElement("style");
    style.setAttribute("data-moc-ignore", "1");
    style.textContent =
      "::highlight(moc-find-all){background:#fde68a;color:#111}::highlight(moc-find-cur){background:#f59e0b;color:#111}";
    (document.head || document.documentElement).appendChild(style);
    findStyleEl = style;
  }

  function clearFind() {
    findState = { query: "", matchCase: false, ranges: [], index: -1 };
    try {
      if (globalThis.CSS && globalThis.CSS.highlights) {
        globalThis.CSS.highlights.delete("moc-find-all");
        globalThis.CSS.highlights.delete("moc-find-cur");
      }
    } catch {
      // ignore
    }
    return { total: 0, current: 0 };
  }

  function findInPage(query, opts = {}) {
    const q = String(query || "");
    const forward = opts.forward !== false;
    const matchCase = Boolean(opts.matchCase);
    if (!q) return clearFind();

    if (findState.query !== q || findState.matchCase !== matchCase || findState.ranges.length === 0) {
      const needle = matchCase ? q : q.toLowerCase();
      const ranges = [];
      const root = document.body || document.documentElement;
      if (root) {
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
        let node;
        while ((node = walker.nextNode()) && ranges.length < 500) {
          const parent = node.parentElement;
          if (!parent || SKIP_TAGS.has(parent.tagName) || !isElementVisible(parent)) continue;
          const raw = node.nodeValue || "";
          const hay = matchCase ? raw : raw.toLowerCase();
          let pos = 0;
          while (ranges.length < 500) {
            const idx = hay.indexOf(needle, pos);
            if (idx < 0) break;
            const range = document.createRange();
            range.setStart(node, idx);
            range.setEnd(node, idx + needle.length);
            ranges.push(range);
            pos = idx + Math.max(1, needle.length);
          }
        }
      }
      findState = { query: q, matchCase, ranges, index: ranges.length ? 0 : -1 };
    } else if (findState.ranges.length > 0) {
      const n = findState.ranges.length;
      findState.index = (findState.index + (forward ? 1 : -1) + n) % n;
    }

    const total = findState.ranges.length;
    if (total === 0) {
      clearFind();
      return { total: 0, current: 0 };
    }
    const curRange = findState.ranges[findState.index];
    try {
      const targetEl = curRange.startContainer.parentElement;
      if (targetEl && typeof targetEl.scrollIntoView === "function") {
        targetEl.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" });
      }
      if (globalThis.CSS && globalThis.CSS.highlights && typeof globalThis.Highlight === "function") {
        ensureFindStyle();
        globalThis.CSS.highlights.set("moc-find-all", new globalThis.Highlight(...findState.ranges));
        globalThis.CSS.highlights.set("moc-find-cur", new globalThis.Highlight(curRange));
      } else {
        const sel = window.getSelection();
        if (sel) {
          sel.removeAllRanges();
          sel.addRange(curRange);
        }
      }
    } catch {
      // ignore
    }
    return { total, current: findState.index + 1 };
  }

  // —— 顶层窗口轻量宿主事件推送（CSS 光标 + 标题/主题，零轮询开销） ——
  if (window === window.top && !globalThis.__mocHostEventInstalled) {
    globalThis.__mocHostEventInstalled = true;
    const sendHost = (obj) => {
      try {
        if (typeof globalThis.__mocHostEvent === "function") {
          globalThis.__mocHostEvent(JSON.stringify(obj));
        }
      } catch {
        // ignore
      }
    };
    let lastCursor = "";
    let lastCursorAt = 0;
    document.addEventListener(
      "pointermove",
      (ev) => {
        const now = performance.now();
        if (now - lastCursorAt < 60) return;
        lastCursorAt = now;
        const target = ev.target instanceof Element ? ev.target : null;
        if (!target) return;
        try {
          const cur = getComputedStyle(target).cursor || "default";
          if (cur !== lastCursor) {
            lastCursor = cur;
            sendHost({ kind: "cursor", cursor: cur });
          }
        } catch {
          // ignore
        }
      },
      { passive: true, capture: true },
    );
  }

  // React/Vue 受控组件回退赋值：通过原型原生 setter 写入并派发 input/change 事件
  function setValueFallback(ref, value) {
    const el = resolveRef(ref);
    if (!el) return { ok: false, message: "Element detached" };
    el.focus();
    const strVal = String(value ?? "");
    if (el.tagName === "INPUT" || el.tagName === "TEXTAREA") {
      const proto = el.tagName === "TEXTAREA" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      const desc = Object.getOwnPropertyDescriptor(proto, "value");
      if (desc && typeof desc.set === "function") {
        desc.set.call(el, strVal);
      } else {
        el.value = strVal;
      }
      el.dispatchEvent(new Event("input", { bubbles: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
      return { ok: true, value: el.value };
    }
    if (el.isContentEditable) {
      el.textContent = strVal;
      el.dispatchEvent(new Event("input", { bubbles: true }));
      return { ok: true, value: el.textContent };
    }
    return { ok: false, message: "Element is not editable" };
  }

  function selectOption(ref, values) {
    const el = resolveRef(ref);
    if (!el || el.tagName !== "SELECT") {
      return { ok: false, message: "Target is not a <select> element" };
    }
    const wanted = Array.isArray(values) ? values : [values];
    const selected = [];
    for (const opt of Array.from(el.options)) {
      const hit = wanted.some((w) => {
        if (typeof w === "string") return opt.value === w || (opt.label || opt.textContent || "").trim() === w;
        if (w && typeof w === "object") {
          if (w.value != null && opt.value === String(w.value)) return true;
          if (w.label != null && (opt.label || opt.textContent || "").trim() === String(w.label)) return true;
          if (typeof w.index === "number" && opt.index === w.index) return true;
        }
        return false;
      });
      opt.selected = hit;
      if (hit) selected.push(opt.value);
    }
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
    return { ok: true, selected };
  }

  // —— DOM 静默等待（MutationObserver） ——

  function waitForDomSettle(opts = {}) {
    const quietMs = typeof opts.quietMs === "number" ? Math.max(20, opts.quietMs) : 100;
    const timeoutMs = typeof opts.timeoutMs === "number" ? Math.max(quietMs, opts.timeoutMs) : 3000;
    const waitId = typeof opts.waitId === "string" ? opts.waitId : null;
    return new Promise((resolve) => {
      const root = document.documentElement || document.body;
      if (!root || typeof MutationObserver !== "function") {
        let timer = null;
        let done = false;
        const finishSimple = (didSettle) => {
          if (done) return;
          done = true;
          if (timer) clearTimeout(timer);
          if (waitId) activeWaits.delete(waitId);
          resolve({ settled: didSettle, elapsedMs: 0 });
        };
        if (waitId) activeWaits.set(waitId, () => finishSimple(false));
        timer = setTimeout(() => finishSimple(true), quietMs);
        return;
      }
      const started = Date.now();
      let settled = false;
      let quietTimer = null;
      let maxTimer = null;
      let mutations = 0;

      const finish = (didSettle) => {
        if (settled) return;
        settled = true;
        if (quietTimer) clearTimeout(quietTimer);
        if (maxTimer) clearTimeout(maxTimer);
        if (waitId) activeWaits.delete(waitId);
        observer.disconnect();
        resolve({ settled: didSettle, mutations, elapsedMs: Date.now() - started });
      };

      const resetQuiet = () => {
        if (quietTimer) clearTimeout(quietTimer);
        quietTimer = setTimeout(() => finish(true), quietMs);
      };

      const observer = new MutationObserver((records) => {
        for (const r of records) {
          if (r.target instanceof Element && r.target.hasAttribute("data-moc-ignore")) continue;
          mutations++;
          resetQuiet();
          break;
        }
      });
      if (waitId) {
        activeWaits.set(waitId, () => finish(false));
      }
      const observeOpts = {
        subtree: true,
        childList: true,
      };
      if (opts.observeAttributes === true) {
        observeOpts.attributes = true;
        observeOpts.characterData = true;
      }
      observer.observe(root, observeOpts);
      resetQuiet();
      maxTimer = setTimeout(() => finish(false), timeoutMs);
    });
  }

  function waitForSelector(chain, opts = {}) {
    const state = opts.state || "visible";
    const timeoutMs = typeof opts.timeout === "number" ? opts.timeout : 10000;
    const waitId = typeof opts.waitId === "string" ? opts.waitId : null;
    return new Promise((resolve) => {
      const started = Date.now();
      const check = () => {
        const els = evalChain(chain);
        const visibleEls = els.filter(isElementVisible);
        if (state === "attached" && els.length > 0) return { ok: true, match: describeElement(els[0]) };
        if (state === "visible" && visibleEls.length > 0) return { ok: true, match: describeElement(visibleEls[0]) };
        if (state === "hidden" && visibleEls.length === 0) return { ok: true, match: null };
        if (state === "detached" && els.length === 0) return { ok: true, match: null };
        return null;
      };
      const immediate = check();
      if (immediate) return resolve(immediate);

      let done = false;
      let timer = null;
      const finish = (res) => {
        if (done) return;
        done = true;
        if (timer) clearInterval(timer);
        if (waitId) activeWaits.delete(waitId);
        resolve(res);
      };

      if (waitId) {
        activeWaits.set(waitId, () =>
          finish({ ok: false, code: "E_CANCELLED", message: "waitForSelector cancelled" }),
        );
      }

      timer = setInterval(() => {
        const hit = check();
        if (hit) {
          finish(hit);
        } else if (Date.now() - started >= timeoutMs) {
          finish({
            ok: false,
            code: "E_TIMEOUT",
            message: `Timed out after ${timeoutMs}ms waiting for selector to become ${state}`,
          });
        }
      }, 80);
    });
  }

  function iframeElement(selector, scroll = false) {
    const elements = typeof selector === "string" ? [resolveIframe(selector)].filter(Boolean) : evalChain(selector);
    if (elements.length !== 1) throw new Error(elements.length ? "E_STRICT_MODE: frame locator matched multiple elements" : "E_FRAME_NOT_FOUND: iframe is not attached");
    const el = elements[0];
    if (el.tagName !== "IFRAME") throw new Error("E_FRAME_NOT_FOUND: locator is not an iframe");
    if (scroll) el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    assignIframeId(el);
    return el;
  }

  function iframeGeometry(el) {
    const rect = el.getBoundingClientRect();
    return { ref: assignIframeId(el), x: rect.x + el.clientLeft, y: rect.y + el.clientTop };
  }

  function testUrlPattern(url, pattern) {
    if (typeof pattern === "string") {
      if (!pattern.includes("*")) return url === pattern || url.includes(pattern);
      const escaped = pattern.split(/(\*\*|\*)/).map(part =>
        part === "**" ? ".*" : part === "*" ? "[^/]*" : part.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
      ).join("");
      return new RegExp("^" + escaped + "$" ).test(url);
    }
    if (pattern && typeof pattern.__regex === "string") return new RegExp(pattern.__regex, pattern.flags || "").test(url);
    throw new Error("URL pattern must be a string or RegExp");
  }

  globalThis.__mocPageAgent = Object.freeze({
    __version: 3,
    snapshot,
    queryLocator,
    resolveTarget,
    resolveActionable,
    iframeElement,
    iframeGeometry,
    selectedText() {
      if (!document.hasFocus()) return null;
      let doc = document;
      let el = deepActiveElement();
      while (el && el.tagName === "IFRAME") {
        try { doc = el.contentDocument; if (!doc) return null; el = doc.activeElement; }
        catch { return null; }
      }
      if (el && el.tagName === "INPUT" && el.type === "password") return null;
      if (el && typeof el.selectionStart === "number") return el.value.slice(el.selectionStart, el.selectionEnd);
      return doc.getSelection()?.toString() || null;
    },
    elementForRef: resolveRef,
    testUrlPattern,
    cancelWait,
    readValue,
    readAttr,
    readText,
    readAllText,
    focusElement,
    blurElement,
    selectElementText,
    dispatchDomEvent,
    contextHit,
    inspectAt,
    findInPage,
    clearFind,
    setValueFallback,
    selectOption,
    waitForDomSettle,
    waitForSelector,
  });
})();
