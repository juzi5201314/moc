import { useEffect, useRef, useState } from "react";

export type FetchState<T> = {
  data: T | null;
  error: string | null;
  loading: boolean;
  reload: () => void;
};

/** 挂载、key 变化或手动刷新时读取；丢弃已卸载及旧 key 的迟到响应。 */
export function useFetch<T>(
  key: string,
  load: () => Promise<T>,
  revision?: unknown,
): FetchState<T> {
  const [state, setState] = useState<{
    key: string;
    data: T | null;
    error: string | null;
    loading: boolean;
  }>({ key, data: null, error: null, loading: true });
  const [nonce, setNonce] = useState(0);
  const loadRef = useRef(load);
  loadRef.current = load;

  // biome-ignore lint/correctness/useExhaustiveDependencies: nonce 与 revision 是刷新信号，load 经 ref 读取。
  useEffect(() => {
    let alive = true;
    setState((current) => ({
      key,
      data: current.key === key ? current.data : null,
      loading: true,
      error: null,
    }));
    loadRef.current().then(
      (data) => alive && setState({ key, data, error: null, loading: false }),
      (error) =>
        alive &&
        setState({
          key,
          data: null,
          error: error instanceof Error ? error.message : String(error),
          loading: false,
        }),
    );
    return () => {
      alive = false;
    };
  }, [key, nonce, revision]);

  return {
    data: state.key === key ? state.data : null,
    error: state.key === key ? state.error : null,
    loading: state.key !== key || state.loading,
    reload: () => setNonce((value) => value + 1),
  };
}
