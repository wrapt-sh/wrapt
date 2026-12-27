/**
 * Onboarding DTOs (ADR-0109): invites, the first-run checklist and the onboarding block of
 * `bootstrap`, `me` and the admin user list. They are the generated `components['schemas']`
 * types of OB1's contract under the names the web app uses. `Bootstrap`, `Me` and `AdminUser`
 * (`types.ts`) carry the `onboarding` member themselves.
 *
 * The `/auth/invite/*` endpoints are not in the OpenAPI document (they are `AUTH_ROUTES`, the
 * unauthenticated sign-in pages' own calls), so their bodies are written here.
 */
import type { components } from '../generated/schema.ts';
import type { Role } from './types.ts';

type Schemas = components['schemas'];

/** `pending` is gated; `done` is through; `not_required` is a guest or bootstrap admin. Nobody can skip onboarding. */
export type OnboardingState = Schemas['AdminOnboardingState'];
/** A person named on a row, never a raw id on screen. */
export type OnboardingPersonRef = Schemas['InvitePerson'];
/** The `onboarding` member of `GET /api/v1/bootstrap` and `GET /api/v1/me`. */
export type OnboardingBlock = Schemas['OnboardingStateBlock'];
/** The `onboarding` member of an `AdminUser` row. */
export type AdminOnboarding = Schemas['AdminUserOnboarding'];

export type InviteState = Schemas['InviteViewState'];
export type InviteRevokeReason = Schemas['InviteViewRevokeReason'];
export type InviteDelivery = Schemas['InviteViewDelivery'];
export type InviteView = Schemas['InviteView'];
/** `GET /api/v1/admin/invites`, with `email_enabled`. */
export type InviteList = Schemas['InvitePage'];
export type CreateInviteBody = Schemas['CreateInviteBody'];
/** The outcomes of one address, in the order of ADR-0109 section 2. */
export type InviteOutcome = Schemas['CreateInviteOutcome'];
export type InviteEmailStatus = Schemas['InviteEmailStatus'];
export type CreateInviteResult = Schemas['CreateInviteResult'];
export type CreateInviteResponse = Schemas['CreateInviteResponse'];
export type ResendInviteBody = Schemas['ResendInviteBody'];
export type ResendInviteResponse = Schemas['ResendInviteResponse'];

/** `google`, `granola`, `github`; an installed plugin may add more. */
export type OnboardingStepId = string;
/** `granola` is `todo | done`; the rest are `todo | connected | needs_reconnect | unavailable`. */
export type OnboardingStepStatus = Schemas['OnboardingStepStatus'];
export type OnboardingStep = Schemas['OnboardingStepView'];
export type OnboardingView = Schemas['OnboardingView'];
export type OnboardingTickBody = Schemas['OnboardingTickBody'];

/** `POST /auth/invite/preview` (the state of the token and who invited). */
export interface InvitePreview {
  state: InviteState;
  email: string;
  role: Role;
  invited_by_name: string;
  expires_at: string;
}
export interface InvitePreviewBody {
  token: string;
}

/** `POST /auth/invite/start`: a token, or `{}` for a retry from the cookie. */
export interface InviteStartBody {
  token?: string;
}
export interface InviteStartResponse {
  authorization_url: string;
}

/** `GET /auth/invite/retry`, from the retry cookie. */
export interface InviteRetry {
  state: InviteState;
  email: string;
  role: Role;
  invited_by_name: string;
}

/** The `409 onboarding_incomplete` extension. */
export interface OnboardingIncompleteExtension {
  missing: OnboardingStepId[];
}
