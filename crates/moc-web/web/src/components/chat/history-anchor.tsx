import { Component, type ReactNode } from "react";

// 浏览器在 rAF 之后才交付 ResizeObserver。嵌套窗口可能再撑高一轮，连续两帧稳定后才交还定位。
export function settlePrepend(
  root: HTMLElement,
  measure: () => boolean,
  done: () => void,
  row?: HTMLElement,
) {
  const listeners = new AbortController();
  let frame: number;
  let quiet = 0;
  // 尺寸变化在当前绘制前补偿，rAF 还负责捕捉总高度不变的行内重排。
  const observer =
    row &&
    new ResizeObserver(() => {
      if (measure()) quiet = 0;
    });
  if (row) observer?.observe(row);
  const stop = () => {
    cancelAnimationFrame(frame);
    observer?.disconnect();
    listeners.abort();
    done();
  };
  const sample = () => {
    quiet = measure() ? 0 : quiet + 1;
    if (quiet >= 2) stop();
    else frame = requestAnimationFrame(sample);
  };
  frame = requestAnimationFrame(sample);
  // 包括点击侧边刻度与拖动原生滚动条；程序补偿本身也会产生 scroll 事件，不能据此取消。
  for (const type of ["wheel", "pointerdown", "touchstart", "keydown"]) {
    root.ownerDocument.addEventListener(type, stop, {
      capture: true,
      passive: true,
      signal: listeners.signal,
    });
  }
  return stop;
}

type Props = {
  cursor?: string;
  scroller: () => HTMLElement | null;
  atBottom: () => boolean;
  adjust: (top: number) => void;
  children: ReactNode;
};

// 短列表的包装层是 display: contents，实际位置由子节点提供。
function bounds(item: HTMLElement) {
  const rect = item.getBoundingClientRect();
  return rect.height ? rect : item.firstElementChild?.getBoundingClientRect();
}

function capture(root: HTMLElement) {
  const gap = root.querySelector<HTMLElement>("[data-history-gap]");
  const row = gap?.closest<HTMLElement>("[data-index]");
  if (!gap || !row) return null;
  const top = root.getBoundingClientRect().top;
  const bottom = row.getBoundingClientRect().bottom;
  // 提问仍在眼前时让新内容向下展开；整轮已在上方时由外层虚拟器补偿。
  if (gap.getBoundingClientRect().bottom > top || bottom <= top) return null;
  let anchor: { key: string; top: number } | undefined;
  for (const item of row.querySelectorAll<HTMLElement>("[data-thread-item]")) {
    const key = item.dataset.threadItem;
    const rect = bounds(item);
    if (!key || !rect || rect.bottom <= top || !rect.height) continue;
    // 优先选穿过视口上沿的最内层活动行，其次选上沿下方第一行。
    if (anchor && rect.top > top) break;
    anchor = { key, top: rect.top };
  }
  return { row, anchor, bottom };
}

/** 仅在补读提交前采样旧布局。普通流式更新不测量，插入期间只纠正锚点实际位移。 */
export class HistoryAnchor extends Component<Props> {
  private stop?: () => void;

  getSnapshotBeforeUpdate(previous: Props) {
    if (!previous.cursor || previous.cursor === this.props.cursor || this.props.atBottom())
      return null;
    const root = this.props.scroller();
    return root && capture(root);
  }

  componentDidUpdate(_previous: Props, _state: unknown, snapshot: ReturnType<typeof capture>) {
    if (!snapshot) return;
    this.stop?.();
    const root = this.props.scroller();
    if (!root) return;
    const { row, anchor, bottom } = snapshot;
    const restore = () => {
      if (!row.isConnected) return false;
      // 活动窗口因换页暂时卸载原节点时，先按同轮尾部估位，重新挂载后再精确对齐。
      let delta = row.getBoundingClientRect().bottom - bottom;
      if (anchor) {
        for (const item of row.querySelectorAll<HTMLElement>("[data-thread-item]")) {
          if (item.dataset.threadItem !== anchor.key) continue;
          const rect = bounds(item);
          if (rect?.height) delta = rect.top - anchor.top;
          break;
        }
      }
      if (Math.abs(delta) < 1) return false;
      const top = root.scrollTop;
      this.props.adjust(top + delta);
      return root.scrollTop !== top;
    };
    restore();
    this.stop = settlePrepend(
      root,
      restore,
      () => {
        this.stop = undefined;
      },
      row,
    );
  }

  componentWillUnmount() {
    this.stop?.();
  }

  render() {
    return this.props.children;
  }
}
