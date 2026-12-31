import { create } from "zustand";
import { rpc } from "@/protocol/client";
import type { PlanStrategy, SessionPlanContractResult } from "@/protocol/types";

interface Entry {
  data: SessionPlanContractResult;
  selected: PlanStrategy;
}
interface Contracts {
  entries: Record<string, Entry>;
  load: (session: string, id: string) => Promise<void>;
  select: (key: string, selected: PlanStrategy) => void;
}
export const contractKey = (session: string, id: string) => JSON.stringify([session, id]);
export const useContracts = create<Contracts>((set) => ({
  entries: {},
  async load(session, id) {
    const key = contractKey(session, id);
    const data = await rpc.call<SessionPlanContractResult>("session/plan_contract", {
      session_id: session,
      plan_ids: [id],
    });
    if (!data?.approvals) return;
    set((s) => {
      const old = s.entries[key];
      if (old && old.data.sequence > data.sequence) return s;
      return { entries: { ...s.entries, [key]: { data, selected: old?.selected ?? "normal" } } };
    });
  },
  select(key, selected) {
    set((s) => ({ entries: { ...s.entries, [key]: { ...s.entries[key], selected } } }));
  },
}));
export function approvalFields(session: string, id: string) {
  const entry = useContracts.getState().entries[contractKey(session, id)];
  const approval = entry?.data.approvals[0];
  return approval
    ? { execution_strategy: entry.selected, approval_snapshot: approval.snapshot }
    : {};
}
