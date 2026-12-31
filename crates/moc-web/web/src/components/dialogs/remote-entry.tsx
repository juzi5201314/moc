import { ChevronUpIcon, EllipsisIcon, QrCodeIcon } from "lucide-react";
import { QRCodeSVG } from "qrcode.react";
import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { useRemote } from "@/store/remote";
import { Copy } from "./remote-controls";

export function RemoteEntry({
  name,
  state,
  action,
  settings,
  address,
  login,
  children,
}: {
  name: "Direct" | "Cloudflare";
  state: string;
  action?: ReactNode;
  settings?: ReactNode;
  address?: string | null;
  login?: ReactNode;
  children?: ReactNode;
}) {
  const t = useT();
  const panel = useRemote((s) => s.panel);
  const toggle = useRemote((s) => s.togglePanel);
  const view = panel?.entry === name ? panel.view : null;
  const more = t("remote.settings", { name });
  const scan = t(view === "scan" ? "remote.hide_qr" : "remote.scan");
  const ScanIcon = view === "scan" ? ChevronUpIcon : QrCodeIcon;
  return (
    <section className="flex min-w-0 flex-col gap-2 text-ui" aria-label={name}>
      <div className="flex min-h-8 items-center justify-between gap-2">
        <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
          <h2 className="text-sm font-medium">{name}</h2>
          <span role="status" className="text-xs text-muted-foreground">
            {state}
          </span>
        </div>
        <div className="flex items-center gap-1">
          {settings && (
            <Button
              type="button"
              variant={view === "settings" ? "secondary" : "ghost"}
              size="icon-sm"
              aria-label={more}
              title={more}
              aria-expanded={view === "settings"}
              onClick={() => toggle(name, "settings")}
            >
              <EllipsisIcon />
            </Button>
          )}
          {action && <div className="flex min-w-13 justify-center">{action}</div>}
        </div>
      </div>
      {address && (
        <div className="@container/address flex items-stretch gap-2">
          <div className="flex min-w-0 flex-1 items-center justify-between gap-1 rounded-lg bg-accent/70 p-0.5 pl-3">
            <code className="min-w-0 select-all text-mono break-all">{address}</code>
            <Copy address value={address} label={t("remote.copy_address")} />
          </div>
          <Button
            type="button"
            variant="secondary"
            title={scan}
            aria-expanded={view === "scan"}
            onClick={() => toggle(name, "scan")}
          >
            <ScanIcon className="@min-[23rem]/address:hidden" />
            <span className="@max-[23rem]/address:sr-only">{scan}</span>
          </Button>
        </div>
      )}
      {children}
      {view === "settings" && settings && (
        <div className="flex min-w-0 flex-col gap-3 rounded-xl bg-code p-3">{settings}</div>
      )}
      {view === "scan" && address && (
        <div className="flex min-w-0 flex-wrap items-center gap-3 rounded-xl bg-code p-3">
          {login}
        </div>
      )}
    </section>
  );
}

export function LoginCode({
  mode,
  link,
  children,
}: {
  mode: "Direct" | "Quick" | "Standard";
  link: string | null;
  children?: ReactNode;
}) {
  const t = useT();
  const quick = mode === "Quick";
  return (
    <>
      {link && (
        <QRCodeSVG
          value={link}
          size={148}
          marginSize={4}
          title={t(quick ? "remote.qr" : "remote.private_qr")}
          className="mx-auto h-auto max-w-full rounded-lg"
        />
      )}
      <div className="flex min-w-0 flex-1 basis-52 flex-col gap-2">
        <h3 className="font-medium">
          {mode} · {t("remote.scan")}
        </h3>
        <p className="text-xs text-muted-foreground">
          {link ? t(quick ? "remote.pair_help" : "remote.private_help") : t("remote.new_device")}
        </p>
        <div className="flex flex-wrap items-center gap-1.5">
          {link && (
            <Copy value={link} label={t(quick ? "remote.copy_pair" : "remote.copy_login")} />
          )}
          {children}
        </div>
      </div>
    </>
  );
}
