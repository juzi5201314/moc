import { ExternalLinkIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useT } from "@/lib/i18n";
import {
  dismissShellPrompt,
  testedGitRelease,
  useShellCheck,
  useShellCheckSync,
} from "@/store/shell-check";
import { openSettings, useUi } from "@/store/ui";

export function ShellCheckDialog() {
  useShellCheckSync();
  const t = useT();
  const report = useShellCheck((state) => state.report);
  const busy = useUi((state) => state.settings.open || state.doctor);
  if (busy || !report?.show_prompt) return null;
  const msys = report.status === "incompatible_msys";
  if (!msys && report.status !== "incompatible") return null;
  return (
    <Dialog open onOpenChange={(open) => !open && dismissShellPrompt()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("shellCheck.title")}</DialogTitle>
          <DialogDescription>
            {t(msys ? "shellCheck.message" : "shellCheck.incompatible")}
          </DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-1 text-sm">
          <span>
            {report.shell}
            {report.runtime_version && ` · MSYS2 ${report.runtime_version}`}
          </span>
          <span className="break-all font-mono text-xs text-muted-foreground">{report.path}</span>
          {report.detail && (
            <details className="text-xs text-muted-foreground">
              <summary className="cursor-pointer">{t("shellCheck.details")}</summary>
              <code className="break-all">{report.detail}</code>
            </details>
          )}
        </div>
        <DialogFooter>
          <Button variant="ghost" onClick={dismissShellPrompt}>
            {t("shellCheck.later")}
          </Button>
          <Button
            variant="secondary"
            onClick={() => {
              dismissShellPrompt();
              openSettings("tools");
            }}
          >
            {t("shellCheck.switch")}
          </Button>
          {msys && (
            <Button asChild>
              <a
                href={testedGitRelease}
                target="_blank"
                rel="noopener noreferrer"
                onClick={dismissShellPrompt}
              >
                {t("shellCheck.preview")}
                <ExternalLinkIcon />
              </a>
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
