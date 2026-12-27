import { PHONE_QUERY } from '@/shell/frame/use-phone-layout';

/**
 * Makes `matchMedia` match the phone query (and nothing else), as a 390 px viewport does. Returns
 * the restore function; call it in `afterEach`. jsdom's default matches nothing, so every other
 * test keeps the desktop frame.
 */
export function mockPhone(): () => void {
  const original = window.matchMedia.bind(window);
  window.matchMedia = (query: string) =>
    ({
      matches: query === PHONE_QUERY,
      media: query,
      onchange: null,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      // The DOM type still declares the legacy listener pair, so the mock implements it.
      /* eslint-disable @typescript-eslint/no-deprecated */
      addListener: () => undefined,
      removeListener: () => undefined,
      /* eslint-enable @typescript-eslint/no-deprecated */
      dispatchEvent: () => false,
    }) as MediaQueryList;
  return () => {
    window.matchMedia = original;
  };
}
