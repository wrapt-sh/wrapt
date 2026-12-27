const MAX_PATH_LENGTH = 512;

function hasControlCharacter(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code < 0x20 || code === 0x7f) {
      return true;
    }
  }
  return false;
}

/**
 * Whether a panel may ask the host to navigate to `path`.
 *
 * True only for a string that is a Wrapt path: it starts with a single `/` (so it has no
 * scheme and no host), is at most 512 characters, has no backslash and no control character, and
 * after percent-decoding still starts with a single `/` and has no `..` segment.
 *
 * @param path The value a panel sent as `navigate.path`.
 */
export function isAllowedNavigatePath(path: unknown): boolean {
  if (typeof path !== 'string' || path.length === 0 || path.length > MAX_PATH_LENGTH) {
    return false;
  }
  if (!path.startsWith('/') || path.startsWith('//')) {
    return false;
  }
  if (path.includes('\\') || hasControlCharacter(path)) {
    return false;
  }
  let decoded: string;
  try {
    decoded = decodeURIComponent(path);
  } catch {
    return false;
  }
  if (decoded.startsWith('//') || decoded.includes('\\') || hasControlCharacter(decoded)) {
    return false;
  }
  return !decoded.split(/[/?#]/).includes('..');
}
