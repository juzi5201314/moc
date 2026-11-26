// moc 品牌图形标（双拱光标 01-A）与配套几何字标。
// 脱离 lucide 图标集，采用专属 SVG 路径以保证线宽、圆弧与品牌强调色严格一致。

import { cn } from "@/lib/utils";

/** moc 极简图形标：双拱小写 m + 基线齐平的 brand 光标圆点。 */
export function MocLogo({ className, label }: { className?: string; label?: string }) {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="6 6 52 52"
      role={label ? "img" : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : true}
      className={cn("size-6 shrink-0", className)}
    >
      {label && <title>{label}</title>}
      <path
        d="M13 46V27.5a9.5 9.5 0 0 1 19 0V46M32 27.5a9.5 9.5 0 0 1 19 0V33.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="6.5"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <circle cx="51" cy="45.8" r="3.45" className="fill-brand" />
    </svg>
  );
}

/** moc 几何字标：与 MocLogo 共用同圆弧几何语言。 */
export function MocWordmark({ className, label }: { className?: string; label?: string }) {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="0 0 88 32"
      role={label ? "img" : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : true}
      className={cn("h-6 w-auto shrink-0", className)}
    >
      {label && <title>{label}</title>}
      <g
        fill="none"
        stroke="currentColor"
        strokeWidth="3.2"
        strokeLinecap="round"
        strokeLinejoin="round"
      >
        <path d="M4 23.6V15.6a7.2 7.2 0 0 1 14.4 0v8M18.4 15.6a7.2 7.2 0 0 1 14.4 0v8" />
        <circle cx="52" cy="16" r="8" />
        <path d="M82.25 21.56A8 8 0 1 1 82.25 10.44" />
      </g>
    </svg>
  );
}
