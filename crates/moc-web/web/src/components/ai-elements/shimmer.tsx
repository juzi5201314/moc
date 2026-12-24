"use client";

import type { CSSProperties, ElementType } from "react";
import { memo } from "react";
import { cn } from "@/lib/utils";

export interface TextShimmerProps {
  children: string;
  as?: ElementType;
  className?: string;
  duration?: number;
  /** 保留向后兼容的属性签名；当前实现采用纯 GPU opacity 合成以消除主线程 144Hz 重绘。 */
  spread?: number;
}

const ShimmerComponent = ({
  children,
  as: Component = "p",
  className,
  duration = 2,
}: TextShimmerProps) => (
  <Component
    className={cn("moc-shimmer relative inline-block text-muted-foreground", className)}
    style={
      {
        "--moc-shimmer-duration": `${duration}s`,
      } as CSSProperties
    }
  >
    {children}
  </Component>
);

export const Shimmer = memo(ShimmerComponent);
