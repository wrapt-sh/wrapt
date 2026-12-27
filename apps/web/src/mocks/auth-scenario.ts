/**
 * The mock's sign-in scenario key and the single-user rule, in a module with no imports, so the
 * mock state can read them without loading the auth handlers and everything they import (an import
 * cycle there breaks the order modules start in). `auth.ts` owns the scenarios and re-exports these.
 */

/** Where the mock keeps the chosen sign-in scenario (`localStorage`). */
export const MOCK_AUTH_KEY = 'wrapt.mock.auth';

/** The scenarios of a Wrapt set up as "Just me, on this computer" (OV1b): `local-owner`, `wizard-local`. */
export const LOCAL_SCENARIOS: readonly string[] = ['local-owner', 'wizard-local'];

/**
 * Whether the mock instance is in single-user mode (admin-menu-groups plan D4, D7): the
 * `local-owner` and `wizard-local` scenarios, also after the owner's account is created (that ends
 * local mode, not single-user mode). `InstanceView.single_user` and the owner's grants read it.
 */
export function mockSingleUser(): boolean {
  try {
    return LOCAL_SCENARIOS.includes(globalThis.localStorage.getItem(MOCK_AUTH_KEY) ?? '');
  } catch {
    return false;
  }
}
