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
import { ApprovalRequests, ConfirmAction, Copy, Devices } from "./remote-controls";
import { LoginCode, RemoteEntry } from "./remote-entry";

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

function DashboardHint({ step }: { step: "create_tunnel" | "route" }) {
  const t = useT();
  return (
    <p className="text-muted-foreground">
      <a
        className="text-brand"
        href="https://dash.cloudflare.com/?to=/:account/tunnels"
        target="_blank"
        rel="noreferrer"
      >
        {t("remote.dashboard")}
      </a>{" "}
      {t(`remote.${step}`)}
    </p>
  );
}

function RouteForm({ status, onReplace }: { status: RemoteStatus; onReplace?: () => void }) {
  const { id, phase } = status;
  const route = id === null ? status.profile : status.route;
  const t = useT();
  const { pending, act } = useRemote();
  const [autoStart, setAutoStart] = useState(route?.auto_start ?? false);
  const verifying = phase === "verifying";
  return (
    <form
      className="flex min-w-0 flex-col gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        if (verifying) return;
        const domain = String(new FormData(event.currentTarget).get("domain")).trim();
        const settings = { domain, auto_start: autoStart };
        if (id === null) void act({ action: "start_standard", ...settings });
        else void act({ action: "verify_standard", id, ...settings });
      }}
    >
      {id !== null && <DashboardHint step="route" />}
      <Address value={status.origin_url} label={t("remote.copy_origin")} />
      <label htmlFor="remote-domain" className="flex min-w-0 flex-col gap-1.5">
        {t("remote.domain")}
        <Input
          id="remote-domain"
          name="domain"
          autoCapitalize="none"
          autoComplete="off"
          placeholder="moc.example.com"
          defaultValue={route?.domain}
          disabled={verifying}
          required
        />
      </label>
      <label htmlFor="remote-save" className="flex items-start gap-2">
        <Checkbox
          id="remote-save"
          className="mt-0.5"
          checked={autoStart}
          onCheckedChange={(value) => setAutoStart(value === true)}
          disabled={verifying}
        />
        {t("remote.auto_start")}
      </label>
      <div className="flex flex-wrap items-center justify-end gap-2">
        {onReplace && (
          <Button type="button" variant="ghost" disabled={!!pending} onClick={onReplace}>
            {t("remote.change_tunnel")}
          </Button>
        )}
        <Button type="submit" disabled={!!pending || verifying}>
          {t(id === null ? "remote.start" : "remote.verify")}
        </Button>
      </div>
    </form>
  );
}

function ConnectForm({ onBack }: { onBack?: () => void }) {
  const t = useT();
  const { pending, act } = useRemote();
  return (
    <form
      className="flex min-w-0 flex-col gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        const token = String(new FormData(event.currentTarget).get("tunnelToken")).trim();
        void act({ action: "start_standard", token });
      }}
    >
      <DashboardHint step="create_tunnel" />
      <label htmlFor="remote-token" className="flex flex-col gap-1.5">
        Tunnel Token
        <Input id="remote-token" name="tunnelToken" type="password" required autoComplete="off" />
      </label>
      <div className="flex flex-wrap items-center justify-end gap-2">
        {onBack && (
          <Button type="button" variant="ghost" disabled={!!pending} onClick={onBack}>
            {t("remote.use_saved")}
          </Button>
        )}
        <Button type="submit" disabled={!!pending}>
          {t("remote.connect")}
        </Button>
      </div>
    </form>
  );
}

function Setup({ status }: { status: RemoteStatus }) {
  const { profile } = status;
  const t = useT();
  const { pending, act } = useRemote();
  const [mode, setMode] = useState<"quick" | "standard">(
    profile || status.error === "token" ? "standard" : "quick",
  );
  const [replace, setReplace] = useState(status.error === "token");
  return (
    <div className="flex min-w-0 flex-col gap-3 text-ui">
      <SegmentedControl
        value={mode}
        onChange={setMode}
        ariaLabel={t("remote.mode")}
        options={[
          { value: "quick", label: "Quick" },
          { value: "standard", label: "Standard" },
        ]}
      />
      {mode === "quick" && (
        <>
          <p className="text-muted-foreground">{t("remote.quick")}</p>
          <Button
            className="self-end"
            disabled={!!pending}
            onClick={() => act({ action: "start_quick" })}
          >
            {t("remote.start")}
          </Button>
        </>
      )}
      {mode === "standard" &&
        (profile && !replace ? (
          <RouteForm status={status} onReplace={() => setReplace(true)} />
        ) : (
          <ConnectForm onBack={profile ? () => setReplace(false) : undefined} />
        ))}
    </div>
  );
}

