import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

// OS6g-3: the passkey button of the server-rendered password step-up page runs this static file
// (crates/platform/identity/src/web/step_up_passkey.js). The Rust tests pin that the page embeds it
// byte for byte; this test runs it against a fake browser and a fake server.
const SOURCE = readFileSync(
  join(import.meta.dirname, '../../../../crates/platform/identity/src/web/step_up_passkey.js'),
  'utf8',
);

const FAILURE = 'That passkey did not work. Try again or use the password above.';

const bytes = (...values: number[]) => new Uint8Array(values).buffer;
const array = (buffer: unknown) => [...new Uint8Array(buffer as ArrayBuffer)];

interface Reply {
  ok: boolean;
  json: () => Promise<unknown>;
}
const reply = (body: unknown, ok = true): Reply => ({ ok, json: () => Promise.resolve(body) });

const START = {
  challenge_id: '0192-challenge',
  options: {
    publicKey: {
      challenge: 'AQID',
      rpId: 'wrapt.example',
      timeout: 60000,
      userVerification: 'preferred',
      allowCredentials: [{ type: 'public-key', id: '-w', transports: ['usb'] }],
    },
  },
};

function assertion(userHandle?: ArrayBuffer) {
  return {
    id: 'cred-1',
    rawId: bytes(0xff, 0xfe),
    type: 'public-key',
    response: {
      clientDataJSON: bytes(1, 2, 3, 4),
      authenticatorData: bytes(0xfb),
      signature: bytes(0xfb, 0xef, 0xbe),
      ...(userHandle ? { userHandle } : {}),
    },
    getClientExtensionResults: () => ({}),
  };
}

let assign: ReturnType<typeof vi.fn>;
let get: ReturnType<typeof vi.fn>;
let fetchMock: ReturnType<typeof vi.fn<(url: string, init?: RequestInit) => Promise<Reply>>>;

/** Puts the button and the status line on the page (as the server renders them) and runs the script. */
function mount(attrs: { csrf?: string; ret?: string } = {}) {
  document.body.innerHTML = `<form></form>
    <button type="button" class="secondary" id="passkey" data-csrf="${attrs.csrf ?? 'csrf-1'}" data-return="${attrs.ret ?? '/settings'}">Use a passkey</button>
    <p id="passkey-error" role="status" hidden></p>`;
  // eslint-disable-next-line @typescript-eslint/no-implied-eval -- the test runs the page's own static script
  const run = new Function(SOURCE) as () => void;
  run();
  const button = document.getElementById('passkey') as HTMLButtonElement | null;
  const note = document.getElementById('passkey-error') as HTMLElement;
  return { button, note };
}

function server(finish: Reply = reply({ redirect: '/settings' }), start: Reply = reply(START)) {
  fetchMock.mockImplementation((url: string) =>
    Promise.resolve(url === '/auth/passkey/step-up/start' ? start : finish),
  );
}

