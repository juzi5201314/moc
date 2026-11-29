// 全局画板懒加载宿主：未打开时不加载画板与 perfect-freehand 分包。

import { lazy, Suspense } from "react";
import { useSketchModal } from "@/store/sketch";

const LazySketchDialog = lazy(() => import("./sketch-dialog"));

export function SketchModalHost() {
  const request = useSketchModal((state) => state.request);
  const close = useSketchModal((state) => state.close);

  if (!request) return null;

  return (
    <Suspense fallback={null}>
      <LazySketchDialog request={request} onClose={close} />
    </Suspense>
  );
}
