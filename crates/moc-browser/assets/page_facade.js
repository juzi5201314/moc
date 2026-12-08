// Playwright 风格 QuickJS Facade：运行在 moc-ptc-worker 零出网沙盒内。
// 通过宿主挂起回调把脚本中的 page.* / locator.* / context.* 操作桥接到 moc-browser。
(() => {
  const hostCall = globalThis.tools.__browser_op;
  // 隐藏常规 PTC 命名空间，避免 browser 脚本误调用编码工具或阴影变量。
  delete globalThis.tools;
  delete globalThis.catalog;
  delete globalThis.state;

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

  function invoke(op, params = {}) {
    return hostCall({ op, params: clean(params) });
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

    return Object.freeze({
      locator(selector) {
        return withStep({ kind: "css", selector: String(selector) });
      },
      frameLocator(selector) {
        return makeFrameLocator(targetId, chain.concat([{ kind: "frame", selector: String(selector) }]));
      },
      filter(opts = {}) {
        return withStep({
          kind: "filter",
          hasText: opts.hasText,
          hasNotText: opts.hasNotText,
          visible: opts.visible,
        });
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
      scrollIntoView(opts = {}) {
        return callLoc("scrollIntoView", { options: opts });
      },
      scrollIntoViewIfNeeded(opts = {}) {
        return callLoc("scrollIntoView", { options: opts });
      },
      setInputFiles(files) {
        const list = Array.isArray(files) ? files.map(String) : [String(files)];
        return callLoc("setInputFiles", { files: list });
      },
      textContent() {
        return callLoc("textContent");
      },
      innerText() {
        return callLoc("innerText");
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
      isEnabled() {
        return callLoc("isEnabled");
      },
      isChecked() {
        return callLoc("isChecked");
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
    });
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

    return Object.freeze({
      targetId,
      mouse,
      keyboard,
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
    });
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
  });

  Object.defineProperties(globalThis, {
    page: { value: defaultPage, writable: false, enumerable: true, configurable: false },
    context: { value: context, writable: false, enumerable: true, configurable: false },
  });
})();
