/**
 * The browser side of a WebAuthn ceremony (OS6h, ADR-0120 section 3). The server speaks the
 * `webauthn-rs` JSON: binary fields are base64url strings. This module turns that JSON into the
 * input `navigator.credentials.create` and `get` take, and the resulting credential back into the
 * JSON the finish routes read. It never logs or shows a credential or a challenge.
 */

/** Passkeys need a secure context (HTTPS or localhost) and a browser that has the API. */
export function passkeysAvailable(): boolean {
  return window.isSecureContext && 'PublicKeyCredential' in window;
}

const ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_';

/** Bytes to base64url, no padding. */
export function bufferToBase64url(source: ArrayBuffer | ArrayBufferView): string {
  const bytes =
    source instanceof ArrayBuffer
      ? new Uint8Array(source)
      : new Uint8Array(source.buffer, source.byteOffset, source.byteLength);
  let out = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const a = bytes[i] ?? 0;
    const b = bytes[i + 1] ?? 0;
    const c = bytes[i + 2] ?? 0;
    const triple = (a << 16) | (b << 8) | c;
    out += ALPHABET.charAt((triple >> 18) & 63) + ALPHABET.charAt((triple >> 12) & 63);
    if (i + 1 < bytes.length) out += ALPHABET.charAt((triple >> 6) & 63);
    if (i + 2 < bytes.length) out += ALPHABET.charAt(triple & 63);
  }
  return out;
}

/** base64url (or base64, padded or not) to bytes. Throws on a character outside the alphabet. */
export function base64urlToBuffer(text: string): ArrayBuffer {
  const clean = text.replace(/=+$/, '').replace(/\+/g, '-').replace(/\//g, '_');
  const length = Math.floor((clean.length * 6) / 8);
  const buffer = new ArrayBuffer(length);
  const bytes = new Uint8Array(buffer);
  let acc = 0;
  let bits = 0;
  let at = 0;
  for (const char of clean) {
    const value = ALPHABET.indexOf(char);
    if (value < 0) throw new Error('not base64url');
    acc = (acc << 6) | value;
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      bytes[at] = (acc >> bits) & 255;
      at += 1;
      acc &= (1 << bits) - 1;
    }
  }
  return buffer;
}

interface DescriptorJson {
  type: 'public-key';
  id: string;
  transports?: AuthenticatorTransport[] | null;
}

/** `CreationChallengeResponse` as the server serialises it. */
export interface CreationOptionsJson {
  publicKey: {
    rp: { id?: string | null; name: string };
    user: { id: string; name: string; displayName: string };
    challenge: string;
    pubKeyCredParams: PublicKeyCredentialParameters[];
    timeout?: number | null;
    excludeCredentials?: DescriptorJson[] | null;
    authenticatorSelection?: AuthenticatorSelectionCriteria | null;
    attestation?: AttestationConveyancePreference | null;
    extensions?: AuthenticationExtensionsClientInputs | null;
  };
}

/** `RequestChallengeResponse` as the server serialises it. */
export interface RequestOptionsJson {
  publicKey: {
    challenge: string;
    timeout?: number | null;
    rpId?: string | null;
    allowCredentials?: DescriptorJson[] | null;
    userVerification?: UserVerificationRequirement | null;
    extensions?: AuthenticationExtensionsClientInputs | null;
  };
  /** Dropped: the page runs the ceremony from a button, never as a conditional prompt. */
  mediation?: unknown;
}

function descriptor(item: DescriptorJson): PublicKeyCredentialDescriptor {
  return {
    type: item.type,
    id: base64urlToBuffer(item.id),
    ...(item.transports ? { transports: item.transports } : {}),
  };
}

/** Server creation options to the input of `navigator.credentials.create`. */
export function toCreationOptions(json: CreationOptionsJson): CredentialCreationOptions {
  const pk = json.publicKey;
  const publicKey: PublicKeyCredentialCreationOptions = {
    rp: { name: pk.rp.name, ...(pk.rp.id ? { id: pk.rp.id } : {}) },
    user: {
      id: base64urlToBuffer(pk.user.id),
      name: pk.user.name,
      displayName: pk.user.displayName,
    },
    challenge: base64urlToBuffer(pk.challenge),
    pubKeyCredParams: pk.pubKeyCredParams,
    ...(pk.timeout == null ? {} : { timeout: pk.timeout }),
    ...(pk.excludeCredentials ? { excludeCredentials: pk.excludeCredentials.map(descriptor) } : {}),
    ...(pk.authenticatorSelection ? { authenticatorSelection: pk.authenticatorSelection } : {}),
    ...(pk.attestation ? { attestation: pk.attestation } : {}),
    ...(pk.extensions ? { extensions: pk.extensions } : {}),
  };
  return { publicKey };
}

