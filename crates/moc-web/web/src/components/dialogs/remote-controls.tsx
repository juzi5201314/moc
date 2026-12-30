import { useState } from "react";
import { toast } from "sonner";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useT } from "@/lib/i18n";
import { formatCode } from "@/protocol/approval";
import { type Approval, type Device, decideApproval, useRemote } from "@/store/remote";

export function Copy({ value, label }: { value: string; label?: string }) {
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

export function ApprovalRequests({
  requests,
  direct = false,
}: {
  requests: Approval[];
  direct?: boolean;
}) {
  const t = useT();
  const busy = useRemote((state) => !!(direct ? state.directPending : state.pending));
  return requests.map(({ id, name, origin, code }) => (
    <Alert key={id}>
      <AlertDescription>
        <span className="break-all">
          {name} · {origin}
        </span>
        <strong className="font-mono text-heading tabular-nums">{formatCode(code)}</strong>
        <span>{t("approval.verify")}</span>
        <div className="flex flex-wrap gap-2">
          <Button size="sm" disabled={busy} onClick={() => decideApproval(direct, id, true)}>
            {t("approval.allow")}
          </Button>
          <Button
            size="sm"
            variant="secondary"
            disabled={busy}
            onClick={() => decideApproval(direct, id, false)}
          >
            {t("approval.deny")}
          </Button>
        </div>
      </AlertDescription>
    </Alert>
  ));
}

function DeviceRow({ device, direct }: { device: Device; direct: boolean }) {
  const t = useT();
  const [editing, setEditing] = useState(false);
  const busy = useRemote((state) => !!(direct ? state.directPending : state.pending));
  const { act, directAct } = useRemote.getState();
  const name = device.name || device.id.slice(0, 6);
  const mode = direct ? "Direct" : device.remembered ? "Standard" : "Quick";
  if (editing) {
    return (
      <form
        className="flex flex-wrap items-center gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          const value = String(new FormData(event.currentTarget).get("name")).trim();
          if (!value) return;
          const update = { device: device.id, name: value };
          if (direct) void directAct({ action: "direct_rename", ...update });
          else void act({ action: "rename", ...update });
          setEditing(false);
        }}
      >
        <Input
          name="name"
          className="min-w-0 flex-1"
          aria-label={t("direct.name")}
          defaultValue={name}
          maxLength={64}
          required
        />
        <Button size="xs" disabled={busy} type="submit">
          {t("common.save")}
        </Button>
        <Button size="xs" type="button" variant="ghost" onClick={() => setEditing(false)}>
          {t("common.cancel")}
        </Button>
      </form>
    );
  }
  return (
    <div className="flex flex-wrap items-center justify-between gap-2">
      <div className="flex min-w-0 flex-1 basis-40 flex-col gap-0.5">
        <span className="truncate" title={name}>
          {name}
        </span>
        <span className="text-xs text-muted-foreground">
          {mode} · {new Date(device.last_used * 1000).toLocaleString()}
        </span>
      </div>
      <div className="flex gap-1">
        <Button size="xs" variant="ghost" disabled={busy} onClick={() => setEditing(true)}>
          {t("hd.rename")}
        </Button>
        <Button
          size="xs"
          variant="ghost"
          disabled={busy}
          onClick={() =>
            direct
              ? directAct({ action: "direct_revoke", device: device.id })
              : act({ action: "revoke", device: device.id })
          }
        >
          {t("remote.revoke")}
        </Button>
      </div>
    </div>
  );
}

export function Devices({
  devices,
  direct = false,
  reset = false,
}: {
  devices: Device[];
  direct?: boolean;
  reset?: boolean;
}) {
  const t = useT();
  const pending = useRemote((state) => state.pending);
  if (!devices.length) return null;
  return (
    <section className="flex min-w-0 flex-col gap-2 text-ui">
      <div className="flex items-center justify-between gap-2">
        <h3 className="font-medium">{t("remote.devices")}</h3>
        {reset && (
          <Button
            size="xs"
            variant="ghost"
            disabled={!!pending}
            onClick={() => useRemote.getState().act({ action: "revoke", device: null })}
          >
            {t("remote.revoke_all")}
          </Button>
        )}
      </div>
      {devices.map((device) => (
        <DeviceRow key={device.id} device={device} direct={direct} />
      ))}
    </section>
  );
}
