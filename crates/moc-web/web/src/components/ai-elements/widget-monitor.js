// 宿主在 painted 后开启检查；隐藏、挂起或切换主题时，待确认的结果失效。
function monitorWidget(inspect, post, theme, config) {
  let enabled = false;
  let version = 0;
  let previous = new Map();
  let sent = "";
  let timer;
  let failed = false;
  let last = -Infinity;
  function sample() {
    timer = undefined;
    if (!enabled || document.hidden) return;
    last = performance.now();
    let result;
    try {
      result = inspect({ ...config, canvas: theme()[config.surface], failed });
    } catch {
      // 作者可替换沙盒内的 DOM API；检查失败不能触发脚本错误或影响测高。
      return;
    }
    const issues = result.issues.filter(
      ([rule, index]) => rule === "script" || previous.get(rule) === index,
    );
    previous = new Map(result.issues);
    if (issues.length !== result.issues.length) schedule();
    const payload = { type: "diagnostics", version, issues, partial: result.partial };
    const signature = JSON.stringify(payload);
    if (!sent && !issues.length && !result.partial) return;
    if (signature !== sent) {
      sent = signature;
      post(payload);
    }
  }
  function schedule() {
    if (timer === undefined && enabled && !document.hidden)
      timer = setTimeout(sample, Math.max(40, Math.ceil(last + 500 - performance.now())));
  }
  function reset() {
    clearTimeout(timer);
    timer = undefined;
    previous.clear();
    sent = "";
  }
  document.addEventListener("visibilitychange", () => {
    reset();
    schedule();
  });
  window.addEventListener("pagehide", () => {
    enabled = false;
    reset();
  });
  window.addEventListener("resize", schedule);
  return {
    schedule,
    error() {
      failed = true;
      schedule();
    },
    set(active, revision) {
      reset();
      enabled = active;
      version = revision;
      schedule();
    },
  };
}
