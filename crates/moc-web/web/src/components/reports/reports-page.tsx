import { RefreshCwIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { MobileNavButton } from "@/components/layout/app-rail";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { useI18n, useT } from "@/lib/i18n";
import { fetchReportMonth, type ReportMonth } from "@/lib/web-api";
import { ReportBrowser, ReportSelect } from "./report-browser";

type LoadState = {
  months: string[];
  data?: ReportMonth;
  error?: boolean;
  loading: boolean;
};

export default function ReportsPage() {
  const t = useT();
  const locale = useI18n((state) => state.locale);
  const [request, setRequest] = useState({ month: "" });
  const [load, setLoad] = useState<LoadState>({ months: [], loading: true });

  useEffect(() => {
    const controller = new AbortController();
    void fetchReportMonth(request.month, controller.signal).then(
      (data) => {
        if (!controller.signal.aborted) setLoad({ months: data.months, data, loading: false });
      },
      () => {
        if (!controller.signal.aborted) {
          setLoad((state) => ({ ...state, loading: false, error: true }));
        }
      },
    );
    return () => controller.abort();
  }, [request]);

  const selectedMonth = request.month || load.data?.month || "";
  const monthFormat = new Intl.DateTimeFormat(locale, {
    year: "numeric",
    month: "long",
    timeZone: "UTC",
  });
  const monthOptions = load.months.map(
    (value) => [value, monthFormat.format(new Date(`${value}-01T00:00:00Z`))] as const,
  );

  function changeMonth(value: string): void {
    setLoad(({ months }) => ({ months, loading: true }));
    setRequest({ month: value });
  }

  function reload(): void {
    setLoad((state) => ({ ...state, loading: true, error: false }));
    setRequest((value) => ({ ...value }));
  }

  return (
    <div className="@container min-h-0 flex-1 overflow-y-auto bg-background">
      <div className="mx-auto max-w-6xl space-y-5 px-4 py-6 @min-[640px]:px-8 @min-[640px]:py-8">
        <header className="flex flex-wrap items-end justify-between gap-x-4 gap-y-3">
          <div className="min-w-0">
            <div className="mb-2 flex items-center gap-1.5">
              <MobileNavButton className="-ml-1.5" />
              <p className="text-xs text-text-tertiary">
                {t("sb.settings")} / {t("sd.tools")} / {t("sg.tools_report")}
              </p>
            </div>
            <h1 className="font-semibold text-heading">{t("reports.title")}</h1>
            <p className="mt-1 text-ui text-muted-foreground">{t("reports.description")}</p>
          </div>
          {monthOptions.length > 0 && (
            <div className="flex items-center gap-2">
              <ReportSelect
                label={t("reports.month")}
                value={selectedMonth}
                options={monthOptions}
                onChange={changeMonth}
              />
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label={t("reports.refresh")}
                title={t("reports.refresh")}
                disabled={load.loading}
                onClick={reload}
              >
                <RefreshCwIcon aria-hidden="true" />
              </Button>
            </div>
          )}
        </header>

        {load.error && (
          <Alert variant="destructive">
            <AlertDescription className="flex flex-wrap items-center justify-between gap-2">
              {t("reports.load_error")}
              <Button type="button" variant="ghost" size="sm" onClick={reload}>
                {t("common.retry")}
              </Button>
            </AlertDescription>
          </Alert>
        )}
        {load.loading && !load.data && (
          <p role="status" className="text-ui text-muted-foreground">
            {t("common.loading")}
          </p>
        )}
        {load.data && <ReportBrowser key={load.data.month} data={load.data} />}
      </div>
    </div>
  );
}