/** Server request options to the input of `navigator.credentials.get`; `mediation` is dropped. */
export function toRequestOptions(json: RequestOptionsJson): CredentialRequestOptions {
  const pk = json.publicKey;
  const publicKey: PublicKeyCredentialRequestOptions = {
    challenge: base64urlToBuffer(pk.challenge),
    ...(pk.timeout == null ? {} : { timeout: pk.timeout }),
    ...(pk.rpId ? { rpId: pk.rpId } : {}),
    ...(pk.allowCredentials ? { allowCredentials: pk.allowCredentials.map(descriptor) } : {}),
    ...(pk.userVerification ? { userVerification: pk.userVerification } : {}),
    ...(pk.extensions ? { extensions: pk.extensions } : {}),
  };
  return { publicKey };
}

/** The JSON of a new credential, as the register finish route reads it. */
export interface RegistrationJson {
  id: string;
  rawId: string;
  type: string;
  response: { clientDataJSON: string; attestationObject: string; transports?: string[] };
  clientExtensionResults: Record<string, unknown>;
}

/** The JSON of an assertion, as the sign-in and step-up finish routes read it. */
export interface AssertionJson {
  id: string;
  rawId: string;
  type: string;
  response: {
    clientDataJSON: string;
    authenticatorData: string;
    signature: string;
    userHandle?: string;
  };
  clientExtensionResults: Record<string, unknown>;
}

/** Why a ceremony ended without a credential. */
export type CeremonyFailure = 'cancelled' | 'unsupported' | 'failed';

export class CeremonyError extends Error {
  readonly failure: CeremonyFailure;
  constructor(failure: CeremonyFailure) {
    super(failure);
    this.name = 'CeremonyError';
    this.failure = failure;
  }
}

/** A refused or dismissed browser prompt is `NotAllowedError` (also `AbortError`). */
function failureOf(error: unknown): CeremonyFailure {
  if (error instanceof DOMException) {
    if (error.name === 'NotAllowedError' || error.name === 'AbortError') return 'cancelled';
    if (error.name === 'NotSupportedError' || error.name === 'SecurityError') return 'unsupported';
  }
  return 'failed';
}

function isPublicKeyCredential(value: Credential | null): value is PublicKeyCredential {
  return value !== null && 'rawId' in value && 'response' in value;
}

function results(credential: PublicKeyCredential): Record<string, unknown> {
  return { ...credential.getClientExtensionResults() };
}

/** `navigator.credentials.create` with the server's options. */
export async function createPasskey(json: CreationOptionsJson): Promise<RegistrationJson> {
  if (!passkeysAvailable()) throw new CeremonyError('unsupported');
  let credential: Credential | null;
  try {
    credential = await navigator.credentials.create(toCreationOptions(json));
  } catch (error) {
    throw new CeremonyError(failureOf(error));
  }
  if (!isPublicKeyCredential(credential)) throw new CeremonyError('failed');
  const response = credential.response as AuthenticatorAttestationResponse;
  const transports = 'getTransports' in response ? response.getTransports() : undefined;
  return {
    id: credential.id,
    rawId: bufferToBase64url(credential.rawId),
    type: credential.type,
    response: {
      clientDataJSON: bufferToBase64url(response.clientDataJSON),
      attestationObject: bufferToBase64url(response.attestationObject),
      ...(transports && transports.length > 0 ? { transports } : {}),
    },
    clientExtensionResults: results(credential),
  };
}

/** `navigator.credentials.get` with the server's options (no conditional mediation). */
export async function getPasskey(json: RequestOptionsJson): Promise<AssertionJson> {
  if (!passkeysAvailable()) throw new CeremonyError('unsupported');
  let credential: Credential | null;
  try {
    credential = await navigator.credentials.get(toRequestOptions(json));
  } catch (error) {
    throw new CeremonyError(failureOf(error));
  }
  if (!isPublicKeyCredential(credential)) throw new CeremonyError('failed');
  const response = credential.response as AuthenticatorAssertionResponse;
  return {
    id: credential.id,
    rawId: bufferToBase64url(credential.rawId),
    type: credential.type,
    response: {
      clientDataJSON: bufferToBase64url(response.clientDataJSON),
      authenticatorData: bufferToBase64url(response.authenticatorData),
      signature: bufferToBase64url(response.signature),
      ...(response.userHandle ? { userHandle: bufferToBase64url(response.userHandle) } : {}),
    },
    clientExtensionResults: results(credential),
  };
}
