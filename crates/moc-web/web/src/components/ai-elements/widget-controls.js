// 只绑定显式委托交互的组；作者独立使用样式类时不安装监听器。
(() => {
  function install(group) {
    const tabs = group.classList.contains("moc-tabs");
    const state = tabs ? "aria-selected" : "aria-pressed";
    const items = [...group.querySelectorAll(":scope > button")];
    const enabled = (item) => !item.matches(":disabled, [aria-disabled=true]");
    group.setAttribute("role", tabs ? "tablist" : "group");
    function select(next, focus) {
      for (const item of items) {
        const active = item === next;
        item.setAttribute(state, String(active));
        item.tabIndex = active ? 0 : -1;
        if (tabs) {
          item.setAttribute("role", "tab");
          const panel = document.getElementById(item.getAttribute("aria-controls"));
          if (panel) {
            panel.hidden = !active;
            panel.setAttribute("role", "tabpanel");
            if (item.id) panel.setAttribute("aria-labelledby", item.id);
          }
        }
      }
      if (focus) next.focus();
    }
    select(
      items.find((item) => enabled(item) && item.getAttribute(state) === "true") ??
        items.find(enabled),
      false,
    );
    for (const item of items) {
      if (!item.hasAttribute("type")) item.type = "button";
      item.addEventListener("click", (event) => {
        if (!enabled(item)) event.preventDefault();
        else select(item, true);
      });
      item.addEventListener("keydown", (event) => {
        const live = items.filter(enabled);
        if (!live.length) return;
        const i = live.indexOf(item);
        const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
        let index;
        if (event.key === "Home") index = 0;
        else if (event.key === "End") index = live.length - 1;
        else if (step) index = (i + step + live.length) % live.length;
        else return;
        event.preventDefault();
        live[index].click();
      });
    }
  }
  function start() {
    for (const group of document.querySelectorAll(
      ":is(.moc-segments,.moc-tabs)[data-moc-interactive]",
    ))
      install(group);
    for (const wrapper of document.querySelectorAll(".moc-tip[data-moc-interactive]")) {
      const tip = wrapper.querySelector(':scope > [role="tooltip"]');
      if (!tip) continue;
      const show = () => {
        tip.hidden = false;
      };
      const hide = () => {
        tip.hidden = true;
      };
      hide();
      wrapper.addEventListener("focusin", show);
      wrapper.addEventListener("pointerenter", show);
      wrapper.addEventListener("focusout", hide);
      wrapper.addEventListener("pointerleave", hide);
      wrapper.addEventListener("keydown", (event) => {
        if (event.key === "Escape") hide();
      });
    }
  }
  if (document.readyState === "loading")
    document.addEventListener("DOMContentLoaded", start, { once: true });
  else start();
})();
