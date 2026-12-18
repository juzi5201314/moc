// 内置供应商预设单色矢量标志：低饱和 currentColor 线条/几何图形，
// 与 DESIGN.md 克制灰阶视觉语言保持一致，供预设选择胶囊复用。

import { SlidersHorizontalIcon } from "lucide-react";
import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

type IconProps = { className?: string };

const BASE = "size-3.5 shrink-0";

function OpenAiMark({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" fill="none" aria-hidden="true" className={cn(BASE, className)}>
      <circle cx="8" cy="8" r="2.2" stroke="currentColor" strokeWidth="1.25" />
      <path
        d="M8 2.2a2.6 2.6 0 0 1 2.55 2.1M13 5.1a2.6 2.6 0 0 1-.52 3.28M13 10.9a2.6 2.6 0 0 1-3.1 1.18M8 13.8a2.6 2.6 0 0 1-2.55-2.1M3 10.9a2.6 2.6 0 0 1 .52-3.28M3 5.1A2.6 2.6 0 0 1 6.1 3.92"
        stroke="currentColor"
        strokeWidth="1.3"
        strokeLinecap="round"
      />
      <path
        d="M8 2.2 5.4 6.6M13 5.1H7.9M13 10.9 10.4 6.5M8 13.8l2.6-4.4M3 10.9h5.1M3 5.1l2.6 4.4"
        stroke="currentColor"
        strokeWidth="1.2"
        strokeLinecap="round"
      />
    </svg>
  );
}

function AnthropicMark({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" fill="none" aria-hidden="true" className={cn(BASE, className)}>
      <path
        d="M2.2 12.5 5.8 3.5l3.6 9M3.6 9.6h4.4M10.4 3.5l3.4 9"
        stroke="currentColor"
        strokeWidth="1.5"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function DeepSeekMark({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" fill="none" aria-hidden="true" className={cn(BASE, className)}>
      <path
        d="M2.2 9.4c1-2.9 3.6-4.8 6.6-4.8 2.5 0 4.2 1.3 5 3.1-1.3-.5-2.4-.3-3.4.5-.8.7-1.1 1.7-1.1 2.7-2.6.5-5.2-.1-7.1-1.5Z"
        stroke="currentColor"
        strokeWidth="1.35"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <circle cx="9.2" cy="7.2" r="0.8" fill="currentColor" />
    </svg>
  );
}

function OpenRouterMark({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" fill="none" aria-hidden="true" className={cn(BASE, className)}>
      <path
        d="M2.2 8h3.3c1.6 0 2.4-3.5 4.4-3.5h3.4M5.5 8c1.6 0 2.4 3.5 4.4 3.5h3.4M11.7 2.8l1.8 1.7-1.8 1.7M11.7 9.8l1.8 1.7-1.8 1.7"
        stroke="currentColor"
        strokeWidth="1.35"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function GeminiMark({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" fill="none" aria-hidden="true" className={cn(BASE, className)}>
      <path
        d="M8 1.8c.55 3.65 2.55 5.65 6.2 6.2-3.65.55-5.65 2.55-6.2 6.2-.55-3.65-2.55-5.65-6.2-6.2 3.65-.55 5.65-2.55 6.2-6.2Z"
        stroke="currentColor"
        strokeWidth="1.35"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function VertexAiMark({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" fill="none" aria-hidden="true" className={cn(BASE, className)}>
      <path
        d="M8 2.2 13 5.1v5.8L8 13.8 3 10.9V5.1L8 2.2ZM8 8V2.2M8 8l5 2.9M8 8l-5 2.9"
        stroke="currentColor"
        strokeWidth="1.3"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <circle cx="8" cy="8" r="1.2" fill="currentColor" />
    </svg>
  );
}

function XaiMark({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" fill="none" aria-hidden="true" className={cn(BASE, className)}>
      <path
        d="M3 13 13 3M3.3 3.3 7.2 7.2M8.8 8.8l3.9 3.9"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
      />
    </svg>
  );
}

function OllamaMark({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" fill="none" aria-hidden="true" className={cn(BASE, className)}>
      <path
        d="M5.2 6.4V3.1a1.1 1.1 0 0 1 2.2 0v2.5h1.2V3.1a1.1 1.1 0 0 1 2.2 0v3.3A4.1 4.1 0 0 1 12.2 9.6c0 2.2-1.8 3.9-4.2 3.9s-4.2-1.7-4.2-3.9c0-1.3.5-2.4 1.4-3.2Z"
        stroke="currentColor"
        strokeWidth="1.3"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <circle cx="6.5" cy="9.1" r="0.7" fill="currentColor" />
      <circle cx="9.5" cy="9.1" r="0.7" fill="currentColor" />
    </svg>
  );
}

function AzureMark({ className }: IconProps) {
  return (
    <svg viewBox="0 0 16 16" fill="none" aria-hidden="true" className={cn(BASE, className)}>
      <path
        d="M2.2 12.2 6.4 3.4l3.1 6.1-2.5 2.7H2.2Zm6.1-5.8 2.1-3 3.4 8.8H8.6"
        stroke="currentColor"
        strokeWidth="1.35"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

/** 按内置供应商预设 key 渲染单色 14px 矢量标志。 */
export function ProviderIcon({
  presetKey,
  className,
}: {
  presetKey: string;
  className?: string;
}): ReactNode {
  switch (presetKey) {
    case "openai":
      return <OpenAiMark className={className} />;
    case "anthropic":
      return <AnthropicMark className={className} />;
    case "deepseek":
      return <DeepSeekMark className={className} />;
    case "openrouter":
      return <OpenRouterMark className={className} />;
    case "gemini":
      return <GeminiMark className={className} />;
    case "vertex_ai":
      return <VertexAiMark className={className} />;
    case "xai":
      return <XaiMark className={className} />;
    case "ollama":
      return <OllamaMark className={className} />;
    case "azure":
      return <AzureMark className={className} />;
    default:
      return <SlidersHorizontalIcon className={cn(BASE, className)} />;
  }
}
