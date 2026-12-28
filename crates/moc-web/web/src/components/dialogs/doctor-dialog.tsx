// `/doctor`：环境诊断——连接、协议、服务端事实（/doctor.json）与浏览器侧检查，
// 每行一项，异常行给出修复建议。对应 TUI 的终端能力诊断。

import { CheckCircle2Icon, CircleAlertIcon, Loader2Icon } from "lucide-react";
import { useEffect, useState } from "react";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useT } from "@/lib/i18n";
import { type DoctorInfo, fetchDoctor } from "@/lib/web-api";
import { rpc } from "@/protocol/client";
import type { PingResult, WorkspaceGitBranchResult } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { permissionKey, permissionOptions, usePermissions } from "@/store/permissions";
import { useSessions } from "@/store/sessions";
import { useTabs } from "@/store/tabs";
import { useUi } from "@/store/ui";

type RowStatus = "ok" | "warn" | "loading";
type Row = { label: string; status: RowStatus; text: string };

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
  const session = useTabs((state) => state.active) ?? "draft-session";
  const cwd = useSessions((state) => state.draftSession?.cwd) ?? config?.cwd;
  const policy = usePermissions((state) => state.byKey[permissionKey(session, cwd)]);
  useEffect(() => {
    if (open && status === "online")
      void permissionOptions(session, cwd, true).catch(() => undefined);
  }, [open, status, session, cwd]);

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

  const online = status === "online";
  const featureStates = config?.features ?? {};
  const modes =
    policy?.options?.modes
      .filter((item) => item.available && item.mode !== "yolo")
      .map((item) => item.mode.replace("_", "-")) ?? [];
  const details = new Set(info?.sandbox.diagnostics);
  if (
    policy?.options &&
    !policy.options.modes.some((item) => item.mode === policy.options?.current && item.available)
  ) {
    details.add(t("perm.unavailable"));
  }
  for (const item of policy?.options?.modes ?? []) {
    if (item.reason) details.add(`${item.mode.replace("_", "-")}: ${item.reason}`);
  }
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
        ? `${info.gitVersion}${branch ? t("dr.git_branch", { cwd: config?.cwd ?? "", branch }) : ""}`
        : t("dr.no_git"),
    },
    info && {
      label: t("dr.sandbox"),
      status: !policy?.error && modes.length > 1 ? "ok" : "warn",
      text: [
        policy?.error ??
          t(modes.length > 1 ? "dr.sandbox_modes" : "dr.no_sandbox", { modes: modes.join(", ") }),
        ...details,
      ].join(" · "),
    },
    info?.browser
      ? {
          label: t("dr.browser_engine"),
          status: !info.browser.enabled || info.browser.resolved !== null ? "ok" : "warn",
          text: info.browser.resolved
            ? `${
                info.browser.path
                  ? t("dr.browser_engine_ok", {
                      browser: info.browser.resolved,
                      path: info.browser.path,
                    })
                  : info.browser.resolved
              }${info.browser.enabled ? "" : t("dr.browser_engine_disabled")}`
            : !info.browser.enabled
              ? t("dr.browser_engine_off")
              : info.browser.guidance
                ? `${t("dr.no_browser_engine")}\n${info.browser.guidance}`
                : t("dr.no_browser_engine"),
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
      <DialogContent className="flex max-h-[85vh] flex-col sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>{t("dr.title")}</DialogTitle>
          <DialogDescription>{t("dr.desc")}</DialogDescription>
        </DialogHeader>
        <div className="min-h-0 overflow-y-auto">
          <dl className="grid grid-cols-[max-content_minmax(0,1fr)] items-start gap-x-5 gap-y-2.5 text-sm">
            {rows
              .filter((row): row is Row => row !== null)
              .map((row) => (
                <div key={row.label} className="contents">
                  <dt className="flex items-center gap-2 whitespace-nowrap text-muted-foreground">
                    {row.status === "loading" ? (
                      <Loader2Icon className="size-4 shrink-0 animate-spin text-text-tertiary" />
                    ) : row.status === "ok" ? (
                      <CheckCircle2Icon className="size-4 shrink-0 text-success" />
                    ) : (
                      <CircleAlertIcon className="size-4 shrink-0 text-warn" />
                    )}
                    <span>{row.label}</span>
                  </dt>
                  <dd className="min-w-0 break-words whitespace-pre-wrap text-foreground">
                    {row.text}
                  </dd>
                </div>
              ))}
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
