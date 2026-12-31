// 全局画板懒加载宿主：未打开时不加载 Excalidraw 运行时与样式分包；
// 首次挂载前经 loadExcalidraw() 注入同源资源路径与内嵌 Noto Sans SC 中文字体，
// 关闭时保留实例 220ms 让 Radix Dialog 完成退场动效，再释放画布资源。

import { lazy, Suspense, useEffect, useState } from "react";
import { type SketchOpenRequest, useSketchModal } from "@/store/sketch";
import { loadExcalidraw } from "./excalidraw-runtime";

const LazySketchDialog = lazy(async () => {
  await loadExcalidraw();
  return import("./sketch-dialog");
});

export function SketchModalHost() {
  const request = useSketchModal((state) => state.request);
  const close = useSketchModal((state) => state.close);
  const [mounted, setMounted] = useState<{ id: number; request: SketchOpenRequest } | null>(null);

  useEffect(() => {
    if (request) {
      setMounted((prev) =>
        prev?.request === request ? prev : { id: (prev?.id ?? 0) + 1, request },
      );
      return;
    }
    if (!mounted) return;
    const timer = window.setTimeout(() => setMounted(null), 220);
    return () => window.clearTimeout(timer);
  }, [request, mounted]);

  if (!mounted) return null;

  return (
    <Suspense fallback={null}>
      <LazySketchDialog
        key={mounted.id}
        open={request !== null}
        request={mounted.request}
        onClose={close}
      />
    </Suspense>
  );
}
