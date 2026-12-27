import { useEffect, useState } from 'react';

/** Reads a JSON or text resource of the recording (peaks, timeline, thumbnails); `undefined` until it is there. */
export function useRemote<T>(
  url: string | null | undefined,
  read: (response: Response, url: string) => Promise<T>,
): T | undefined {
  const [value, setValue] = useState<{ url: string; data: T }>();
  useEffect(() => {
    if (!url) return;
    const controller = new AbortController();
    void fetch(url, { credentials: 'include', signal: controller.signal })
      .then(async (response) => {
        if (!response.ok) throw new Error(String(response.status));
        return read(response, url);
      })
      .then((data) => {
        if (!controller.signal.aborted) setValue({ url, data });
      })
      .catch(() => undefined);
    return () => {
      controller.abort();
    };
    // `read` is a module-level function at every call site.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [url]);
  return value && value.url === url ? value.data : undefined;
}
