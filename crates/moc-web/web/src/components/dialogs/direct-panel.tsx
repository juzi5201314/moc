import { useState } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { useT } from "@/lib/i18n";
import { type DirectStatus, useRemote } from "@/store/remote";
import { ConfirmAction, Copy } from "./remote-controls";
import { LoginCode, RemoteEntry } from "./remote-entry";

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

function DirectSettings({ status, port }: { status: DirectStatus; port: string }) {
  const t = useT();
  const busy = useRemote((state) => !!state.directPending);
  const directAct = useRemote((state) => state.directAct);
  return (
    <>
      <h3 className="font-medium">{t("direct.settings")}</h3>
      <DirectAddress key={`${status.address}-${status.proxy}`} status={status} port={port} />
      <label className="flex items-center justify-between gap-2" htmlFor="direct-lan">
        {t("direct.lan")}
        <Switch
          id="direct-lan"
          checked={status.lan}
          disabled={busy}
          onCheckedChange={(lan) => directAct({ action: "direct_lan", lan })}
        />
      </label>
      <p className="text-xs text-muted-foreground">{t("direct.http")}</p>
      <div>
        <ConfirmAction
          label={t("direct.reset")}
          description={t("direct.reset_help")}
          disabled={busy}
          onConfirm={() => directAct({ action: "direct_revoke", device: null })}
        />
      </div>
    </>
  );
}

export function DirectPanel({ status, port }: { status: DirectStatus; port: string }) {
  const t = useT();
  const { credentials, directPending, directFailure, directAct, panel } = useRemote();
  const { enabled, lan, listening_lan, address, confirmed } = status;
  const error = status.error ?? directFailure;
  const current = credentials?.id === status.ticket ? credentials : null;
  const ready = enabled && confirmed ? address : null;
  const restart = listening_lan !== (enabled && lan);
  const showNetwork = panel?.entry === "Direct" && panel.view === "settings";
  const token = current ? (
    <Copy value={current.token} label={t("direct.copy_token")} />
  ) : (
    <Button
      size="sm"
      disabled={!!directPending}
      onClick={() => directAct({ action: "direct_link" })}
    >
      {t(directPending ? "common.loading" : "remote.retry")}
    </Button>
  );
  return (
    <RemoteEntry
      name="Direct"
      state={t(enabled ? "direct.enabled" : "remote.stopped")}
      action={
        <Switch
          aria-label="Direct"
          checked={enabled}
          disabled={!!directPending || !!status.error}
          onCheckedChange={(value) => directAct({ action: "direct_enable", enabled: value })}
        />
      }
      settings={enabled && <DirectSettings status={status} port={port} />}
      address={ready}
      login={
        current?.link ? (
          <LoginCode mode="Direct" link={current.link}>
            {token}
          </LoginCode>
        ) : (
          token
        )
      }
    >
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
      {!enabled && <p className="text-muted-foreground">{t("direct.intro")}</p>}
      {enabled && !ready && (
        <>
          {address ? (
            <>
              <code className="select-all text-mono break-all">{address}</code>
              <p className="text-warn">
                {t(status.manual ? "direct.check_manual" : "direct.check_port")}
              </p>
            </>
          ) : (
            <p className="text-muted-foreground">{t("direct.first", { port })}</p>
          )}
          <div className="flex flex-wrap items-center gap-2">
            {address && (
              <Button
                size="sm"
                disabled={!!directPending}
                onClick={() => directAct({ action: "direct_confirm", address })}
              >
                {t("direct.confirm")}
              </Button>
            )}
            {token}
          </div>
        </>
      )}
      {(restart || showNetwork || (enabled && !ready)) && (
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
    </RemoteEntry>
  );
}
