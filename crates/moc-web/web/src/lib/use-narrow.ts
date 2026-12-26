import { useEffect, useState } from "react";
import { MOBILE_VIEWPORT, NARROW_VIEWPORT } from "@/store/layout";

function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState(() =>
    typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia(query).matches
      : false,
  );
  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const media = window.matchMedia(query);
    const onChange = () => setMatches(media.matches);
    setMatches(media.matches);
    media.addEventListener("change", onChange);
    return () => media.removeEventListener("change", onChange);
  }, [query]);
  return matches;
}

/** 窗口是否窄于 {@link NARROW_VIEWPORT}：侧栏与检查面板据此切换为浮层。 */
export function useNarrow(): boolean {
  return useMediaQuery(`(max-width: ${NARROW_VIEWPORT - 1}px)`);
}

/** 窗口是否为手机宽度（窄于 {@link MOBILE_VIEWPORT}）：主舞台占满屏幕，导航栏收入抽屉。 */
export function useMobile(): boolean {
  return useMediaQuery(`(max-width: ${MOBILE_VIEWPORT - 1}px)`);
}
