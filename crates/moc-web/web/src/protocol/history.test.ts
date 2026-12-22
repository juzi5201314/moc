import { describe, expect, it, vi } from "vitest";
import { resolveSessionSnapshot } from "./history";
import type { RpcClient } from "./rpc";

describe("readChunkedJson", () => {
  it("末块返回 next_offset: null 时跳过 session/history close，且携带 max_bytes", async () => {
    const payload = JSON.stringify({
      session: { id: "s1" },
      read_only: false,
    });
    const split = 12;
    const part1 = payload.slice(0, split);
    const part2 = payload.slice(split);
    const call = vi.fn(async (_method: string, params?: unknown) => {
      expect(params).toMatchObject({
        action: "read",
        transfer_id: "t1",
        offset: split,
        max_bytes: 2 * 1024 * 1024,
      });
      return {
        type: "chunk",
        transfer_id: "t1",
        offset: split,
        data: part2,
        next_offset: null,
      };
    });
    const client: Pick<RpcClient, "call"> = {
      call: call as unknown as RpcClient["call"],
    };

    const snapshot = await resolveSessionSnapshot(client, {
      type: "chunk",
      transfer_id: "t1",
      offset: 0,
      data: part1,
      next_offset: split,
    } as never);

    expect(snapshot).toEqual({ session: { id: "s1" }, read_only: false });
    expect(call).toHaveBeenCalledTimes(1);
    expect(call).not.toHaveBeenCalledWith(
      "session/history",
      expect.objectContaining({ action: "close" }),
    );
  });

  it("传输中途取消时仍发送 session/history close 释放服务端槽位", async () => {
    const controller = new AbortController();
    const call = vi.fn(async (_method: string, params?: unknown) => {
      const action = (params as { action: string }).action;
      if (action === "read") {
        controller.abort();
        throw new DOMException("aborted", "AbortError");
      }
      return { type: "closed" };
    });
    const client: Pick<RpcClient, "call"> = {
      call: call as unknown as RpcClient["call"],
    };

    await expect(
      resolveSessionSnapshot(
        client,
        {
          type: "chunk",
          transfer_id: "t2",
          offset: 0,
          data: '{"partial":',
          next_offset: 11,
        } as never,
        controller.signal,
      ),
    ).rejects.toThrow();

    expect(call).toHaveBeenCalledWith("session/history", {
      action: "close",
      transfer_id: "t2",
    });
  });
});
