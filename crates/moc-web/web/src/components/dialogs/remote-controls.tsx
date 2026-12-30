import { ChevronRightIcon, CopyIcon } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";
import { FoldPanel } from "@/components/common/motion";
import { Alert, AlertDescription } from "@/components/ui/alert";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { relativeTime } from "@/lib/format";
import { useT } from "@/lib/i18n";
import { formatCode } from "@/protocol/approval";
import { type Device, decideApproval, type RemoteStatus, useRemote } from "@/store/remote";

export function Copy({
  value,
  label,
  address = false,
}: {
  value: string;
  label?: string;
  address?: boolean;
}) {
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
    <Button type="button" variant={address ? "ghost" : "secondary"} size="sm" onClick={copy}>
      {address && <CopyIcon className="@min-[25rem]/address:hidden" />}
      <span className={address ? "@max-[25rem]/address:sr-only" : undefined}>
        {label ?? t("common.copy")}
      </span>
    </Button>
  );
}

export function ConfirmAction({
  label,
  title = label,
  description,
  disabled,
  variant = "destructive",
  size = "sm",
  onConfirm,
}: {
  label: string;
  title?: string;
  description: string;
  disabled: boolean;
  variant?: "ghost" | "destructive";
  size?: "sm" | "xs";
  onConfirm: () => void;
}) {
  const t = useT();
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button type="button" variant={variant} size={size} disabled={disabled}>
          {label}
        </Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle className="break-all">{title}</AlertDialogTitle>
          <AlertDialogDescription>{description}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t("common.cancel")}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" disabled={disabled} onClick={onConfirm}>
            {t("common.confirm")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

export function ApprovalRequests({ status }: { status: RemoteStatus }) {
  const t = useT();
  const pending = useRemote((state) => state.pending);
  const directPending = useRemote((state) => state.directPending);
  const groups = [
    { mode: "Direct", direct: true, requests: status.direct.pending, busy: !!directPending },
    {
      mode: status.standard ? "Standard" : "Quick",
      direct: false,
      requests: status.pending,
      busy: !!pending,
    },
  ];
  return groups.flatMap(({ mode, direct, requests, busy }) =>
    requests.map(({ id, name, origin, code }) => (
      <Alert key={`${mode}:${id}`}>
        <AlertDescription className="min-w-0 justify-items-stretch gap-2">
          <div className="flex flex-wrap items-center justify-between gap-x-2">
            <span className="font-medium text-warn">{t("approval.pending")}</span>
            <span className="break-all">
              {name} · {mode}
            </span>
          </div>
          <code className="text-mono break-all text-foreground">{origin}</code>
          <span className="text-xs">{t("approval.verify")}</span>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <strong className="font-mono text-heading tracking-wider text-foreground tabular-nums">
              {formatCode(code)}
            </strong>
            <div className="flex gap-1.5">
              <Button
                size="sm"
                variant="ghost"
                disabled={busy}
                onClick={() => decideApproval(direct, id, false)}
              >
                {t("approval.deny")}
              </Button>
              <Button size="sm" disabled={busy} onClick={() => decideApproval(direct, id, true)}>
                {t("approval.allow")}
              </Button>
            </div>
          </div>
        </AlertDescription>
      </Alert>
    )),
  );
}

const revokeHelp = {
  Direct: "direct.revoke_help",
  Standard: "remote.revoke_standard",
  Quick: "remote.revoke_quick",
} as const;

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
        <span
          className="text-xs text-muted-foreground"
          title={new Date(device.last_used * 1000).toLocaleString()}
        >
          {mode} · {relativeTime(device.last_used * 1000)}
        </span>
      </div>
      <div className="flex gap-1">
        <Button size="xs" variant="ghost" disabled={busy} onClick={() => setEditing(true)}>
          {t("hd.rename")}
        </Button>
        <ConfirmAction
          label={t("remote.revoke")}
          title={t("remote.revoke_title", { name, mode })}
          description={t(revokeHelp[mode])}
          variant="ghost"
          size="xs"
          disabled={busy}
          onConfirm={() =>
            direct
              ? directAct({ action: "direct_revoke", device: device.id })
              : act({ action: "revoke", device: device.id })
          }
        />
      </div>
    </div>
  );
}

export function Devices({ status }: { status: RemoteStatus }) {
  const t = useT();
  const [expanded, setExpanded] = useState(true);
  const count = status.direct.devices.length + status.devices.length;
  return (
    <section className="min-w-0 text-ui">
      <h2>
        <Button
          variant="ghost"
          className="w-full justify-between px-0 has-[>svg]:px-0"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
        >
          <span className="flex items-baseline gap-2">
            <span className="text-sm font-medium text-foreground">{t("remote.devices")}</span>
            <span className="text-xs">{count}</span>
          </span>
          <ChevronRightIcon className={expanded ? "rotate-90" : undefined} />
        </Button>
      </h2>
      <FoldPanel open={expanded} innerClassName="flex min-w-0 flex-col gap-2 pt-2">
        {!count && <p className="text-muted-foreground">{t("remote.no_devices")}</p>}
        {status.direct.devices.map((device) => (
          <DeviceRow key={device.id} device={device} direct />
        ))}
        {status.devices.map((device) => (
          <DeviceRow key={device.id} device={device} direct={false} />
        ))}
      </FoldPanel>
    </section>
  );
}
