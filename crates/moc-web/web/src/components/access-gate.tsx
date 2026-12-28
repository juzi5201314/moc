import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";
import { MocLogo, MocWordmark } from "@/components/common/moc-logo";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { useT } from "@/lib/i18n";
import { isRemote } from "@/lib/remote-entry";
import {
  type Access,
  clientListeners,
  initialAccess,
  renewWhileActive,
  signIn,
} from "@/protocol/client";
import type { ConnectionStatus } from "@/protocol/rpc";

export function AccessGate({ initial, children }: { initial: Access; children: ReactNode }) {
  const [access, setAccess] = useState(initial);

  // 在配对说明页粘贴同一域名的新链接只触发 hashchange，不会重新加载入口脚本。
  useEffect(() => {
    if (!isRemote || access === "granted") return;
    const pair = () => {
      if (location.hash.startsWith("#pair=")) void initialAccess().then(setAccess);
    };
    window.addEventListener("hashchange", pair);
    return () => window.removeEventListener("hashchange", pair);
  }, [access]);

  useEffect(() => {
    if (access !== "granted") return;
    // WebSocket 不暴露握手响应码。仅在断线后确认服务端是否换了令牌，普通断网仍由 RPC 重连。
    let probe: AbortController | undefined;
    const onStatus = (status: ConnectionStatus) => {
      probe?.abort();
      if (status !== "offline") return;
      probe = new AbortController();
      const { signal } = probe;
      void signIn(undefined, signal).then((result) => {
        if (!signal.aborted && (result === "required" || result === "invalid")) setAccess(result);
      });
    };
    clientListeners.status.add(onStatus);
    const stopRenewal = renewWhileActive(() => setAccess("required"));
    return () => {
      stopRenewal?.();
      probe?.abort();
      clientListeners.status.delete(onStatus);
    };
  }, [access]);

  if (access === "granted") return children;
  return <LoginForm access={access} onAccess={setAccess} />;
}

function LoginForm({ access, onAccess }: { access: Access; onAccess: (result: Access) => void }) {
  const t = useT();
  const input = useRef<HTMLInputElement>(null);
  const [pending, setPending] = useState(false);
  const invalid = access === "invalid";
  const error = invalid || access === "unavailable";

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const field = input.current;
    if ((!field && !isRemote) || pending) return;
    setPending(true);
    const result = await signIn(field?.value || undefined);
    setPending(false);
    onAccess(result);
    if (result === "invalid") field?.select();
  }

  return (
    <main className="flex h-full flex-col items-center overflow-y-auto bg-chrome p-4">
      <Card className="my-auto w-full max-w-sm">
        <CardHeader className="gap-3">
          <CardTitle>
            <h1 className="flex items-center gap-2">
              <MocLogo />
              <MocWordmark label="moc" />
            </h1>
          </CardTitle>
          <CardDescription id="login-prompt">
            {t(isRemote ? "remote.login" : "login.prompt")}
          </CardDescription>
        </CardHeader>
        <CardContent>
          <form className="flex flex-col gap-3" onSubmit={submit} aria-busy={pending}>
            {!isRemote && (
              <Input
                ref={input}
                type="password"
                aria-label="Token"
                placeholder="Token"
                aria-describedby={error ? "login-prompt login-error" : "login-prompt"}
                aria-invalid={invalid}
                autoComplete="off"
                autoFocus
                required={access !== "unavailable"}
                readOnly={pending}
                onChange={() => error && onAccess("required")}
              />
            )}
            {error && (
              <p id="login-error" role="alert" className="text-ui text-destructive">
                {t(invalid ? (isRemote ? "remote.expired" : "login.invalid") : "login.unavailable")}
              </p>
            )}
            <Button type="submit" disabled={pending}>
              {t(pending ? "login.pending" : isRemote ? "remote.retry" : "login.submit")}
            </Button>
          </form>
        </CardContent>
      </Card>
    </main>
  );
}
