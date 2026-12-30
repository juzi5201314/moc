import { QRCodeSVG } from "qrcode.react";
import { useState } from "react";
import { SegmentedControl } from "@/components/settings/settings-controls";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Separator } from "@/components/ui/separator";
import { useT } from "@/lib/i18n";
import { type RemoteStatus, useRemote } from "@/store/remote";
import { DirectPanel } from "./direct-panel";
import { ApprovalRequests, Copy, Devices } from "./remote-controls";

function Address({ value, label }: { value: string; label?: string }) {
  return (
    <div className="flex min-w-0 items-center justify-between gap-2">
      <code className="min-w-0 select-all text-mono break-all">{value}</code>
      <Copy value={value} label={label} />
    </div>
  );
}

function Install({ platform }: { platform: string }) {
  const t = useT();
  const { pending, act } = useRemote();
  const command =
    platform === "macos"
      ? "brew install cloudflared"
      : platform === "windows"
        ? "winget install --id Cloudflare.cloudflared"
        : null;
  return (
    <div className="flex min-w-0 flex-col gap-3 text-ui">
      <p>{t("remote.install", { platform })}</p>
      {command && <Address value={command} />}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <a
          href="https://developers.cloudflare.com/tunnel/downloads/"
          target="_blank"
          rel="noreferrer"
          className="text-brand"
        >
          {t("remote.downloads")}
        </a>
        <Button size="sm" disabled={!!pending} onClick={() => act({ action: "inspect" })}>
          {t("remote.detect")}
        </Button>
      </div>
    </div>
  );
}

function Setup({ status }: { status: RemoteStatus }) {
  const { profile } = status;
  const t = useT();
  const { pending, act } = useRemote();
  const [mode, setMode] = useState<"quick" | "standard">(profile ? "standard" : "quick");
  const [domain, setDomain] = useState(profile?.domain ?? "");
  const [autoStart, setAutoStart] = useState(profile?.auto_start ?? false);
  const standard = mode === "standard";
  return (
    <form
      className="flex min-w-0 flex-col gap-3 text-ui"
      onSubmit={(event) => {
        event.preventDefault();
        if (!standard) {
          void act({ action: "start_quick" });
          return;
        }
        const data = new FormData(event.currentTarget);
        const token = String(data.get("tunnelToken") ?? "").trim();
        void act({
          action: "start_standard",
          domain,
          token: token || undefined,
          auto_start: autoStart,
        });
      }}
    >
      <SegmentedControl
        value={mode}
        onChange={setMode}
        ariaLabel={t("remote.mode")}
        options={[
          { value: "quick", label: "Quick" },
          { value: "standard", label: "Standard" },
        ]}
      />
      {standard ? (
        <>
          <p className="text-muted-foreground">
            <a
              className="text-brand"
              href="https://dash.cloudflare.com/?to=/:account/tunnels"
              target="_blank"
              rel="noreferrer"
            >
              {t("remote.dashboard")}
            </a>{" "}
            {t("remote.route")}
          </p>
          <label htmlFor="remote-domain" className="flex min-w-0 flex-col gap-1.5">
            {t("remote.domain")}
            <Input
              id="remote-domain"
              autoCapitalize="none"
              autoComplete="off"
              placeholder="moc.example.com"
              value={domain}
              onChange={(e) => setDomain(e.target.value)}
              required
            />
          </label>
          <Address value={status.origin_url} label={t("remote.copy_origin")} />
          <label htmlFor="remote-token" className="flex flex-col gap-1.5">
            Tunnel Token
            <Input
              id="remote-token"
              name="tunnelToken"
              type="password"
              required={!profile}
              autoComplete="off"
              placeholder={profile ? t("remote.keep_token") : ""}
            />
          </label>
          <label htmlFor="remote-save" className="flex items-start gap-2">
            <Checkbox
              id="remote-save"
              className="mt-0.5"
              checked={autoStart}
              onCheckedChange={(value) => setAutoStart(value === true)}
            />
            {t("remote.auto_start")}
          </label>
        </>
      ) : (
        <p className="text-muted-foreground">{t("remote.quick")}</p>
      )}
      <div className="flex flex-wrap items-center justify-end gap-2">
        {standard && profile && <Forget />}
        <Button type="submit" disabled={!!pending}>
          {t("remote.start")}
        </Button>
      </div>
    </form>
  );
}

