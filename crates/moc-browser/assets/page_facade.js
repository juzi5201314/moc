// Playwright 风格 QuickJS Facade：运行在 moc-ptc-worker 零出网沙盒内。
// 通过宿主挂起回调把脚本中的 page.* / locator.* / context.* 操作桥接到 moc-browser。
(() => {
  const hostCall = globalThis.tools.__browser_op;
  // 隐藏常规 PTC 命名空间，避免 browser 脚本误调用编码工具或阴影变量。
  delete globalThis.tools;
  delete globalThis.catalog;
  delete globalThis.state;

  const CHAIN_KEY = Symbol("moc.locator.chain");

  function toBase64(bytes) {
    const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let out = "";
    for (let i = 0; i < bytes.length; i += 3) {
      const b0 = bytes[i];
      const b1 = i + 1 < bytes.length ? bytes[i + 1] : 0;
      const b2 = i + 2 < bytes.length ? bytes[i + 2] : 0;
      const triplet = (b0 << 16) | (b1 << 8) | b2;
      out += alphabet[(triplet >> 18) & 63];
      out += alphabet[(triplet >> 12) & 63];
      out += i + 1 < bytes.length ? alphabet[(triplet >> 6) & 63] : "=";
      out += i + 2 < bytes.length ? alphabet[triplet & 63] : "=";
    }
    return out;
  }

  function utf8Bytes(str) {
    const out = [];
    for (let i = 0; i < str.length; i++) {
      let c = str.charCodeAt(i);
      if (c < 0x80) out.push(c);
      else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 0x3f));
      else if (c >= 0xd800 && c <= 0xdbff && i + 1 < str.length) {
        const next = str.charCodeAt(++i);
        const cp = ((c - 0xd800) << 10) + (next - 0xdc00) + 0x10000;
        out.push(
          0xf0 | (cp >> 18),
          0x80 | ((cp >> 12) & 0x3f),
          0x80 | ((cp >> 6) & 0x3f),
          0x80 | (cp & 0x3f),
        );
      } else {
        out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 0x3f), 0x80 | (c & 0x3f));
      }
    }
    return new Uint8Array(out);
  }

  function normalizeUploadItem(item) {
    if (typeof item === "string") return item;
    if (item && typeof item === "object") {
      const name = String(item.name || "upload.bin");
      const mimeType = String(item.mimeType || "application/octet-stream");
      let bufferBase64 = "";
      if (typeof item.bufferBase64 === "string") {
        bufferBase64 = item.bufferBase64;
      } else if (typeof item.buffer === "string") {
        bufferBase64 = toBase64(utf8Bytes(item.buffer));
      } else if (item.buffer instanceof Uint8Array) {
        bufferBase64 = toBase64(item.buffer);
      } else if (ArrayBuffer.isView(item.buffer)) {
        bufferBase64 = toBase64(new Uint8Array(item.buffer.buffer, item.buffer.byteOffset, item.buffer.byteLength));
      } else if (Array.isArray(item.buffer)) {
        bufferBase64 = toBase64(new Uint8Array(item.buffer));
      }
      return { name, mimeType, bufferBase64 };
    }
    return String(item);
  }

  // 清洗参数以满足 prelude.js 严格 JSON 序列化契约（移除 undefined，编码 RegExp）。
  function clean(value) {
    if (value === undefined || value === null) return null;
    if (typeof value === "string" || typeof value === "boolean") return value;
    if (typeof value === "number") return Number.isFinite(value) ? value : null;
    if (value instanceof RegExp) {
      return { __regex: value.source, flags: value.flags };
    }
    if (Array.isArray(value)) {
      return value.map((item) => clean(item));
    }
    if (typeof value === "object") {
      const out = {};
      for (const key of Object.keys(value)) {
        const v = value[key];
        if (v !== undefined) {
          out[key] = clean(v);
        }
      }
      return out;
    }
    return String(value);
  }

  const listeners = new Map(); // event -> Set<{ fn, once }>
  let pollingEvents = false;

  function hasAnyListeners() {
    for (const set of listeners.values()) {
      if (set.size > 0) return true;
    }
    return false;
  }

  function wrapEventObject(kind, raw) {
    if (!raw || typeof raw !== "object") return raw;
    if (kind === "dialog") {
      return Object.freeze({
        type: () => raw.type || "alert",
        message: () => raw.message || "",
        defaultValue: () => raw.defaultValue || "",
        handled: () => Boolean(raw.handled),
        accept(promptText) {
          return hostCall({
            op: "handleScriptDialog",
            params: clean({ id: raw.id, accept: true, promptText }),
          });
        },
        dismiss() {
          return hostCall({
            op: "handleScriptDialog",
            params: clean({ id: raw.id, accept: false }),
          });
        },
      });
    }
    if (kind === "download") {
      return Object.freeze({
        id: () => raw.id || "",
        suggestedFilename: () => raw.suggestedFilename || "download",
        url: () => raw.url || "",
        path: () => Promise.resolve(raw.path || null),
        artifactUri: () => raw.artifactUri || null,
        bytes: () => Number(raw.bytes || 0),
      });
    }
    if (kind === "filechooser") {
      return Object.freeze({
        isMultiple: () => Boolean(raw.multiple),
        setFiles(files) {
          const list = Array.isArray(files) ? files.map(String) : [String(files)];
          return hostCall({
            op: "handleScriptFileChooser",
            params: clean({ chooserId: raw.chooserId, files: list }),
          });
        },
      });
    }
    if (kind === "popup" || kind === "page") {
      return makePage(raw.targetId || null);
    }
    return raw;
  }

  async function dispatchPolledEvents() {
    if (pollingEvents || !hasAnyListeners()) return;
    pollingEvents = true;
    try {
      const batch = await hostCall({ op: "pollEvents", params: {} });
      if (!batch || typeof batch !== "object") return;
      for (const kind of ["dialog", "download", "popup", "filechooser"]) {
        const items = Array.isArray(batch[kind]) ? batch[kind] : [];
        if (items.length === 0) continue;
        const keys = kind === "popup" ? ["popup", "page"] : [kind];
        for (const item of items) {
          const wrapped = wrapEventObject(kind, item);
          for (const key of keys) {
            const set = listeners.get(key);
            if (!set || set.size === 0) continue;
            for (const entry of Array.from(set)) {
              if (entry.once) set.delete(entry);
              try {
                await entry.fn(wrapped);
              } catch {
                // 监听器异常不中断后续主流程
              }
            }
          }
        }
      }
    } finally {
      pollingEvents = false;
    }
  }

  async function invoke(op, params = {}) {
    const res = await hostCall({ op, params: clean(params) });
    if (op !== "pollEvents" && hasAnyListeners()) {
      await dispatchPolledEvents();
    }
    return res;
  }

  function extractChain(locOrSelector) {
    if (locOrSelector && Array.isArray(locOrSelector[CHAIN_KEY])) {
      return locOrSelector[CHAIN_KEY];
    }
    if (typeof locOrSelector === "string") {
      return [{ kind: "css", selector: locOrSelector }];
    }
    throw new Error("Expected a Locator or CSS selector string");
  }

  function makeFrameLocator(targetId, chain) {
    const withStep = (step) => makeLocator(targetId, chain.concat([step]));
    return Object.freeze({
      locator(selector) {
        return withStep({ kind: "css", selector: String(selector) });
      },
      frameLocator(selector) {
        return makeFrameLocator(targetId, chain.concat([{ kind: "frame", selector: String(selector) }]));
      },
      ref(id) {
        return withStep({ kind: "ref", value: String(id) });
      },
      byRef(id) {
        return withStep({ kind: "ref", value: String(id) });
      },
      getByRole(role, opts = {}) {
        return withStep({
          kind: "role",
          role: String(role),
          name: opts.name,
          exact: opts.exact,
          checked: opts.checked,
          disabled: opts.disabled,
        });
      },
      getByText(text, opts = {}) {
        return withStep({ kind: "text", text, exact: opts.exact });
      },
      getByLabel(text, opts = {}) {
        return withStep({ kind: "label", text, exact: opts.exact });
      },
      getByPlaceholder(text, opts = {}) {
        return withStep({ kind: "placeholder", text, exact: opts.exact });
      },
      getByAltText(text, opts = {}) {
        return withStep({ kind: "altText", text, exact: opts.exact });
      },
      getByTitle(text, opts = {}) {
        return withStep({ kind: "title", text, exact: opts.exact });
      },
      getByTestId(id) {
        return withStep({ kind: "testId", id: String(id) });
      },
      first() {
        return makeFrameLocator(targetId, chain.concat([{ kind: "nth", index: 0 }]));
      },
      last() {
        return makeFrameLocator(targetId, chain.concat([{ kind: "nth", index: -1 }]));
      },
      nth(index) {
        return makeFrameLocator(targetId, chain.concat([{ kind: "nth", index: Number(index) }]));
      },
    });
  }

  function makeLocator(targetId, chain) {
    const withStep = (step) => makeLocator(targetId, chain.concat([step]));
    const callLoc = (op, extra = {}) =>
      invoke(op, Object.assign({ targetId, chain }, extra));

    const api = {
      [CHAIN_KEY]: chain,
      locator(selector) {
        return withStep({ kind: "css", selector: String(selector) });
      },
      frameLocator(selector) {
        return makeFrameLocator(targetId, chain.concat([{ kind: "frame", selector: String(selector) }]));
      },
      getByRole(role, opts = {}) {
        return withStep({
          kind: "role",
          role: String(role),
          name: opts.name,
          exact: opts.exact,
          checked: opts.checked,
          disabled: opts.disabled,
        });
      },
      getByText(text, opts = {}) {
        return withStep({ kind: "text", text, exact: opts.exact });
      },
      getByLabel(text, opts = {}) {
        return withStep({ kind: "label", text, exact: opts.exact });
      },
      getByPlaceholder(text, opts = {}) {
        return withStep({ kind: "placeholder", text, exact: opts.exact });
      },
      getByAltText(text, opts = {}) {
        return withStep({ kind: "altText", text, exact: opts.exact });
      },
      getByTitle(text, opts = {}) {
        return withStep({ kind: "title", text, exact: opts.exact });
      },
      getByTestId(id) {
        return withStep({ kind: "testId", id: String(id) });
      },
      filter(opts = {}) {
        const step = {
          kind: "filter",
          hasText: opts.hasText,
          hasNotText: opts.hasNotText,
          visible: opts.visible,
        };
        if (opts.has) step.has = extractChain(opts.has);
        if (opts.hasNot) step.hasNot = extractChain(opts.hasNot);
        return withStep(step);
      },
      and(other) {
        return withStep({ kind: "and", chain: extractChain(other) });
      },
      or(other) {
        return makeLocator(targetId, [{ kind: "or", left: chain, right: extractChain(other) }]);
      },
      first() {
        return withStep({ kind: "nth", index: 0 });
      },
      last() {
        return withStep({ kind: "nth", index: -1 });
      },
      nth(index) {
        return withStep({ kind: "nth", index: Number(index) });
      },
      async all() {
        const n = await callLoc("count");
        const out = [];
        for (let i = 0; i < Number(n || 0); i++) {
          out.push(withStep({ kind: "nth", index: i }));
        }
        return out;
      },
      click(opts = {}) {
        return callLoc("click", { options: opts });
      },
      dblclick(opts = {}) {
        return callLoc("dblclick", { options: opts });
      },
      hover(opts = {}) {
        return callLoc("hover", { options: opts });
      },
      fill(value, opts = {}) {
        return callLoc("fill", { value: String(value ?? ""), options: opts });
      },
      clear(opts = {}) {
        return callLoc("fill", { value: "", options: opts });
      },
      type(text, opts = {}) {
        return callLoc("type", { text: String(text ?? ""), options: opts });
      },
      pressSequentially(text, opts = {}) {
        return callLoc("pressSequentially", { text: String(text ?? ""), options: opts });
      },
      press(key, opts = {}) {
        return callLoc("press", { key: String(key), options: opts });
      },
      selectOption(values, opts = {}) {
        return callLoc("selectOption", { values, options: opts });
      },
      check(opts = {}) {
        return callLoc("check", { checked: true, options: opts });
      },
      uncheck(opts = {}) {
        return callLoc("check", { checked: false, options: opts });
      },
      setChecked(checked, opts = {}) {
        return callLoc("check", { checked: Boolean(checked), options: opts });
      },
      focus() {
        return callLoc("focus");
      },
      blur() {
        return callLoc("blur");
      },
      selectText() {
        return callLoc("selectText");
      },
      dragTo(target, opts = {}) {
        return invoke("dragTo", {
          targetId,
          sourceChain: chain,
          targetChain: extractChain(target),
          options: opts,
        });
      },
      dispatchEvent(type, eventInit = {}) {
        return callLoc("dispatchEvent", { type: String(type), eventInit });
      },
      scrollIntoView(opts = {}) {
        return callLoc("scrollIntoView", { options: opts });
      },
      scrollIntoViewIfNeeded(opts = {}) {
        return callLoc("scrollIntoView", { options: opts });
      },
      setInputFiles(files) {
        const list = Array.isArray(files)
          ? files.map(normalizeUploadItem)
          : [normalizeUploadItem(files)];
        return callLoc("setInputFiles", { files: list });
      },
      textContent() {
        return callLoc("textContent");
      },
      innerText() {
        return callLoc("innerText");
      },
      innerHTML() {
        return callLoc("innerHTML");
      },
      allTextContents() {
        return callLoc("allTextContents");
      },
      allInnerTexts() {
        return callLoc("allInnerTexts");
      },
      inputValue() {
        return callLoc("inputValue");
      },
      getAttribute(name) {
        return callLoc("getAttribute", { name: String(name) });
      },
      isVisible() {
        return callLoc("isVisible");
      },
      isHidden() {
        return callLoc("isHidden");
      },
      isEnabled() {
        return callLoc("isEnabled");
      },
      isDisabled() {
        return callLoc("isDisabled");
      },
      isChecked() {
        return callLoc("isChecked");
      },
      isEditable() {
        return callLoc("isEditable");
      },
      count() {
        return callLoc("count");
      },
      boundingBox() {
        return callLoc("boundingBox");
      },
      waitFor(opts = {}) {
        return callLoc("waitForSelector", { options: opts });
      },
      screenshot(opts = {}) {
        return callLoc("screenshot", { options: opts });
      },
    };
    return Object.freeze(api);
  }

  function addListener(event, fn, once) {
    if (typeof fn !== "function") return;
    const key = String(event);
    let set = listeners.get(key);
    if (!set) {
      set = new Set();
      listeners.set(key, set);
    }
    set.add({ fn, once: Boolean(once) });
  }

  function removeListener(event, fn) {
    const set = listeners.get(String(event));
    if (!set) return;
    for (const entry of Array.from(set)) {
      if (entry.fn === fn) set.delete(entry);
    }
  }

  function makePage(targetId = null) {
    const callPage = (op, params = {}) =>
      invoke(op, Object.assign(targetId ? { targetId } : {}, params));

    const mouse = Object.freeze({
      move(x, y, opts = {}) {
        return callPage("mouse", { action: "move", x: Number(x), y: Number(y), options: opts });
      },
      click(x, y, opts = {}) {
        return callPage("mouse", { action: "click", x: Number(x), y: Number(y), options: opts });
      },
      dblclick(x, y, opts = {}) {
        return callPage("mouse", { action: "dblclick", x: Number(x), y: Number(y), options: opts });
      },
      down(opts = {}) {
        return callPage("mouse", { action: "down", options: opts });
      },
      up(opts = {}) {
        return callPage("mouse", { action: "up", options: opts });
      },
      wheel(deltaX, deltaY, opts = {}) {
        const payload = { action: "wheel", deltaX: Number(deltaX), deltaY: Number(deltaY) };
        if (opts && typeof opts.x === "number") payload.x = Number(opts.x);
        if (opts && typeof opts.y === "number") payload.y = Number(opts.y);
        return callPage("mouse", payload);
      },
    });

    const keyboard = Object.freeze({
      press(key, opts = {}) {
        return callPage("keyboard", { action: "press", key: String(key), options: opts });
      },
      type(text, opts = {}) {
        return callPage("keyboard", { action: "type", text: String(text ?? ""), options: opts });
      },
      insertText(text) {
        return callPage("keyboard", { action: "insertText", text: String(text ?? "") });
      },
      down(key) {
        return callPage("keyboard", { action: "down", key: String(key) });
      },
      up(key) {
        return callPage("keyboard", { action: "up", key: String(key) });
      },
    });

    const pageObj = {
      targetId,
      mouse,
      keyboard,
      on(event, fn) {
        addListener(event, fn, false);
        return pageObj;
      },
      once(event, fn) {
        addListener(event, fn, true);
        return pageObj;
      },
      off(event, fn) {
        removeListener(event, fn);
        return pageObj;
      },
      async waitForEvent(event, opts = {}) {
        const kind = String(event) === "page" ? "popup" : String(event);
        const raw = await callPage("waitForEvent", { event: kind, options: opts });
        return wrapEventObject(kind, raw);
      },
      goto(url, opts = {}) {
        return callPage("goto", { url: String(url), options: opts });
      },
      reload(opts = {}) {
        return callPage("reload", { options: opts });
      },
      goBack(opts = {}) {
        return callPage("goBack", { options: opts });
      },
      goForward(opts = {}) {
        return callPage("goForward", { options: opts });
      },
      waitForLoadState(state = "load", opts = {}) {
        return callPage("waitForLoadState", { state: String(state), options: opts });
      },
      waitForDomSettle(opts = {}) {
        return callPage("waitForDomSettle", { options: opts });
      },
      waitForSelector(selector, opts = {}) {
        return callPage("waitForSelector", {
          chain: [{ kind: "css", selector: String(selector) }],
          options: opts,
        });
      },
      waitForURL(pattern, opts = {}) {
        return callPage("waitForURL", { pattern, options: opts });
      },
      waitForTimeout(ms) {
        return callPage("waitForTimeout", { ms: Number(ms) });
      },
      ref(id) {
        return makeLocator(targetId, [{ kind: "ref", value: String(id) }]);
      },
      byRef(id) {
        return makeLocator(targetId, [{ kind: "ref", value: String(id) }]);
      },
      locator(selector) {
        return makeLocator(targetId, [{ kind: "css", selector: String(selector) }]);
      },
      frameLocator(selector) {
        return makeFrameLocator(targetId, [{ kind: "frame", selector: String(selector) }]);
      },
      getByRole(role, opts = {}) {
        return makeLocator(targetId, [
          {
            kind: "role",
            role: String(role),
            name: opts.name,
            exact: opts.exact,
            checked: opts.checked,
            disabled: opts.disabled,
          },
        ]);
      },
      getByText(text, opts = {}) {
        return makeLocator(targetId, [{ kind: "text", text, exact: opts.exact }]);
      },
      getByLabel(text, opts = {}) {
        return makeLocator(targetId, [{ kind: "label", text, exact: opts.exact }]);
      },
      getByPlaceholder(text, opts = {}) {
        return makeLocator(targetId, [{ kind: "placeholder", text, exact: opts.exact }]);
      },
      getByAltText(text, opts = {}) {
        return makeLocator(targetId, [{ kind: "altText", text, exact: opts.exact }]);
      },
      getByTitle(text, opts = {}) {
        return makeLocator(targetId, [{ kind: "title", text, exact: opts.exact }]);
      },
      getByTestId(id) {
        return makeLocator(targetId, [{ kind: "testId", id: String(id) }]);
      },
      click(selector, opts = {}) {
        return makeLocator(targetId, [{ kind: "css", selector: String(selector) }]).click(opts);
      },
      dblclick(selector, opts = {}) {
        return makeLocator(targetId, [{ kind: "css", selector: String(selector) }]).dblclick(opts);
      },
      hover(selector, opts = {}) {
        return makeLocator(targetId, [{ kind: "css", selector: String(selector) }]).hover(opts);
      },
      fill(selector, value, opts = {}) {
        return makeLocator(targetId, [{ kind: "css", selector: String(selector) }]).fill(value, opts);
      },
      type(selector, text, opts = {}) {
        return makeLocator(targetId, [{ kind: "css", selector: String(selector) }]).type(text, opts);
      },
      press(selector, key, opts = {}) {
        return makeLocator(targetId, [{ kind: "css", selector: String(selector) }]).press(key, opts);
      },
      check(selector, opts = {}) {
        return makeLocator(targetId, [{ kind: "css", selector: String(selector) }]).check(opts);
      },
      uncheck(selector, opts = {}) {
        return makeLocator(targetId, [{ kind: "css", selector: String(selector) }]).uncheck(opts);
      },
      selectOption(selector, values, opts = {}) {
        return makeLocator(targetId, [{ kind: "css", selector: String(selector) }]).selectOption(values, opts);
      },
      dragAndDrop(source, target, opts = {}) {
        return invoke("dragAndDrop", {
          targetId,
          sourceChain: extractChain(source),
          targetChain: extractChain(target),
          options: opts,
        });
      },
      snapshot(opts = {}) {
        return callPage("snapshot", { options: opts });
      },
      ariaSnapshot(opts = {}) {
        return callPage("snapshot", { options: opts });
      },
      screenshot(opts = {}) {
        return callPage("screenshot", { options: opts });
      },
      url() {
        return callPage("url");
      },
      title() {
        return callPage("title");
      },
      viewportSize() {
        return callPage("viewportSize");
      },
      setViewportSize(size) {
        return callPage("setViewportSize", {
          width: Number(size?.width),
          height: Number(size?.height),
        });
      },
      consoleLogs(opts = {}) {
        return callPage("consoleLogs", { options: opts });
      },
      networkErrors(opts = {}) {
        return callPage("networkErrors", { options: opts });
      },
      evaluate(fn, arg) {
        const isFunction = typeof fn === "function";
        return callPage("evaluate", {
          expression: isFunction ? fn.toString() : String(fn),
          isFunction,
          hasArg: arguments.length >= 2,
          arg: arguments.length >= 2 ? arg : null,
        });
      },
      bringToFront() {
        return callPage("bringToFront");
      },
      close() {
        return callPage("closePage");
      },
    };
    return Object.freeze(pageObj);
  }

  const defaultPage = makePage(null);
  const context = Object.freeze({
    async pages() {
      const ids = await invoke("listPages");
      return Array.isArray(ids) ? ids.map((id) => makePage(id)) : [defaultPage];
    },
    async newPage() {
      const res = await invoke("newPage");
      return makePage(res?.targetId ?? null);
    },
    on(event, fn) {
      addListener(event, fn, false);
      return context;
    },
    once(event, fn) {
      addListener(event, fn, true);
      return context;
    },
    off(event, fn) {
      removeListener(event, fn);
      return context;
    },
    async waitForEvent(event, opts = {}) {
      const kind = String(event) === "page" ? "popup" : String(event);
      const raw = await invoke("waitForEvent", { event: kind, options: opts });
      return wrapEventObject(kind, raw);
    },
  });

  Object.defineProperties(globalThis, {
    page: { value: defaultPage, writable: false, enumerable: true, configurable: false },
    context: { value: context, writable: false, enumerable: true, configurable: false },
  });
})();
