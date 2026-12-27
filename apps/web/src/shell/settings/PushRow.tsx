import { ApiError, newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import {
  Button,
  Pill,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useRef } from 'react';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import {
  deviceLabel,
  pushBrowser,
  type DeviceSubscription,
  type PushBrowser,
} from '@/data/push-browser';
import type { PlatformApi } from '@/data/api';
import { useShellServices } from '@/shell/services';
import { writeErrorMessage } from '@/shell/states/write-error';
import { pushConfigQuery, setPushConfigQueryData, type PushConfig } from './queries';

const titles = [
  { value: 'generic', label: 'Generic (Wrapt)' },
  { value: 'item', label: 'Item title' },
];

type DeviceState = 'unsupported' | 'ios' | 'blocked' | 'off' | 'on';

const IOS_HINT =
  'Add Wrapt to your Home Screen first, then open it from there to turn on notifications.';

function deviceKey() {
  return ['shell', 'aux', 'push-device'] as const;
}

/** What this device can do, read from the browser (never stored). */
async function readDevice(
  browser: PushBrowser,
): Promise<{ state: DeviceState; subscription: DeviceSubscription | null }> {
  if (browser.isIos() && !browser.isStandalone()) return { state: 'ios', subscription: null };
  if (!browser.supported()) return { state: 'unsupported', subscription: null };
  if (browser.permission() === 'denied') return { state: 'blocked', subscription: null };
  const subscription = await browser.current();
  const granted = browser.permission() === 'granted';
  return { state: granted && subscription ? 'on' : 'off', subscription };
}

/**
 * Makes sure the browser holds a subscription made with `key` (dropping one made with another
 * key). `created` is whether this call made it: only then may a failed registration undo it.
 */
async function ensureSubscription(
  browser: PushBrowser,
  key: string,
): Promise<{ device: DeviceSubscription; created: boolean }> {
  let existing = await browser.current();
  if (existing?.applicationServerKey && existing.applicationServerKey !== key) {
    await browser.unsubscribe();
    existing = null;
  }
  const device = await browser.subscribe(key);
  return { device, created: existing === null };
}

/** Drops a subscription this attempt created; best effort, and the original error wins. */
async function discard(browser: PushBrowser, created: boolean): Promise<void> {
  if (!created) return;
  try {
    await browser.unsubscribe();
  } catch {
    // Nothing more to do: the row reads the browser again and shows what is left.
  }
}

async function registerDevice(
  api: PlatformApi,
  browser: PushBrowser,
  device: DeviceSubscription,
  key: string,
): Promise<void> {
  unwrap(
    await api.request<unknown>('POST', '/api/v1/me/push-subscriptions', {
      body: {
        endpoint: device.endpoint,
        p256dh: device.p256dh,
        auth: device.auth,
        user_agent: deviceLabel(browser.userAgent()),
        vapid_public_key: key,
      },
      idempotencyKey: newIdempotencyKey(),
    }),
  );
}

/**
 * Subscribes with `key` and registers the device; when the server says the key changed, fetches
 * the new one and subscribes again. A subscription this call created is undone when the
 * registration fails, so the row never reads "On" from browser state alone. Returns the key the
 * device ended up with.
 */
async function register(api: PlatformApi, browser: PushBrowser, key: string): Promise<string> {
  const first = await ensureSubscription(browser, key);
  try {
    await registerDevice(api, browser, first.device, key);
    return key;
  } catch (error) {
    if (!(error instanceof ApiError) || error.code !== 'push.key_changed') {
      await discard(browser, first.created);
      throw error;
    }
    // The subscription bound to the old key is useless whoever made it.
    let fresh: PushConfig;
    try {
      fresh = unwrap(await api.request<PushConfig>('GET', '/api/v1/me/push-config'));
      await browser.unsubscribe();
    } catch (retryError) {
      await discard(browser, first.created);
      throw retryError;
    }
    const second = await ensureSubscription(browser, fresh.vapid_public_key);
    try {
      await registerDevice(api, browser, second.device, fresh.vapid_public_key);
    } catch (retryError) {
      await discard(browser, second.created);
      throw retryError;
    }
    return fresh.vapid_public_key;
  }
}

const labels: Record<DeviceState, string> = {
  unsupported: 'Not available',
  ios: 'Needs Home Screen',
  blocked: 'Blocked',
  off: 'Off',
  on: 'On',
};

const notes: Record<DeviceState, string> = {
  unsupported: 'This browser cannot show push notifications.',
  ios: IOS_HINT,
  blocked: 'Blocked in browser settings. Allow notifications for this site there, then come back.',
  off: 'Get a notification on this device when something needs you.',
  on: 'This device gets a notification when something needs you.',
};

/**
 * Push on this device and the push title (OS3f, ADR-0116; mockup Settings, Notifications). The
 * browser's state is read through `pushBrowser()` so tests can replace it.
 */
export function PushRow() {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const write = useWriteState();
  const browser = pushBrowser();
  const config = useQuery(pushConfigQuery(api));
  const device = useQuery({
    queryKey: deviceKey(),
    queryFn: () => readDevice(browser),
    // The browser owns this state; nothing on the server tells us it changed.
    staleTime: 0,
    gcTime: 0,
  });
  const refreshDevice = () => queryClient.invalidateQueries({ queryKey: deviceKey() });

  const enable = useMutation({
    mutationFn: guardedMutationFn(async () => {
      const permission = await browser.requestPermission();
      if (permission !== 'granted') return;
      const current =
        config.data ?? unwrap(await api.request<PushConfig>('GET', '/api/v1/me/push-config'));
      const used = await register(api, browser, current.vapid_public_key);
      setPushConfigQueryData({ ...current, vapid_public_key: used, enabled: true }, queryClient);
    }),
    onSettled: refreshDevice,
  });
  const disable = useMutation({
    mutationFn: guardedMutationFn(async () => {
      const subscription = await browser.current();
      try {
        if (subscription)
          unwrap(
            await api.request<unknown>('POST', '/api/v1/me/push-subscriptions:remove', {
              body: { endpoint: subscription.endpoint },
              idempotencyKey: newIdempotencyKey(),
            }),
          );
      } finally {
        await browser.unsubscribe();
      }
    }),
    onSettled: refreshDevice,
  });
  const saveTitle = useMutation<PushConfig, Error, string>({
    mutationFn: guardedMutationFn(async (title: string) =>
      unwrap(
        await api.request<PushConfig>('PATCH', '/api/v1/me/push-config', {
          body: { title },
          idempotencyKey: newIdempotencyKey(),
        }),
      ),
    ),
    onSuccess: (saved) => {
      setPushConfigQueryData(saved, queryClient);
    },
  });

  // A subscription made with another key than the instance's current one is replaced on open.
  const replaced = useRef<string | null>(null);
  const subscription = device.data?.subscription ?? null;
  const publicKey = config.data?.vapid_public_key;
  const stale =
    device.data?.state === 'on' &&
    subscription?.applicationServerKey != null &&
    publicKey !== undefined &&
    subscription.applicationServerKey !== publicKey;
  useEffect(() => {
    if (!stale || !publicKey || replaced.current === publicKey) return;
    replaced.current = publicKey;
    void register(api, browser, publicKey)
      .catch(() => undefined)
      .finally(() => {
        void refreshDevice();
      });
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once per key
  }, [stale, publicKey]);

  const state = device.data?.state;
  const busy = enable.isPending || disable.isPending;
  const failure = enable.error ?? disable.error ?? saveTitle.error;
  const action = enable.isError
    ? 'turn on push'
    : disable.isError
      ? 'turn off push'
      : 'save the push title';

  return (
    <section aria-labelledby="push-heading" className="flex flex-col">
      <h3 id="push-heading" className="text-md font-medium">
        Push notifications
      </h3>
      <div className="flex flex-wrap items-center justify-between gap-4 border-b border-line py-3">
        <div className="flex max-w-prose flex-col gap-0.5">
          <div className="flex items-center gap-2 font-medium">
            <span id="push-device-label">Push on this device</span>
            {state && <Pill variant={state === 'on' ? 'run' : 'draft'}>{labels[state]}</Pill>}
          </div>
          {state && (
            <p id="push-note" className="text-sm text-fg-2">
              {notes[state]}
            </p>
          )}
        </div>
        {(state === 'off' || state === 'on') && (
          <Button
            size="sm"
            variant={state === 'off' ? 'primary' : 'default'}
            disabled={write.disabled || busy}
            aria-describedby="push-note"
            onClick={() => {
              if (state === 'on') disable.mutate();
              else enable.mutate();
            }}
          >
            {state === 'on' ? 'Disable' : 'Enable'}
          </Button>
        )}
      </div>
      <div className="flex flex-wrap items-center justify-between gap-4 py-3">
        <div className="flex max-w-prose flex-col gap-0.5">
          <div className="font-medium">Push title</div>
          <p className="text-sm text-fg-2">
            What a push shows as its title. Items with restricted data always show a generic title.
          </p>
        </div>
        <Select
          items={titles}
          value={config.data?.title ?? 'generic'}
          disabled={write.disabled || saveTitle.isPending || !config.data}
          onValueChange={(value) => {
            if (value !== null && value !== config.data?.title) saveTitle.mutate(value);
          }}
        >
          <SelectTrigger aria-label="Push title" className="min-w-40">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {titles.map((title) => (
              <SelectItem key={title.value} value={title.value}>
                {title.label}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      {failure && (
        <p role="alert" className="text-md text-bad-ink">
          {writeErrorMessage(failure, action)}
        </p>
      )}
    </section>
  );
}
