// `/doctor`：环境诊断——连接、协议、服务端事实（/doctor.json）与浏览器侧检查，
// 每行一项，异常行给出修复建议。对应 TUI 的终端能力诊断。

import { CheckIcon, ChevronDownIcon, CircleAlertIcon, Loader2Icon } from "lucide-react";
import { useEffect, useState } from "react";
import { FoldPanel } from "@/components/common/motion";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { type DoctorInfo, fetchDoctor } from "@/lib/web-api";
import { rpc } from "@/protocol/client";
import type { PingResult, WorkspaceGitBranchResult } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { permissionKey, permissionOptions, usePermissions } from "@/store/permissions";
import { useSessions } from "@/store/sessions";
import { testedGitRelease, useShellCheck } from "@/store/shell-check";
import { useTabs } from "@/store/tabs";
import { useUi } from "@/store/ui";

type RowStatus = "ok" | "warn" | "loading";
type Row = {
  label: string;
  status: RowStatus;
  text: string;
  warning?: string;
  details?: string[];
  link?: { href: string; label: string };
};

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function DoctorDialog() {
  const t = useT();
  const open = useUi((state) => state.doctor);
  const server = useConnection((state) => state.server);
  const status = useConnection((state) => state.status);
  const handshakeError = useConnection((state) => state.handshakeError);
  const config = useConnection((state) => state.config);
  const [info, setInfo] = useState<DoctorInfo | null>(null);
  const [rttMs, setRttMs] = useState<number | null>(null);
  const [branch, setBranch] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const online = status === "online";
  const sandbox = useSandboxRow(info, open && online, config?.cwd);
  const shell = useShellCheck((state) => state.report);

  useEffect(() => {
    if (!open) return;
    let alive = true;
    setError(null);
    void fetchDoctor()
      .then((result) => alive && setInfo(result))
      .catch((failure: unknown) => alive && setError(errorText(failure)));
    const at = Date.now();
    void rpc
      .call<PingResult>("ping", {})
      .then(() => alive && setRttMs(Date.now() - at))
      .catch(() => undefined);
    const cwd = useConnection.getState().config?.cwd;
    if (cwd) {
      void rpc
        .call<WorkspaceGitBranchResult>("workspace/git_branch", { cwd })
        .then(
          (result) =>
            alive &&
            setBranch(
              result.branch ??
                (result.detached
                  ? result.head_oid
                    ? `detached · ${result.head_oid}`
                    : "HEAD"
                  : null),
            ),
        )
        .catch(() => undefined);
    }
    return () => {
      alive = false;
    };
  }, [open]);

  const featureStates = config?.features ?? {};
  const browser = info?.browser;
  const features = Object.values(featureStates).filter(Boolean).length;
  const rows: (Row | null)[] = [
    {
      label: t("dr.conn"),
      status: handshakeError ? "warn" : online ? "ok" : "loading",
      text: handshakeError
        ? t("sb.handshake_failed", { error: handshakeError.message })
        : online
          ? t("dr.ws_ok", { rtt: rttMs !== null ? t("dr.ping", { n: rttMs }) : "" })
          : t("dr.waiting"),
    },
    {
      label: t("dr.proto"),
      status: online ? "ok" : handshakeError ? "warn" : "loading",
      text: server
        ? t("dr.server_info", {
            name: server.server.name,
            version: server.server.version,
            proto: server.protocol_version,
          })
        : t("dr.no_handshake"),
    },
    info && {
      label: t("dr.runtime"),
      status: "ok",
      text: `${info.os}/${info.arch} · moc web ${info.version}`,
    },
    info && {
      label: t("dr.config_dir"),
      status: "ok",
      text: info.configHome,
    },
    info && {
      label: "Git",
      status: info.gitVersion !== null ? "ok" : "warn",
      text: info.gitVersion
        ? [info.gitVersion, branch].filter(Boolean).join(" · ")
        : t("dr.no_git"),
      details: branch && config?.cwd ? [config.cwd] : undefined,
    },
    sandbox,
    shell && {
      label: "Shell",
      status: shell.status === "ready" ? "ok" : "warn",
      text: shell.runtime_version ? `${shell.shell} · MSYS2 ${shell.runtime_version}` : shell.shell,
      warning:
        shell.status === "incompatible_msys"
          ? t("shellCheck.message")
          : shell.status === "incompatible"
            ? t("shellCheck.incompatible")
            : shell.status === "failed"
              ? t("shellCheck.failed")
              : undefined,
      details: shell.detail ? [shell.path, shell.detail] : [shell.path],
      link:
        shell.status === "incompatible_msys"
          ? { href: testedGitRelease, label: t("shellCheck.preview") }
          : undefined,
    },
    browser
      ? {
          label: t("dr.browser_engine"),
          status: !browser.enabled || browser.resolved !== null ? "ok" : "warn",
          text: browser.resolved
            ? browser.resolved + (browser.enabled ? "" : t("dr.browser_engine_disabled"))
            : t(browser.enabled ? "dr.no_browser_engine" : "dr.browser_engine_off"),
          details: browser.path ? [browser.path] : undefined,
          warning: browser.enabled && browser.guidance ? browser.guidance : undefined,
        }
      : null,
    {
      label: t("dr.browser"),
      status: navigator.onLine ? "ok" : "warn",
      text: `${navigator.language} · ${navigator.onLine ? t("dr.online") : t("dr.offline")}`,
    },
    config && {
      label: t("dr.features"),
      status: "ok",
      text: t("dr.features_text", {
        on: features,
        total: Object.keys(featureStates).length,
        models: config.models.length,
      }),
    },
  ];

  return (
    <Dialog open={open} onOpenChange={(next) => !next && useUi.getState().set({ doctor: false })}>
      <DialogContent className="flex max-h-[85dvh] flex-col sm:max-w-xl">
        <DialogHeader className="text-left">
          <DialogTitle>{t("dr.title")}</DialogTitle>
          <DialogDescription>{t("dr.desc")}</DialogDescription>
        </DialogHeader>
        <div className="@container min-h-0 overflow-y-auto wrap-anywhere">
          <dl className="grid grid-cols-1 divide-y divide-border-subtle text-ui @min-[25rem]:grid-cols-[max-content_minmax(0,1fr)] @min-[25rem]:gap-x-5">
            {rows.map((row) => row && <CheckRow key={row.label} row={row} />)}
          </dl>
          {error && (
            <p role="alert" className="mt-3 text-sm text-destructive">
              {t("dr.fetch_failed", { error })}
            </p>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}

function useSandboxRow(info: DoctorInfo | null, online: boolean, defaultCwd?: string): Row | null {
  const t = useT();
  const session = useTabs((state) => state.active) ?? "draft-session";
  const cwd = useSessions((state) => state.draftSession?.cwd) ?? defaultCwd;
  const policy = usePermissions((state) => state.byKey[permissionKey(session, cwd)]);
  useEffect(() => {
    if (online) void permissionOptions(session, cwd, true).catch(() => undefined);
  }, [online, session, cwd]);

  if (!info) return null;
  const label = t("dr.sandbox");
  const options = policy?.options;
  const details = new Set<string>();
  if (policy?.error) details.add(policy.error);
  for (const item of options?.modes ?? []) {
    if (item.reason) details.add(`${item.mode.replace("_", "-")}: ${item.reason}`);
  }
  for (const line of info.sandbox.diagnostics) details.add(line);
  if (!options) {
    return {
      label,
      status: policy?.error ? "warn" : "loading",
      text: policy?.error
        ? t("dr.permission_failed")
        : t(online ? "common.loading" : "dr.no_handshake"),
      details: [...details],
    };
  }

  const available = options.modes.filter((item) => item.available);
  const currentAvailable = available.some((item) => item.mode === options.current);
  const modes = available
    .filter((item) => item.mode !== "yolo")
    .map((item) => item.mode.replace("_", "-"));
  const sandboxed = modes.some((mode) => mode !== "full");
  return {
    label,
    status: currentAvailable && sandboxed ? "ok" : "warn",
    text: sandboxed ? t("dr.sandbox_modes", { modes: modes.join(", ") }) : t("dr.no_sandbox"),
    warning: currentAvailable ? undefined : t("perm.unavailable"),
    details: [...details],
  };
}
function CheckRow({ row }: { row: Row }) {
  const t = useT();
  const [expanded, setExpanded] = useState(false);
  return (
    <div className="col-span-full grid grid-cols-subgrid items-start py-2 first:pt-0 last:pb-0">
      <dt className="flex items-center gap-2 leading-6 text-muted-foreground">
        {row.status === "loading" ? (
          <Loader2Icon className="size-3.5 shrink-0 animate-spin text-text-tertiary" />
        ) : row.status === "ok" ? (
          <CheckIcon className="size-3.5 shrink-0 text-success" />
        ) : (
          <CircleAlertIcon className="size-3.5 shrink-0 text-warn" />
        )}
        {row.label}
      </dt>
      <dd className="flex min-w-0 items-start justify-between gap-2 pl-5.5 @min-[25rem]:pl-0">
        <div className="min-w-0 whitespace-pre-wrap leading-6">
          {row.text}
          {row.warning && <p className="text-xs text-muted-foreground">{row.warning}</p>}
          {row.link && (
            <a
              href={row.link.href}
              target="_blank"
              rel="noopener noreferrer"
              className="text-xs text-brand hover:underline"
            >
              {row.link.label}
            </a>
          )}
        </div>
        {!!row.details?.length && (
          <Button
            variant="ghost"
            size="icon-sm"
            className="-my-1"
            aria-label={t("dr.details", { label: row.label })}
            aria-expanded={expanded}
            onClick={() => setExpanded(!expanded)}
          >
            <ChevronDownIcon
              className={cn("motion-safe:transition-transform", expanded && "rotate-180")}
            />
          </Button>
        )}
      </dd>
      {!!row.details?.length && (
        <dd className="col-span-full min-w-0">
          <FoldPanel open={expanded} innerClassName="pt-2">
            <ul className="divide-y divide-border-subtle rounded-lg bg-muted px-3 text-xs whitespace-pre-wrap">
              {row.details.map((line) => (
                <li key={line} className="py-1.5 leading-relaxed">
                  {line}
                </li>
              ))}
            </ul>
          </FoldPanel>
        </dd>
      )}
    </div>
  );
}
