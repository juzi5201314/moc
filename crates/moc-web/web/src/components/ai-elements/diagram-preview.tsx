import { useCallback, useEffect, useEffectEvent, useMemo, useState } from "react";
import { Streamdown } from "streamdown";
import { useT } from "@/lib/i18n";
import { useIsDark } from "@/lib/use-dark";
import { Shimmer } from "./shimmer";
import { previewSvg, readFigureTokens, SVG_ALLOWED_TAGS } from "./svg-figure";

const FRAME_MS = 120;

/** 首帧立即绘制，之后只取最新文本。慢布局不排队，围栏闭合或主题切换时丢弃旧任务。 */
export function useDiagramPreview<T>(
  code: string | null,
  draw: (source: string, signal: AbortSignal, previous: string) => T | null | Promise<T | null>,
  show: (frame: T) => void,
) {
  const latest = useEffectEvent(() => code);
  const streaming = code !== null;
  useEffect(() => {
    if (!streaming) return;
    const controller = new AbortController();
    let previous = "";
    let busy = false;
    const tick = async () => {
      const source = latest();
      if (busy || !source || source === previous) return;
      busy = true;
      try {
        const frame = await draw(source, controller.signal, previous);
        if (!controller.signal.aborted && frame !== null) show(frame);
      } catch {
        // 半截语句解析失败时保留上一帧，最终结果交给完整围栏的渲染器。
      } finally {
        previous = source;
        busy = false;
      }
    };
    void tick();
    const timer = window.setInterval(tick, FRAME_MS);
    return () => {
      controller.abort();
      window.clearInterval(timer);
    };
  }, [streaming, draw, show]);
}

export function DiagramPending() {
  const t = useT();
  return <Shimmer className="text-xs">{t("act.generating")}</Shimmer>;
}

export function StreamingSvg({ code }: { code: string }) {
  const dark = useIsDark();
  const tokens = useMemo(() => readFigureTokens(dark), [dark]);
  const draw = useCallback((source: string) => previewSvg(source, tokens), [tokens]);
  const [svg, setSvg] = useState<string | null>(null);
  useDiagramPreview(code, draw, setSvg);
  if (!svg) return <DiagramPending />;
  // 和成图一样再过一遍 rehype-sanitize，但不为临时补齐的图提供复制和下载。
  return (
    <Streamdown mode="static" allowedTags={SVG_ALLOWED_TAGS} data-md-svg="" aria-busy>
      {svg}
    </Streamdown>
  );
}
