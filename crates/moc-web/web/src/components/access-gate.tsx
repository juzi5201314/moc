import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";
import { MocLogo, MocWordmark } from "@/components/common/moc-logo";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { useT } from "@/lib/i18n";
import { isDirect, isRemote } from "@/lib/remote-entry";
import {
  type Access,
  clientListeners,
  hasLoginFragment,
  initialAccess,
  renewWhileActive,
  signIn,
} from "@/protocol/client";
import { type ApprovalState, requestApproval } from "@/protocol/direct-login";
import type { ConnectionStatus } from "@/protocol/rpc";

export function AccessGate({ initial, children }: { initial: Access; children: ReactNode }) {
  const [access, setAccess] = useState(initial);

  // 在同一页面打开登录书签只触发 hashchange，仍需立即清除地址栏中的凭据。
  useEffect(() => {
    if (!isRemote) return;
    const pair = () => {
      if (hasLoginFragment()) void initialAccess().then(setAccess);
    };
    window.addEventListener("hashchange", pair);
    return () => window.removeEventListener("hashchange", pair);
  }, []);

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

function DirectApproval({ auto, onAccess }: { auto: boolean; onAccess: (result: Access) => void }) {
  const t = useT();
  const [attempt, setAttempt] = useState(auto ? 1 : 0);
  const [status, setStatus] = useState<ApprovalState>("waiting");
  const [code, setCode] = useState<string>();
  useEffect(() => {
    if (!attempt) return;
    return requestApproval((state, next) => {
      if (state === "granted") onAccess("granted");
      else {
        setStatus(state);
        setCode(next);
      }
    });
  }, [attempt, onAccess]);
  return (
    <div role="status" className="mb-4 flex flex-col items-center gap-2 text-ui">
      {code && (
        <strong className="font-mono text-heading tabular-nums">
          {code.slice(0, 3)} {code.slice(3)}
        </strong>
      )}
      {attempt > 0 && status !== "granted" && (
        <p className="text-muted-foreground">{t(`direct.${status}`)}</p>
      )}
      {(!attempt || status !== "waiting") && (
        <Button
          type="button"
          variant="secondary"
          onClick={() => {
            setStatus("waiting");
            setAttempt(attempt + 1);
          }}
        >
          {t("direct.request")}
        </Button>
      )}
    </div>
  );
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
    const result = await signIn(isDirect ? field?.value.trim() : field?.value || undefined);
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
            {t(isDirect ? "direct.login" : isRemote ? "remote.login" : "login.prompt")}
          </CardDescription>
        </CardHeader>
        <CardContent>
          {isDirect && <DirectApproval auto={access === "required"} onAccess={onAccess} />}
          <form className="flex flex-col gap-3" onSubmit={submit} aria-busy={pending}>
            {(!isRemote || isDirect) && (
              <Input
                ref={input}
                type="password"
                aria-label={isDirect ? "Direct Token" : "Token"}
                placeholder={isDirect ? "Direct Token" : "Token"}
                aria-describedby={error ? "login-prompt login-error" : "login-prompt"}
                aria-invalid={invalid}
                autoComplete="off"
                autoFocus={!isDirect}
                required={isDirect || access !== "unavailable"}
                readOnly={pending}
                onChange={() => error && onAccess("required")}
              />
            )}
            {error && (
              <p id="login-error" role="alert" className="text-ui text-destructive">
                {t(
                  invalid
                    ? isRemote && !isDirect
                      ? "remote.expired"
                      : "login.invalid"
                    : "login.unavailable",
                )}
              </p>
            )}
            <Button type="submit" disabled={pending}>
              {t(
                pending ? "login.pending" : isRemote && !isDirect ? "remote.retry" : "login.submit",
              )}
            </Button>
          </form>
        </CardContent>
      </Card>
    </main>
  );
}
