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
import { dismissShellPrompt, useShellCheck, useShellCheckSync } from "@/store/shell-check";
import { openSettings, useUi } from "@/store/ui";

// 固定到已验证过工作区隔离、子进程和管道的上游快照，不把用户引向尚未合入修复的稳定版。
const testedRelease =
  "https://github.com/git-for-windows/git-snapshots/releases/tag/prerelease-2.98.0-rc2.windows.1-8-gbc7d710cfd-20261217105111";

export function ShellCheckDialog() {
  useShellCheckSync();
  const t = useT();
  const report = useShellCheck((state) => state.report);
  const busy = useUi((state) => state.settings.open || state.doctor);
  if (busy || !report?.show_prompt || report.status !== "incompatible_msys") return null;
  return (
    <Dialog open onOpenChange={(open) => !open && dismissShellPrompt()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("shellCheck.title")}</DialogTitle>
          <DialogDescription>{t("shellCheck.message")}</DialogDescription>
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
          <Button asChild>
            <a
              href={testedRelease}
              target="_blank"
              rel="noopener noreferrer"
              onClick={dismissShellPrompt}
            >
              {t("shellCheck.preview")}
              <ExternalLinkIcon />
            </a>
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
