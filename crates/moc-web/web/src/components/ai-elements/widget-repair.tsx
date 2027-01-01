import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { useComposer } from "@/store/composer";
import { requestComposerFocus } from "@/store/ui";
import type { Findings } from "./widget-diagnostics";
import { isWidgetArtifactUri } from "./widget-fence";

export function appendWidgetPrompt(sessionId: string, text: string) {
  const composer = useComposer.getState();
  const existing = composer.drafts[sessionId]?.text ?? "";
  composer.setText(sessionId, existing ? `${existing}\n\n${text}` : text);
  requestComposerFocus();
}

export type WidgetPosition = { message: string; fence: number };

export function WidgetRepair({
  issues,
  src,
  position,
  fill,
}: {
  issues: Findings;
  src?: string;
  position?: WidgetPosition;
  fill?: (text: string) => boolean;
}) {
  const t = useT();
  if (!fill || !issues.length) return null;
  const target =
    src && isWidgetArtifactUri(src)
      ? src
      : position && t("widget.inline_target", { message: position.message, fence: position.fence });
  if (!target) return null;
  const repair = () => {
    const findings = issues
      .map(([rule, n]) => `${t(`widget.rule.${rule}`)}${n ? ` (#${n})` : ""}`)
      .join("; ");
    fill?.(t("widget.fix_prompt", { target, findings }));
  };
  return (
    <Button size="xs" variant="ghost" onClick={repair}>
      {t("widget.fix_with_agent")}
    </Button>
  );
}
