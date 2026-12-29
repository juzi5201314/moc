import { QRCodeSVG } from "qrcode.react";
import { useState } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { useT } from "@/lib/i18n";
import { type DirectStatus, useRemote } from "@/store/remote";
import { Copy, Devices } from "./remote-controls";

function DirectAddress({ status, port }: { status: DirectStatus; port: string }) {
  const t = useT();
  const [address, setAddress] = useState(status.address ?? "");
  const secure = address.trim().startsWith("https://");
  const pending = useRemote((state) => state.directPending);
  return (
    <form
      className="flex min-w-0 flex-col gap-2"
      onSubmit={(event) => {
        event.preventDefault();
        const proxy = String(new FormData(event.currentTarget).get("proxy") ?? "").trim();
        void useRemote.getState().directAct({
          action: "direct_address",
          address: address.trim() || null,
          proxy: proxy || null,
        });
      }}
    >
      <label className="flex min-w-0 flex-col gap-1.5" htmlFor="direct-address">
        {t("direct.address")}
        <Input
          id="direct-address"
          value={address}
          onChange={(event) => setAddress(event.target.value)}
          placeholder={`http://192.168.1.10:${port}`}
          type="url"
          autoCapitalize="none"
          autoComplete="off"
        />
      </label>
      {secure && (
        <label className="flex min-w-0 flex-col gap-1.5" htmlFor="direct-proxy">
          {t("direct.proxy")}
          <Input
            id="direct-proxy"
            name="proxy"
            defaultValue={status.proxy ?? ""}
            placeholder="127.0.0.1"
            autoComplete="off"
          />
        </label>
      )}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="min-w-0 flex-1 basis-44 text-xs text-muted-foreground">
          {t(secure ? "direct.proxy_help" : "direct.address_help")}
        </span>
        <Button type="submit" size="sm" disabled={!!pending}>
          {t("common.save")}
        </Button>
      </div>
    </form>
  );
}

function DirectLink({ status }: { status: DirectStatus }) {
  const t = useT();
  const { credentials, directPending, directAct } = useRemote();
  const current = credentials?.id === status.ticket ? credentials : null;
  const link = status.confirmed && current?.link;
  const address = status.address;
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-3">
      {link && (
        <QRCodeSVG
          value={link}
          size={164}
          marginSize={4}
          title={t("remote.private_qr")}
          className="mx-auto h-auto max-w-full rounded-lg"
        />
      )}
      <div className="flex min-w-0 flex-1 basis-52 flex-col gap-2">
        {address && <code className="select-all text-mono break-all">{address}</code>}
        {address && !status.confirmed ? (
          <>
            <p className="text-warn">
              {t(status.manual ? "direct.check_manual" : "direct.check_port")}
            </p>
            <Button
              size="sm"
              disabled={!!directPending}
              onClick={() => directAct({ action: "direct_confirm", address })}
            >
              {t("direct.confirm")}
            </Button>
          </>
        ) : (
          <p className="text-muted-foreground">{t(link ? "direct.link_help" : "direct.first")}</p>
        )}
        <div className="flex flex-wrap gap-1.5">
          {link && <Copy value={link} label={t("remote.copy_login")} />}
          {current && <Copy value={current.token} label={t("direct.copy_token")} />}
          {!current && !directPending && (
            <Button size="sm" onClick={() => directAct({ action: "direct_link" })}>
              {t("remote.retry")}
            </Button>
          )}
        </div>
      </div>
    </div>
  );
}

export function DirectPanel({ status, port }: { status: DirectStatus; port: string }) {
  const t = useT();
  const { directPending, directFailure, directAct } = useRemote();
  const { enabled, lan, listening_lan, pending } = status;
  const error = status.error ?? directFailure;
  return (
    <section className="flex min-w-0 flex-col gap-3 text-ui" aria-label="Direct">
      <label htmlFor="direct-enable" className="flex items-center justify-between gap-2">
        <span className="font-medium">Direct</span>
        <Switch
          id="direct-enable"
          checked={enabled}
          disabled={!!directPending || !!status.error}
          onCheckedChange={(value) => directAct({ action: "direct_enable", enabled: value })}
        />
      </label>
      {error && (
        <Alert variant="destructive">
          <AlertDescription>
            {t(
              error === "locked"
                ? "direct.locked"
                : error === "invalid"
                  ? "direct.invalid"
                  : `remote.error.${error}`,
            )}
          </AlertDescription>
        </Alert>
      )}
      {pending.map(({ id, name, origin, code }) => (
        <Alert key={id}>
          <AlertDescription>
            <span className="break-all">
              {name} · {origin}
            </span>
            <strong className="font-mono text-heading tabular-nums">
              {code.slice(0, 3)} {code.slice(3)}
            </strong>
            <span>{t("direct.verify")}</span>
            <div className="flex flex-wrap gap-2">
              <Button
                size="sm"
                disabled={!!directPending}
                onClick={() => directAct({ action: "direct_decide", id, allow: true })}
              >
                {t("direct.allow")}
              </Button>
              <Button
                size="sm"
                variant="secondary"
                disabled={!!directPending}
                onClick={() => directAct({ action: "direct_decide", id, allow: false })}
              >
                {t("direct.deny")}
              </Button>
            </div>
          </AlertDescription>
        </Alert>
      ))}
      {!enabled && <p className="text-muted-foreground">{t("direct.intro")}</p>}
      {enabled && (
        <>
          <DirectLink status={status} />
          <details className="min-w-0">
            <summary className="cursor-pointer text-muted-foreground">
              {t("direct.settings")}
            </summary>
            <div className="mt-3 flex min-w-0 flex-col gap-3">
              <DirectAddress
                key={`${status.address}-${status.proxy}`}
                status={status}
                port={port}
              />
              <label className="flex items-center justify-between gap-2" htmlFor="direct-lan">
                {t("direct.lan")}
                <Switch
                  id="direct-lan"
                  checked={lan}
                  disabled={!!directPending}
                  onCheckedChange={(value) => directAct({ action: "direct_lan", lan: value })}
                />
              </label>
              <p className="text-xs text-muted-foreground">{t("direct.http")}</p>
              <Button
                size="sm"
                variant="destructive"
                disabled={!!directPending}
                onClick={() => directAct({ action: "direct_revoke", device: null })}
              >
                {t("direct.reset")}
              </Button>
            </div>
          </details>
        </>
      )}
      {(enabled || listening_lan) && (
        <div className="flex flex-wrap items-center justify-between gap-1 text-xs text-muted-foreground">
          <span>
            {t("direct.listening")}{" "}
            <code>
              {listening_lan ? "0.0.0.0" : "127.0.0.1"}:{port}
            </code>
          </span>
          {listening_lan !== (enabled && lan) && (
            <span className="text-warn">
              {t(listening_lan ? "direct.restart_local" : "direct.restart_lan")}
            </span>
          )}
        </div>
      )}
      <Devices direct devices={status.devices} />
    </section>
  );
}