function TunnelLogin({ status, id }: { status: RemoteStatus; id: number }) {
  const t = useT();
  const { pending, pairing, act } = useRemote();
  const current = pairing && pairing.id === status.ticket ? pairing : null;
  const generate = () => act({ action: "pair", id });
  if (status.standard) {
    return current ? (
      <LoginCode mode="Standard" link={current.link} />
    ) : (
      <Button size="sm" disabled={!!pending} onClick={generate}>
        {t(pending ? "common.loading" : "remote.retry")}
      </Button>
    );
  }
  return (
    <LoginCode mode="Quick" link={current?.link ?? null}>
      {status.ticket ? (
        <ConfirmAction
          label={t("remote.generate")}
          description={t("remote.replace_pair")}
          variant="ghost"
          disabled={!!pending}
          onConfirm={generate}
        />
      ) : (
        <Button size="sm" disabled={!!pending} onClick={generate}>
          {t("remote.generate")}
        </Button>
      )}
    </LoginCode>
  );
}

function TunnelSettings({ status }: { status: RemoteStatus }) {
  const t = useT();
  const { pending, act } = useRemote();
  return (
    <>
      {status.standard && status.profile && (
        <p className="text-muted-foreground">
          Standard · {t(status.profile.auto_start ? "remote.auto_on" : "remote.auto_off")}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        {(status.standard || status.devices.length > 0) && (
          <ConfirmAction
            label={t(status.standard ? "remote.reset_link" : "remote.revoke_all")}
            description={t(status.standard ? "remote.reset_help" : "remote.revoke_all_help")}
            disabled={!!pending}
            onConfirm={() => act({ action: "revoke", device: null })}
          />
        )}
        {status.id === null && status.profile && (
          <ConfirmAction
            label={t("remote.forget")}
            description={t("remote.forget_help")}
            disabled={!!pending}
            onConfirm={() => act({ action: "forget" })}
          />
        )}
      </div>
    </>
  );
}

function TunnelSetup({ status }: { status: RemoteStatus }) {
  const t = useT();
  if (status.installed === null) {
    return (
      <p role="status" className="text-muted-foreground">
        {t("remote.connecting")}
      </p>
    );
  }
  if (!status.installed) return <Install platform={status.platform} />;
  return <Setup key={JSON.stringify(status.profile)} status={status} />;
}

function Tunnel({ status }: { status: RemoteStatus }) {
  const t = useT();
  const { pending, act, failure } = useRemote();
  const { id, standard, phase } = status;
  const mode = standard ? "Standard" : "Quick";
  const error = failure ?? status.error;
  const ready = phase === "running" && id !== null;
  const hasSettings = standard
    ? ready
    : status.devices.length > 0 || (id === null && !!status.profile);
  const state = phase === "running" ? t("remote.active") : t(`remote.${phase}`);
  return (
    <RemoteEntry
      name="Cloudflare"
      state={id === null ? state : `${mode} · ${state}`}
      action={
        id !== null && (
          <ConfirmAction
            key={id}
            label={t("remote.stop")}
            title={t("remote.stop_title", { mode })}
            description={t(standard ? "remote.stop_standard" : "remote.stop_quick")}
            disabled={!!pending || phase === "stopping"}
            onConfirm={() => act({ action: "stop", id })}
          />
        )
      }
      settings={hasSettings && <TunnelSettings key={id} status={status} />}
      address={ready ? status.url : null}
      login={ready && <TunnelLogin status={status} id={id} />}
    >
      {id === null && <TunnelSetup status={status} />}
      {(phase === "awaiting_route" || phase === "verifying") && (
        <RouteForm key={`${id}:${JSON.stringify(status.route)}`} status={status} />
      )}
      {error && (
        <Alert variant="destructive">
          <AlertDescription>{t(`remote.error.${error}`)}</AlertDescription>
        </Alert>
      )}
    </RemoteEntry>
  );
}

export default function RemoteDialog() {
  const t = useT();
  const { status, open, connected, setOpen } = useRemote();
  const hasAddress =
    status &&
    ((status.direct.enabled && status.direct.confirmed && status.direct.address) ||
      (status.phase === "running" && status.url));
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent className="max-h-[90dvh] grid-cols-1 overflow-y-auto max-sm:p-4">
        <DialogHeader className="min-w-0 gap-1 pr-6 text-left">
          <DialogTitle>{t("remote.title")}</DialogTitle>
          <DialogDescription>{t("remote.warning")}</DialogDescription>
        </DialogHeader>
        {!connected || !status ? (
          <p role="status" className="text-ui text-muted-foreground">
            {t("remote.connecting")}
          </p>
        ) : (
          <>
            <ApprovalRequests status={status} />
            {hasAddress && !status.direct.pending.length && !status.pending.length && (
              <p className="text-ui">{t("remote.approval_hint")}</p>
            )}
            <DirectPanel status={status.direct} port={new URL(status.origin_url).port || "80"} />
            <Separator />
            <Tunnel status={status} />
            <Separator />
            <Devices status={status} />
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
