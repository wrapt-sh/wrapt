/**
 * Platform DTOs (plan D1, D24): what the SPA reads from `GET /api/v1/bootstrap`, `/me`,
 * `/me/sessions`, `/me/tokens` and `/admin/users`. They are the generated
 * `components['schemas']` types of the server's OpenAPI document under UI2's names, so the
 * callers did not change. `Preferences` and the bootstrap `preferences` member come from the
 * shell module (ADR-0090, SV8a) like the rest.
 */
import type { components } from '../generated/schema.ts';

type Schemas = components['schemas'];

export type Role = Schemas['Role'];
export type DataClass = Schemas['DataClass'];
export type SignInMethod = Schemas['SignInMethod'];
export type UserView = Schemas['UserView'];
export type Bootstrap = Schemas['Bootstrap'];
export type Me = Schemas['Me'];
export type SessionSummary = Schemas['SessionSummary'];
export type PatSummary = Schemas['PatSummary'];
export type PatCreate = Schemas['PatCreate'];
export type CreatedPat = Schemas['CreatedPat'];
export type AdminUser = Schemas['AdminUser'];
/** A colleague's minimal directory profile. */
export type UserSummary = Schemas['UserSummary'];
/** A page of visible people, with a cursor bound to the search filters. */
export type UserSummaryPage = Schemas['UserSummaryPage'];
/** Visible people returned by a batch lookup, once each, ids first then handles. */
export type UserSummaryList = Schemas['UserSummaryList'];
export type AdminUserPatch = Schemas['AdminUserPatch'];
/** One active data-class grant to a person (`GET /api/v1/admin/grants`). */
export type AdminGrant = Schemas['AdminGrant'];
export type AdminGrantList = Schemas['AdminGrantList'];
export type AdminGrantCreate = Schemas['AdminGrantCreate'];
export type AdminGrantPatch = Schemas['AdminGrantPatch'];
/** `GET /api/v1/refs/{ref}` (ADR-0008); the shell maps it to its own `ResolvedRef`. */
export type ResolvedRefDto = Schemas['ResolvedRef'];
/** `GET /api/v1/search` (ADR-0011); the shell maps it to its own `SearchResponse`. */
export type SearchResultsDto = Schemas['SearchResults'];

/** Per-user preferences kept on the server (`GET /api/v1/me/preferences`). */
export type Preferences = Schemas['Preferences'];
/** The merge-patch body of `PATCH /api/v1/me/preferences`. */
export type PreferencesPatchBody = Schemas['PreferencesPatchBody'];
/** One recent item of the person (`GET /api/v1/me/visits`, home-launchpad HL1). */
export type Visit = Schemas['Visit'];
/** The person's recent items, newest first. */
export type VisitList = Schemas['VisitList'];

/** A page of items with a keyset cursor (ADR-0004). */
export interface Page<T> {
  items: T[];
  next_cursor: string | null;
}

// OV5d (ADR-0125 section 7): the first-invite checklist.
export type FirstInviteChecklist = Schemas['FirstInviteChecklist'];
export type FirstInviteItem = Schemas['FirstInviteItem'];
export type FirstInviteItemId = Schemas['FirstInviteItemId'];
export type FirstInviteItemState = Schemas['FirstInviteItemState'];
export type FirstInviteLink = Schemas['FirstInviteLink'];
export type FirstInviteRunner = Schemas['FirstInviteRunner'];
export type FirstInvitePhase = Schemas['FirstInvitePhase'];
