/**
 * The browser's Web Push surface (OS3f) behind one small interface, so Settings and sign-out can
 * be tested with a fake. Keys cross this boundary as base64url strings, the form the API uses.
 */
function isDisplayModeStandalone(): boolean {
  try {
    return window.matchMedia('(display-mode: standalone)').matches;
  } catch {
    return false;
  }
}

export interface DeviceSubscription {
  endpoint: string;
  p256dh: string;
  auth: string;
  /** The `applicationServerKey` the browser subscribed with (base64url), when it reports one. */
  applicationServerKey: string | null;
}

export interface PushBrowser {
  /** Service workers, the Push API and notifications are all present. */
  supported(): boolean;
  /** An iPhone or iPad (push there works only from an installed Home Screen app). */
  isIos(): boolean;
  /** Running as an installed app (`display-mode: standalone`). */
  isStandalone(): boolean;
  permission(): NotificationPermission;
  requestPermission(): Promise<NotificationPermission>;
  /** This device's current subscription, or `null` (also when there is no worker registration). */
  current(): Promise<DeviceSubscription | null>;
  subscribe(applicationServerKey: string): Promise<DeviceSubscription>;
  /** Drops this device's browser subscription; resolves when there is none. */
  unsubscribe(): Promise<void>;
  /** A short label such as "Firefox on Linux" is built by the caller from this. */
  userAgent(): string;
}

export function toBase64Url(bytes: ArrayBuffer | Uint8Array | null | undefined): string | null {
  if (!bytes) return null;
  const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  let binary = '';
  for (const byte of view) binary += String.fromCharCode(byte);
  return btoa(binary).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
}

export function fromBase64Url(text: string): Uint8Array<ArrayBuffer> {
  const padded =
    text.replaceAll('-', '+').replaceAll('_', '/') + '='.repeat((4 - (text.length % 4)) % 4);
  const binary = atob(padded);
  const bytes = new Uint8Array(new ArrayBuffer(binary.length));
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

function describe(subscription: PushSubscription): DeviceSubscription {
  const json = subscription.toJSON();
  return {
    endpoint: subscription.endpoint,
    p256dh: json.keys?.p256dh ?? toBase64Url(subscription.getKey('p256dh')) ?? '',
    auth: json.keys?.auth ?? toBase64Url(subscription.getKey('auth')) ?? '',
    applicationServerKey: toBase64Url(subscription.options.applicationServerKey),
  };
}

async function registration(): Promise<ServiceWorkerRegistration | undefined> {
  return await navigator.serviceWorker.getRegistration();
}

export const browserPush: PushBrowser = {
  supported: () =>
    typeof navigator !== 'undefined' &&
    'serviceWorker' in navigator &&
    typeof window !== 'undefined' &&
    'PushManager' in window &&
    'Notification' in window,
  isIos: () =>
    /iPad|iPhone|iPod/.test(navigator.userAgent) ||
    (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1),
  isStandalone: () =>
    isDisplayModeStandalone() ||
    Boolean((navigator as Navigator & { standalone?: boolean }).standalone),
  permission: () => Notification.permission,
  requestPermission: () => Notification.requestPermission(),
  current: async () => {
    const subscription = await (await registration())?.pushManager.getSubscription();
    return subscription ? describe(subscription) : null;
  },
  subscribe: async (applicationServerKey) => {
    const reg = await registration();
    if (!reg) throw new Error('No service worker is registered');
    return describe(
      await reg.pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey: fromBase64Url(applicationServerKey),
      }),
    );
  },
  unsubscribe: async () => {
    const subscription = await (await registration())?.pushManager.getSubscription();
    await subscription?.unsubscribe();
  },
  userAgent: () => navigator.userAgent,
};

/** A short device label ("Firefox on Linux") from a user-agent string; never longer than 200 characters. */
export function deviceLabel(userAgent: string): string {
  const browser = /Edg\//.test(userAgent)
    ? 'Edge'
    : /Firefox\//.test(userAgent)
      ? 'Firefox'
      : /Chrome\//.test(userAgent)
        ? 'Chrome'
        : /Safari\//.test(userAgent)
          ? 'Safari'
          : 'Browser';
  const system = /iPhone|iPad/.test(userAgent)
    ? 'iOS'
    : /Android/.test(userAgent)
      ? 'Android'
      : /Mac OS X/.test(userAgent)
        ? 'macOS'
        : /Windows/.test(userAgent)
          ? 'Windows'
          : /Linux/.test(userAgent)
            ? 'Linux'
            : null;
  return (system ? `${browser} on ${system}` : browser).slice(0, 200);
}

let active: PushBrowser = browserPush;
/** The push surface the screens use; tests install a fake with `setPushBrowser` (no argument resets). */
export const pushBrowser = (): PushBrowser => active;
export function setPushBrowser(browser: PushBrowser = browserPush): void {
  active = browser;
}
