/**
 * What to call the computer Wrapt runs on in the first-run screens (mockup `OB_OS`, ADR-0123):
 * "Mac", "PC" or "computer". The usage card, the path line and Done use it ("this Mac").
 */
export type ComputerWord = 'Mac' | 'PC' | 'computer';

/** `navigator.userAgentData`, which only Chromium browsers have. */
interface UserAgentDataLike {
  platform?: string;
}

/** The word for a platform string such as `macOS`, `MacIntel`, `Win32` or `Linux x86_64`. */
export function computerWordOf(platform: string): ComputerWord {
  const value = platform.toLowerCase();
  if (value.startsWith('mac') || value.includes('iphone') || value.includes('ipad')) return 'Mac';
  if (value.startsWith('win')) return 'PC';
  return 'computer';
}

/** {@link computerWordOf} for the browser's own platform (`userAgentData` first, else `platform`). */
export function computerWord(): ComputerWord {
  const nav: { userAgentData?: UserAgentDataLike | undefined; platform: string } = navigator;
  const platform = nav.userAgentData?.platform;
  return computerWordOf(platform !== undefined && platform !== '' ? platform : nav.platform);
}
