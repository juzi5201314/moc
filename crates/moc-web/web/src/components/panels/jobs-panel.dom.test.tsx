import { cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";

vi.mock("@/protocol/client", () => ({
  rpc: { on: vi.fn(), onRequest: vi.fn(), call: vi.fn().mockResolvedValue({ jobs: [] }) },
  clientListeners: { ready: new Set(), status: new Set(), handshakeError: new Set() },
}));

import { JobsPanel } from "./jobs-panel";

afterEach(cleanup);

it("打开尚无任务快照的会话时，后台任务面板能呈现空态", async () => {
  const view = render(
    <TooltipProvider>
      <JobsPanel sessionId="unloaded" />
    </TooltipProvider>,
  );
  await waitFor(() => expect(view.getByText(t("job.empty"))).toBeTruthy());
});