beforeEach(() => {
  assign = vi.fn();
  get = vi.fn(() => Promise.resolve(assertion()));
  fetchMock = vi.fn<(url: string, init?: RequestInit) => Promise<Reply>>();
  vi.stubGlobal('location', { assign });
  vi.stubGlobal('fetch', fetchMock);
  vi.stubGlobal('PublicKeyCredential', Object);
  Object.defineProperty(navigator, 'credentials', {
    value: { get },
    configurable: true,
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = '';
});

describe('the step-up passkey script', () => {
  it('removes the button where WebAuthn does not exist', () => {
    vi.stubGlobal('PublicKeyCredential', undefined);
    const { button } = mount();
    expect(button).toBeNull();
    expect(document.getElementById('passkey')).toBeNull();
  });

  it('starts with the CSRF token, runs the ceremony and finishes with the return path', async () => {
    server();
    const { button } = mount({ csrf: 'csrf-77', ret: '/admin/tokens' });
    button?.click();
    await vi.waitFor(() => {
      expect(assign).toHaveBeenCalledWith('/settings');
    });

    expect(fetchMock).toHaveBeenCalledTimes(2);
    const [startUrl, startInit] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(startUrl).toBe('/auth/passkey/step-up/start');
    expect(startInit.method).toBe('POST');
    expect(startInit.credentials).toBe('same-origin');
    expect(startInit.headers).toMatchObject({ 'x-csrf-token': 'csrf-77' });
    expect(startInit.body).toBe('{}');

    // The options reach the browser as binary.
    const options = (get.mock.calls[0] as [{ publicKey: Record<string, unknown> }])[0].publicKey;
    expect(array(options.challenge)).toEqual([1, 2, 3]);
    expect(options.rpId).toBe('wrapt.example');
    expect(options.timeout).toBe(60000);
    expect(options.userVerification).toBe('preferred');
    const allowed = options.allowCredentials as {
      type: string;
      id: unknown;
      transports: string[];
    }[];
    expect(allowed).toHaveLength(1);
    expect(allowed[0]?.type).toBe('public-key');
    expect(array(allowed[0]?.id)).toEqual([0xfb]);
    expect(allowed[0]?.transports).toEqual(['usb']);

    const [finishUrl, finishInit] = fetchMock.mock.calls[1] as [string, RequestInit];
    expect(finishUrl).toBe('/auth/passkey/step-up/finish');
    expect(finishInit.method).toBe('POST');
    expect(finishInit.credentials).toBe('same-origin');
    expect(finishInit.headers).toMatchObject({ 'x-csrf-token': 'csrf-77' });
    expect(JSON.parse(finishInit.body as string)).toEqual({
      challenge_id: '0192-challenge',
      credential: {
        id: 'cred-1',
        rawId: '__4',
        type: 'public-key',
        response: { clientDataJSON: 'AQIDBA', authenticatorData: '-w', signature: '----' },
        clientExtensionResults: {},
      },
      return: '/admin/tokens',
    });
  });

  it('sends the user handle when the authenticator returns one', async () => {
    get.mockResolvedValue(assertion(bytes(1, 2, 3)));
    server();
    mount().button?.click();
    await vi.waitFor(() => {
      expect(assign).toHaveBeenCalled();
    });
    const finish = JSON.parse(
      (fetchMock.mock.calls[1] as [string, RequestInit])[1].body as string,
    ) as {
      credential: { response: Record<string, string> };
    };
    expect(finish.credential.response.userHandle).toBe('AQID');
  });

  it.each([
    ['a protocol-relative address', '//evil.example/x'],
    ['an absolute URL', 'https://evil.example/'],
    ['a script URL', 'javascript:alert(1)'],
    ['a relative word', 'settings'],
    ['a missing redirect', undefined],
    ['a number', 7],
  ])('does not follow %s from the server', async (_name, redirect) => {
    server(reply({ redirect }));
    const { button, note } = mount();
    button?.click();
    await vi.waitFor(() => {
      expect(note.hidden).toBe(false);
    });
    expect(assign).not.toHaveBeenCalled();
    expect(note.textContent).toBe(FAILURE);
    expect(button?.disabled).toBe(false);
  });

  it('shows the failure and lets the person try again when the ceremony is cancelled', async () => {
    get.mockRejectedValue(new DOMException('cancelled', 'NotAllowedError'));
    server();
    const { button, note } = mount();
    button?.click();
    expect(button?.disabled).toBe(true);
    await vi.waitFor(() => {
      expect(note.hidden).toBe(false);
    });
    expect(note.textContent).toBe(FAILURE);
    expect(button?.disabled).toBe(false);
    expect(assign).not.toHaveBeenCalled();
    expect(fetchMock).toHaveBeenCalledTimes(1);

    // A second try works and hides the message while it runs.
    get.mockResolvedValue(assertion());
    button?.click();
    expect(note.hidden).toBe(true);
    await vi.waitFor(() => {
      expect(assign).toHaveBeenCalledWith('/settings');
    });
  });

  it('shows the failure when the server refuses a step', async () => {
    for (const [start, finish] of [
      [reply({}, false), reply({ redirect: '/settings' })],
      [reply(START), reply({ error: 'forbidden' }, false)],
    ] as const) {
      fetchMock.mockReset();
      server(finish, start);
      const { button, note } = mount();
      button?.click();
      await vi.waitFor(() => {
        expect(note.hidden).toBe(false);
      });
      expect(note.textContent).toBe(FAILURE);
      expect(assign).not.toHaveBeenCalled();
    }
  });

  it('shows the failure when the network fails', async () => {
    fetchMock.mockRejectedValue(new TypeError('offline'));
    const { button, note } = mount();
    button?.click();
    await vi.waitFor(() => {
      expect(note.hidden).toBe(false);
    });
    expect(note.textContent).toBe(FAILURE);
    expect(button?.disabled).toBe(false);
  });
});
