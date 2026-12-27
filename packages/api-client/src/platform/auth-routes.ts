/**
 * The `/auth/*` routes `wrapt-identity` serves (`crates/platform/identity/src/web/mod.rs`).
 * They are browser navigations, not part of the OpenAPI document; a test keeps this list equal
 * to the Rust router.
 */
export const AUTH_ROUTES = [
  '/auth/login',
  '/auth/google',
  '/auth/callback',
  '/auth/logout',
  // The CLI's loopback login consent page (KR9, ADR-0009).
  '/auth/cli/authorize',
  // Desktop sign-in through the system browser (OS3g, ADR-0116, ADR-0009).
  '/auth/desktop/authorize',
  '/auth/desktop/token',
  '/auth/desktop/session',
  // The invite sign-in (OB1, ADR-0109): preview a link, start Google with it, retry after a refusal.
  '/auth/invite/preview',
  '/auth/invite/start',
  '/auth/invite/retry',
  // Password sign-in (OS6a, ADR-0120): sign in, step-up, request a reset link, complete a reset.
  '/auth/password/sign-in',
  '/auth/password/step-up',
  '/auth/password/reset-request',
  '/auth/password/reset',
  // Generic OpenID Connect providers (OS6b, ADR-0120): start and callback of one provider.
  '/auth/oidc/{slug}',
  '/auth/oidc/{slug}/callback',
  // Instance setup (OS6c): the one-time setup link's exchange, session and first admin.
  '/auth/setup/exchange',
  '/auth/setup/session',
  '/auth/setup/admin',
  // The local owner and the sign-in of this computer (OV1b): proven-local requests only.
  '/auth/setup/owner',
  '/auth/local/sign-in',
  // Sign-up modes and invites beyond Google (OS6d).
  '/auth/invite/accept',
  '/auth/invite/password',
  '/auth/signup/confirm',
  '/auth/signup/request',
  // Passkeys (OS6h): the sign-in, registration and step-up ceremonies.
  '/auth/passkey/authenticate/start',
  '/auth/passkey/authenticate/finish',
  '/auth/passkey/register/start',
  '/auth/passkey/register/finish',
  '/auth/passkey/step-up/start',
  '/auth/passkey/step-up/finish',
  // Magic-link sign-in (OS6i, ADR-0120): request a link, and the confirm page and its single POST.
  '/auth/magic-link/request',
  '/auth/magic-link/confirm',
  // The email-link step-up of a signed-in person, sent to their own address (OS6g-5).
  '/auth/magic-link/step-up',
  // The sign-in methods and sign-up mode the public pages render (OS6g).
  '/auth/options',
] as const;

/** One of `AUTH_ROUTES`. */
export type AuthRoute = (typeof AUTH_ROUTES)[number];
