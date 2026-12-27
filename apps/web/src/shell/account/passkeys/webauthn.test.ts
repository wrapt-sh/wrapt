import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  bytesOf,
  fakeAssertion,
  fakeAttestation,
  installWebAuthn,
  notAllowed,
} from './fake-webauthn';
import {
  base64urlToBuffer,
  bufferToBase64url,
  CeremonyError,
  createPasskey,
  getPasskey,
  passkeysAvailable,
  toCreationOptions,
  toRequestOptions,
  type CreationOptionsJson,
  type RequestOptionsJson,
} from './webauthn';

const undo: (() => void)[] = [];
afterEach(() => {
  for (const fn of undo.splice(0)) fn();
});

const array = (buffer: ArrayBuffer) => [...new Uint8Array(buffer)];

describe('base64url helpers', () => {
  it.each([
    [[], ''],
    [[0xfb], '-w'],
    [[0xff, 0xfe], '__4'],
    [[1, 2, 3], 'AQID'],
    [[1, 2, 3, 4], 'AQIDBA'],
    [[0xfb, 0xef, 0xbe], '----'],
  ])('round-trips %j as %s', (input, text) => {
    expect(bufferToBase64url(bytesOf(...input))).toBe(text);
    expect(array(base64urlToBuffer(text))).toEqual(input);
  });

  it('reads standard base64 with padding too', () => {
    expect(array(base64urlToBuffer('AQIDBA=='))).toEqual([1, 2, 3, 4]);
    expect(array(base64urlToBuffer('+/8='))).toEqual([0xfb, 0xff]);
  });

  it('encodes a view with an offset, not the whole buffer', () => {
    const view = new Uint8Array(bytesOf(9, 1, 2, 3, 9)).subarray(1, 4);
    expect(bufferToBase64url(view)).toBe('AQID');
  });

  it('refuses a character outside the alphabet', () => {
    expect(() => base64urlToBuffer('AQ!D')).toThrow();
  });
});

describe('option conversion', () => {
  const creation: CreationOptionsJson = {
    publicKey: {
      rp: { id: 'wrapt.example', name: 'Wrapt' },
      user: { id: 'AQID', name: 'maya@wrapt.example', displayName: 'Maya Lind' },
      challenge: 'BAUG',
      pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
      excludeCredentials: [{ type: 'public-key', id: 'BwgJ', transports: ['internal'] }],
      authenticatorSelection: { residentKey: 'required', userVerification: 'preferred' },
      timeout: null,
    },
  };

  it('turns the creation options binary fields into buffers and drops nulls', () => {
    const { publicKey } = toCreationOptions(creation);
    expect(array(publicKey?.challenge as ArrayBuffer)).toEqual([4, 5, 6]);
    expect(array(publicKey?.user.id as ArrayBuffer)).toEqual([1, 2, 3]);
    expect(array(publicKey?.excludeCredentials?.[0]?.id as ArrayBuffer)).toEqual([7, 8, 9]);
    expect(publicKey?.excludeCredentials?.[0]?.transports).toEqual(['internal']);
    expect(publicKey?.authenticatorSelection?.residentKey).toBe('required');
    expect(publicKey).not.toHaveProperty('timeout');
  });

  it('turns the request options into buffers and strips mediation', () => {
    const request: RequestOptionsJson = {
      publicKey: {
        challenge: 'BAUG',
        rpId: 'wrapt.example',
        allowCredentials: [{ type: 'public-key', id: 'AQID' }],
        userVerification: 'preferred',
      },
      mediation: 'conditional',
    };
    const options = toRequestOptions(request);
    expect(options).not.toHaveProperty('mediation');
    expect(array(options.publicKey?.challenge as ArrayBuffer)).toEqual([4, 5, 6]);
    expect(array(options.publicKey?.allowCredentials?.[0]?.id as ArrayBuffer)).toEqual([1, 2, 3]);
    expect(options.publicKey?.rpId).toBe('wrapt.example');
  });
});

describe('passkeysAvailable', () => {
  const none = { create: () => Promise.resolve(null), get: () => Promise.resolve(null) };

  it('needs a secure context and PublicKeyCredential', () => {
    undo.push(installWebAuthn(none));
    expect(passkeysAvailable()).toBe(true);
  });

  it('is false over plain HTTP', () => {
    undo.push(installWebAuthn(none, { secure: false }));
    expect(passkeysAvailable()).toBe(false);
  });

  it('is false without PublicKeyCredential', () => {
    undo.push(installWebAuthn(none, { api: false }));
    expect(passkeysAvailable()).toBe(false);
  });
});

describe('createPasskey and getPasskey', () => {
  const creation: CreationOptionsJson = {
    publicKey: {
      rp: { name: 'Wrapt' },
      user: { id: 'AQID', name: 'maya@wrapt.example', displayName: 'Maya Lind' },
      challenge: 'BAUG',
      pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
    },
  };
  const request: RequestOptionsJson = { publicKey: { challenge: 'BAUG' } };

  it('returns the registration JSON the server reads', async () => {
    undo.push(installWebAuthn({ create: () => Promise.resolve(fakeAttestation()), get: vi.fn() }));
    expect(await createPasskey(creation)).toEqual({
      id: 'AQID',
      rawId: 'AQID',
      type: 'public-key',
      response: { clientDataJSON: 'Cgs', attestationObject: 'FBUW', transports: ['internal'] },
      clientExtensionResults: { credProps: { rk: true } },
    });
  });

  it('returns the assertion JSON the server reads', async () => {
    undo.push(installWebAuthn({ create: vi.fn(), get: () => Promise.resolve(fakeAssertion()) }));
    expect(await getPasskey(request)).toEqual({
      id: 'BAUG',
      rawId: 'BAUG',
      type: 'public-key',
      response: {
        clientDataJSON: 'Hg',
        authenticatorData: 'KCk',
        signature: 'MjM0',
        userHandle: 'PA',
      },
      clientExtensionResults: {},
    });
  });

  it('names a dismissed prompt as cancelled', async () => {
    undo.push(installWebAuthn({ create: () => Promise.reject(notAllowed()), get: vi.fn() }));
    await expect(createPasskey(creation)).rejects.toMatchObject({
      name: 'CeremonyError',
      failure: 'cancelled',
    });
  });

  it('names any other failure as failed, and a missing API as unsupported', async () => {
    undo.push(installWebAuthn({ create: vi.fn(), get: () => Promise.reject(new Error('boom')) }));
    await expect(getPasskey(request)).rejects.toMatchObject({ failure: 'failed' });
    for (const fn of undo.splice(0)) fn();
    undo.push(installWebAuthn({ create: vi.fn(), get: vi.fn() }, { secure: false }));
    await expect(getPasskey(request)).rejects.toBeInstanceOf(CeremonyError);
    await expect(getPasskey(request)).rejects.toMatchObject({ failure: 'unsupported' });
  });
});
