import { type RefObject, useEffect, useRef } from "react";

const rules = [
  "script",
  "overflow",
  "variable",
  "state",
  "selection",
  "clip",
  "contrast",
  "svg",
  "narrow",
  "palette",
] as const;
export type WidgetRule = (typeof rules)[number];
export type Findings = [Exclude<WidgetRule, "narrow" | "palette">, number][];

// 版本由宿主分配；沙盒只能在白名单内选择规则与采样序号。
export function parseFindings(data: Record<string, unknown>, version: number): Findings | null {
  if (
    data.type !== "diagnostics" ||
    data.version !== version ||
    typeof data.partial !== "boolean" ||
    !Array.isArray(data.issues) ||
    data.issues.length > 5 ||
    Object.keys(data).length !== 6
  )
    return null;
  const result: Findings = [];
  for (const pair of data.issues) {
    if (!Array.isArray(pair) || pair.length !== 2) return null;
    const [rule, index] = pair;
    if (
      !rules.includes(rule) ||
      !Number.isInteger(index) ||
      index < 0 ||
      index > 199 ||
      result.some(([r]) => r === rule)
    )
      return null;
    if (rule !== "narrow" && rule !== "palette") result.push([rule, index]);
  }
  return result;
}

export function useWidgetDiagnostics(
  frame: RefObject<HTMLIFrameElement | null>,
  id: string,
  theme: string,
  active: boolean,
  onChange?: (value: Findings) => void,
) {
  const callback = useRef(onChange);
  callback.current = onChange;
  const version = useRef(0);
  const receive = useRef<(data: Record<string, unknown>) => void>(() => {});
  // biome-ignore lint/correctness/useExhaustiveDependencies: 主题或字号变化使前一版测量失效
  useEffect(() => {
    const element = frame.current;
    const target = element?.contentWindow;
    if (!target || !element || !active) return;
    let visible = false;
    let last = -Infinity;
    let signature = "";
    const toggle = (next: boolean) => {
      if (next === visible) return;
      visible = next;
      signature = "";
      last = -Infinity;
      target.postMessage(
        { channel: "moc-widget", id, type: "inspect", active: next, version: ++version.current },
        "*",
      );
      if (!next) callback.current?.([]);
    };
    receive.current = (data) => {
      const now = performance.now();
      if (!visible || now - last < 450) return;
      const issues = parseFindings(data, version.current);
      if (!issues) return;
      last = now;
      const next = JSON.stringify(issues);
      if (signature === next) return;
      signature = next;
      callback.current?.(issues);
    };
    let intersecting = typeof IntersectionObserver === "undefined";
    let disposed = false;
    const update = () => toggle(!disposed && intersecting && !document.hidden);
    const observer = intersecting
      ? null
      : new IntersectionObserver(([entry]) => {
          intersecting = entry.isIntersecting;
          update();
        });
    observer?.observe(element);
    document.addEventListener("visibilitychange", update);
    update();
    return () => {
      disposed = true;
      document.removeEventListener("visibilitychange", update);
      observer?.disconnect();
      toggle(false);
      receive.current = () => {};
    };
  }, [frame, id, theme, active]);
  return receive;
}
