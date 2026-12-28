import { QRCodeSVG } from "qrcode.react";
import { useState } from "react";
import { toast } from "sonner";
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
import { useT } from "@/lib/i18n";
import { type RemoteStatus, useRemote } from "@/store/remote";

function Copy({ value, label }: { value: string; label?: string }) {
  const t = useT();
  async function copy() {
    try {
      await navigator.clipboard.writeText(value);
      toast.success(t("common.copied"));
    } catch {
      toast.error(t("remote.copy_failed"));
    }
  }
  return (
    <Button type="button" variant="secondary" size="sm" onClick={copy}>
      {label ?? t("common.copy")}
    </Button>
  );
}

function Address({ value }: { value: string }) {
  return (
    <div className="flex min-w-0 items-center justify-between gap-2">
      <code className="min-w-0 select-all text-mono break-all">{value}</code>
      <Copy value={value} />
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

function Setup({ profile }: { profile: RemoteStatus["profile"] }) {
  const t = useT();
  const { pending, act } = useRemote();
  const [mode, setMode] = useState<"quick" | "standard">(profile ? "standard" : "quick");
  const [port, setPort] = useState(String(profile?.port ?? 7433));
  const [domain, setDomain] = useState(profile?.domain ?? "");
  const [remember, setRemember] = useState(profile?.saved ?? false);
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
          port: Number(port),
          token: token || undefined,
          remember,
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
          <div className="flex flex-wrap items-end gap-3">
            <label
              htmlFor="remote-domain"
              className="flex min-w-0 flex-1 basis-40 flex-col gap-1.5"
            >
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
            <label htmlFor="remote-port" className="flex w-24 flex-col gap-1.5">
              {t("remote.port")}
              <Input
                id="remote-port"
                type="number"
                min={1}
                max={65535}
                required
                value={port}
                onChange={(e) => setPort(e.target.value)}
              />
            </label>
          </div>
          <Address value={`http://127.0.0.1:${port}`} />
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
              checked={remember}
              onCheckedChange={(value) => setRemember(value === true)}
            />
            {t("remote.remember_token")}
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
  const { pending, pairing, act, rememberDevice } = useRemote();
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
          <Address value={status.url} />
          <div className="flex min-w-0 flex-wrap items-center gap-4">
            {current && (
              <QRCodeSVG
                value={current.link}
                size={164}
                marginSize={4}
                title={t("remote.qr")}
                className="mx-auto h-auto max-w-full rounded-lg"
              />
            )}
            <div className="flex min-w-0 flex-1 basis-52 flex-col gap-3">
              <p className="text-muted-foreground">
                {t(current ? "remote.pair_help" : "remote.new_device")}
              </p>
              {status.standard && (
                <label htmlFor="remote-trust" className="flex items-start gap-2">
                  <Checkbox
                    id="remote-trust"
                    className="mt-0.5"
                    checked={rememberDevice}
                    disabled={!!pending}
                    onCheckedChange={(value) =>
                      act({ action: "pair", id, remember: value === true })
                    }
                  />
                  {t("remote.remember_device")}
                </label>
              )}
              <div className="flex flex-wrap items-center gap-2">
                {current && <Copy value={current.link} label={t("remote.copy_pair")} />}
                <Button
                  variant={current ? "ghost" : "secondary"}
                  size="sm"
                  disabled={!!pending}
                  onClick={() => act({ action: "pair", id, remember: rememberDevice })}
                >
                  {t("remote.generate")}
                </Button>
              </div>
            </div>
          </div>
        </>
      )}
    </div>
  );
}

function Devices({ devices }: { devices: RemoteStatus["devices"] }) {
  const t = useT();
  const { pending, act } = useRemote();
  if (!devices.length) return null;
  return (
    <section className="flex min-w-0 flex-col gap-1 text-ui">
      <div className="flex items-center justify-between gap-2">
        <h3 className="font-medium">{t("remote.devices")}</h3>
        <Button
          size="xs"
          variant="ghost"
          disabled={!!pending}
          onClick={() => act({ action: "revoke", device: null })}
        >
          {t("remote.revoke_all")}
        </Button>
      </div>
      {devices.map((device) => (
        <div key={device.id} className="flex items-center justify-between gap-2">
          <span className="min-w-0 text-xs text-muted-foreground">
            {device.id.slice(0, 6)} · {t(device.remembered ? "remote.trusted" : "remote.temporary")}{" "}
            · {new Date(device.last_used * 1000).toLocaleString()}
          </span>
          <Button
            size="xs"
            variant="ghost"
            disabled={!!pending}
            onClick={() => act({ action: "revoke", device: device.id })}
          >
            {t("remote.revoke")}
          </Button>
        </div>
      ))}
    </section>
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
  return <Setup key={JSON.stringify(status.profile)} profile={status.profile} />;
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
        {!connected || !status || status.installed === null ? (
          <p role="status" className="text-ui text-muted-foreground">
            {t("remote.connecting")}
          </p>
        ) : (
          <>
            <Tunnel status={status} />
            {error && (
              <Alert variant="destructive">
                <AlertDescription>{t(`remote.error.${error}`)}</AlertDescription>
              </Alert>
            )}
            <Devices devices={status.devices} />
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
