/**
 * A fake browser WebAuthn for tests and stories (fictional bytes, no authenticator): installs a
 * secure context, `PublicKeyCredential` and `navigator.credentials`. Never a real ceremony.
 */

export function bytesOf(...values: number[]): ArrayBuffer {
  const buffer = new ArrayBuffer(values.length);
  new Uint8Array(buffer).set(values);
  return buffer;
}

interface FakeBase {
  id: string;
  rawId: ArrayBuffer;
  type: 'public-key';
  getClientExtensionResults: () => Record<string, unknown>;
}

/** What `credentials.create` resolves with. */
export function fakeAttestation(): Credential {
  const credential: FakeBase & { response: Record<string, unknown> } = {
    id: 'AQID',
    rawId: bytesOf(1, 2, 3),
    type: 'public-key',
    response: {
      clientDataJSON: bytesOf(10, 11),
      attestationObject: bytesOf(20, 21, 22),
      getTransports: () => ['internal'],
    },
    getClientExtensionResults: () => ({ credProps: { rk: true } }),
  };
  return credential;
}

/** What `credentials.get` resolves with. */
export function fakeAssertion(): Credential {
  const credential: FakeBase & { response: Record<string, unknown> } = {
    id: 'BAUG',
    rawId: bytesOf(4, 5, 6),
    type: 'public-key',
    response: {
      clientDataJSON: bytesOf(30),
      authenticatorData: bytesOf(40, 41),
      signature: bytesOf(50, 51, 52),
      userHandle: bytesOf(60),
    },
    getClientExtensionResults: () => ({}),
  };
  return credential;
}

export interface FakeWebAuthn {
  create: (options?: CredentialCreationOptions) => Promise<Credential | null>;
  get: (options?: CredentialRequestOptions) => Promise<Credential | null>;
}

/** A browser prompt the person dismissed or the device refused. */
export function notAllowed(): DOMException {
  return new DOMException('The operation was not allowed.', 'NotAllowedError');
}

function define(target: object, key: string, value: unknown): () => void {
  const had = Object.getOwnPropertyDescriptor(target, key);
  Object.defineProperty(target, key, { value, configurable: true, writable: true });
  return () => {
    if (had) Object.defineProperty(target, key, had);
    else Reflect.deleteProperty(target, key);
  };
}

/**
 * Installs the fake. `secure: false` is a page over plain HTTP; `api: false` a browser without
 * `PublicKeyCredential`. Returns the undo function.
 */
export function installWebAuthn(
  fake: FakeWebAuthn,
  { secure = true, api = true }: { secure?: boolean; api?: boolean } = {},
): () => void {
  const undo = [define(window, 'isSecureContext', secure), define(navigator, 'credentials', fake)];
  if (api)
    undo.push(
      define(
        window,
        'PublicKeyCredential',
        class PublicKeyCredential {
          readonly fake = true;
        },
      ),
    );
  else Reflect.deleteProperty(window, 'PublicKeyCredential');
  return () => {
    for (const fn of undo.reverse()) fn();
  };
}
