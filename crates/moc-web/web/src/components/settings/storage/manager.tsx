import { RefreshCwIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useDelayedFlag } from "@/components/common/motion";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { useT } from "@/lib/i18n";
import { getPath } from "@/lib/settings-doc";
import type { SettingsDocument } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { FieldList, SettingRow } from "../field";
import { Card } from "../sections";
import { useSettings } from "../settings-store";
import { StorageList } from "./list";
import { scanStorage, useStorage } from "./storage-store";

export function StorageManager({ doc }: { doc: SettingsDocument }) {
  const t = useT();
  const saving = useSettings((s) => s.saving > 0);
  const status = useConnection((s) => s.status);
  const [open, setOpen] = useState(false);
  const [policy, setPolicy] = useState(false);
  const { report, scanning, updating, error } = useStorage();
  const busy = scanning || updating;
  const showProgress = useDelayedFlag(busy);
  const fields = doc.fields.filter((f) => f.path[0] === "session" && f.path[1] === "retention");
  const retention = JSON.stringify(getPath(doc.effective, ["session", "retention"]) ?? null);

  useEffect(() => {
    if (open && !policy && !saving && status !== "connecting") void scanStorage(retention);
  }, [open, policy, saving, status, retention]);

  return (
    <Card>
      <SettingRow label={t("storage.title")} description={t("storage.desc")} compactControl>
        <Dialog
          open={open}
          onOpenChange={(value) => {
            setOpen(value);
            if (value) setPolicy(false);
          }}
        >
          <DialogTrigger asChild>
            <Button size="xs" variant="secondary">
              {t("storage.open")}
            </Button>
          </DialogTrigger>
          <DialogContent className="flex max-h-[92dvh] flex-col overflow-y-auto p-4 text-ui tabular-nums sm:max-w-3xl sm:p-6">
            <div className="flex flex-wrap items-center gap-2 pr-8">
              <DialogTitle className="mr-auto">{t("storage.title")}</DialogTitle>
              {policy ? (
                <Button
                  variant="secondary"
                  size="xs"
                  disabled={saving}
                  onClick={() => setPolicy(false)}
                >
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
                    onClick={() => void scanStorage(retention, true)}
                  >
                    <RefreshCwIcon
                      className={showProgress ? "motion-safe:animate-spin" : undefined}
                    />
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
                {scanning && !report && (
                  <p role="status" className="py-12 text-center text-muted-foreground">
                    {t("storage.scanning")}
                  </p>
                )}
                {error && (
                  <p role="alert" className="break-words text-destructive">
                    {error}
                  </p>
                )}
                {report && <StorageList report={report} scanning={scanning} updating={updating} />}
              </>
            )}
          </DialogContent>
        </Dialog>
      </SettingRow>
    </Card>
  );
}
