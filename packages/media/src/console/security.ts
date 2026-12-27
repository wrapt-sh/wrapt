/** Only HTTP(S) terminal links are navigable; host checks use DNS label boundaries. */
export function linkTarget(
  value: string,
  origin: string,
): { url: string; external: boolean } | undefined {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return undefined;
  }
  if (url.protocol !== 'https:' && url.protocol !== 'http:') return undefined;
  const host = new URL(origin).hostname;
  return { url: url.href, external: url.hostname !== host && !url.hostname.endsWith(`.${host}`) };
}

/** Multiline commands and terminal control characters require an explicit paste action. */
export function pasteNeedsConfirmation(text: string): boolean {
  if (text.split(/\r\n|\r|\n/u).length > 5) return true;
  return Array.from(text.replaceAll('\r\n', '\n')).some((character) => {
    const code = character.codePointAt(0) ?? 0;
    return (code < 32 && code !== 9 && code !== 10) || (code >= 127 && code <= 159);
  });
}