function Forget() {
  const t = useT();
  const { pending, act } = useRemote();
  return (
    <Button
      type="button"
      variant="ghost"
      disabled={!!pending}
      onClick={() => act({ action: "forget" })}
    >
      {t("remote.forget")}
    </Button>
  );
}

function Running({ status, id }: { status: RemoteStatus; id: number }) {
  const t = useT();
  const { pending, pairing, act } = useRemote();
  const current = pairing && pairing.id === status.ticket ? pairing : null;
  const ready = status.phase === "running";
  return (
    <div className="flex min-w-0 flex-col gap-3 text-ui">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span role="status">
          {status.standard ? "Standard" : "Quick"} · {t(`remote.${status.phase}`)}
        </span>
        <Button
          variant="destructive"
          size="sm"
          disabled={!!pending || status.phase === "stopping"}
          onClick={() => act({ action: "stop", id })}
        >
          {t("remote.stop")}
        </Button>
      </div>
      {ready && status.url && (
        <>
          <ApprovalRequests requests={status.pending} />
          {status.standard ? (
            <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
              <code className="min-w-0 select-all text-mono break-all">{status.url}</code>
              {current && <Copy value={current.link} label={t("remote.copy_login")} />}
            </div>
          ) : (
            <Address value={status.url} />
          )}
          <div className="flex min-w-0 flex-wrap items-center gap-4">
            {current && (
              <QRCodeSVG
                value={current.link}
                size={164}
                marginSize={4}
                title={t(status.standard ? "remote.private_qr" : "remote.qr")}
                className="mx-auto h-auto max-w-full rounded-lg"
              />
            )}
            <div className="flex min-w-0 flex-1 basis-52 flex-col gap-3">
              {status.standard ? (
                <>
                  <p className="text-muted-foreground">{t("remote.private_help")}</p>
                  <div className="flex flex-wrap items-center gap-2">
                    {!current && !pending && (
                      <Button size="sm" onClick={() => act({ action: "pair", id })}>
                        {t("remote.retry")}
                      </Button>
                    )}
                    <Button
                      variant="destructive"
                      size="sm"
                      disabled={!!pending}
                      onClick={() => act({ action: "revoke", device: null })}
                    >
                      {t("remote.reset_link")}
                    </Button>
                  </div>
                </>
              ) : (
                <>
                  <p className="text-muted-foreground">
                    {t(current ? "remote.pair_help" : "remote.new_device")}
                  </p>
                  <div className="flex flex-wrap items-center gap-2">
                    {current && <Copy value={current.link} label={t("remote.copy_pair")} />}
                    <Button
                      variant={current ? "ghost" : "secondary"}
                      size="sm"
                      disabled={!!pending}
                      onClick={() => act({ action: "pair", id })}
                    >
                      {t("remote.generate")}
                    </Button>
                  </div>
                </>
              )}
            </div>
          </div>
        </>
      )}
    </div>
  );
}

function Tunnel({ status }: { status: RemoteStatus }) {
  if (status.id !== null) return <Running status={status} id={status.id} />;
  if (!status.installed)
    return (
      <>
        <Install platform={status.platform} />
        {status.profile && <Forget />}
      </>
    );
  return <Setup key={JSON.stringify(status.profile)} status={status} />;
}

export default function RemoteDialog() {
  const t = useT();
  const { status, open, connected, setOpen, failure } = useRemote();
  const error = failure ?? status?.error;
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent className="max-h-[90dvh] overflow-y-auto">
        <DialogHeader className="min-w-0 pr-6">
          <DialogTitle>{t("remote.title")}</DialogTitle>
          <DialogDescription>{t("remote.warning")}</DialogDescription>
        </DialogHeader>
        {!connected || !status ? (
          <p role="status" className="text-ui text-muted-foreground">
            {t("remote.connecting")}
          </p>
        ) : (
          <>
            <DirectPanel status={status.direct} port={new URL(status.origin_url).port || "80"} />
            <Separator />
            <h2 className="text-ui font-medium">Cloudflare</h2>
            {status.installed === null ? (
              <p role="status" className="text-ui text-muted-foreground">
                {t("remote.connecting")}
              </p>
            ) : (
              <Tunnel status={status} />
            )}
            {error && (
              <Alert variant="destructive">
                <AlertDescription>{t(`remote.error.${error}`)}</AlertDescription>
              </Alert>
            )}
            <Devices devices={status.devices} reset={!status.standard} />
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
