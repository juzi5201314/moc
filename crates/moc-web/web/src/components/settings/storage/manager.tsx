import { RefreshCwIcon } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { formatBytes } from "@/lib/format";
import { useT } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { ConfigAction, ConfigReply, SettingsDocument, StorageReport } from "@/protocol/types";
import { deleteSessions } from "@/store/lifecycle";
import { FieldList, SettingRow } from "../field";
import { Card } from "../sections";
import { useSettings } from "../settings-store";
import { Confirmation, type Operation } from "./confirm";
import { type Request, StorageList } from "./list";
import { bytes } from "./model";

function manage(action: ConfigAction) {
  return rpc.call<ConfigReply>("config/manage", action);
}

export function StorageManager({ doc }: { doc: SettingsDocument }) {
  const t = useT();
  const saving = useSettings((s) => s.saving > 0);
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [report, setReport] = useState<StorageReport>();
  const [error, setError] = useState("");
  const [policy, setPolicy] = useState(false);
  const [confirmation, setConfirmation] = useState<Exclude<Request, { type: "protect" }>>();
  const fields = doc.fields.filter((f) => f.path[0] === "session" && f.path[1] === "retention");

  async function apply(op: Operation) {
    switch (op.type) {
      case "protect": {
        const reply = await manage({
          action: "protect_storage",
          session_id: op.item.id,
          protected: !op.item.protected,
        });
        if (reply.kind !== "updated") throw new Error(t("ss.maint_bad_reply"));
        break;
      }
      case "delete": {
        const ids = op.items.map((item) => item.id);
        let failed = 0;
        for (let i = 0; i < ids.length; i += 6)
          failed += await deleteSessions(ids.slice(i, i + 6), "keep");
        if (failed) toast.error(t("storage.not_deleted", { ok: ids.length - failed, failed }));
        else toast.success(t("storage.deleted", { n: ids.length }));
        break;
      }
      case "clean": {
        const reply = await manage({
          action: "clean_storage",
          tokens: op.groups.map((g) => g.token),
        });
        if (reply.kind !== "maintenance" || !reply.data.applied)
          throw new Error(t("ss.maint_bad_reply"));
        const actual = formatBytes(reply.data.bytes);
        if (reply.data.bytes !== bytes(op.groups))
          toast.warning(t("storage.partial", { bytes: actual }));
        else toast.success(t("ss.maint_done", { n: reply.data.removed.length, bytes: actual }));
        break;
      }
    }
  }
  async function scan(op?: Operation) {
    setBusy(true);
    setReport(undefined);
    setError("");
    setConfirmation(undefined);
    setPolicy(false);
    try {
      if (op) await apply(op);
      const reply = await manage({ action: "session_storage" });
      if (reply.kind !== "maintenance" || !reply.data.storage)
        throw new Error(t("ss.maint_bad_reply"));
      setReport(reply.data.storage);
    } catch (e) {
      setError(t("storage.failed", { error: e instanceof Error ? e.message : String(e) }));
    } finally {
      setBusy(false);
    }
  }
  function request(action: Request) {
    if (action.type === "protect") void scan(action);
    else setConfirmation(action);
  }
  return (
    <Card>
      <SettingRow label={t("storage.title")} description={t("storage.desc")} compactControl>
        <Dialog
          open={open}
          onOpenChange={(value) => {
            setOpen(value);
            if (value && !busy) void scan();
          }}
        >
          <DialogTrigger asChild>
            <Button size="xs" variant="secondary">
              {t("storage.open")}
            </Button>
          </DialogTrigger>
          <DialogContent className="max-h-[92dvh] grid-cols-[minmax(0,1fr)] overflow-y-auto p-4 text-ui tabular-nums sm:max-w-3xl sm:p-6">
            <div className="flex flex-wrap items-center gap-2 pr-8">
              <DialogTitle className="mr-auto">{t("storage.title")}</DialogTitle>
              {policy ? (
                <Button variant="secondary" size="xs" disabled={saving} onClick={() => void scan()}>
                  {t("storage.back")}
                </Button>
              ) : (
                <>
                  {fields.length > 0 && (
                    <Button
                      size="xs"
                      variant="secondary"
                      disabled={busy}
                      onClick={() => setPolicy(true)}
                    >
                      {t("storage.policy")}
                    </Button>
                  )}
                  <Button
                    size="icon-xs"
                    variant="ghost"
                    disabled={busy}
                    aria-label={t("storage.refresh")}
                    title={t("storage.refresh")}
                    onClick={() => void scan()}
                  >
                    <RefreshCwIcon />
                  </Button>
                </>
              )}
            </div>
            <DialogDescription className={policy ? undefined : "sr-only"}>
              {t(policy ? "storage.retention_hint" : "storage.desc")}
            </DialogDescription>
            {policy ? (
              <FieldList fields={fields} doc={doc} includeAdvanced />
            ) : (
              <>
                {busy && (
                  <p role="status" className="py-12 text-center text-muted-foreground">
                    {t("storage.scanning")}
                  </p>
                )}
                {error && (
                  <p role="alert" className="break-words text-destructive">
                    {error}
                  </p>
                )}
                {report && <StorageList report={report} request={request} />}
                {report && confirmation && (
                  <Confirmation
                    request={confirmation}
                    report={report}
                    cancel={() => setConfirmation(undefined)}
                    apply={(op) => void scan(op)}
                  />
                )}
              </>
            )}
          </DialogContent>
        </Dialog>
      </SettingRow>
    </Card>
  );
}
