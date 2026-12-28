/**
 * Takes the page down as a reload does: nothing gets the chance to clean up after itself, so what
 * the tab remembers (`sessionStorage`) stays.
 */
export function unmountAsReload(unmount: () => void): void {
  const kept = Array.from({ length: sessionStorage.length }, (_, i) => {
    const key = sessionStorage.key(i) ?? '';
    return [key, sessionStorage.getItem(key) ?? ''] as const;
  });
  unmount();
  for (const [key, value] of kept) sessionStorage.setItem(key, value);
}
