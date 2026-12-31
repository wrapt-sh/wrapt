/// <reference types="vite/client" />

declare const __HARNESS_RELEASE__: string;

/**
 * True in the core build (`pnpm build:core`): a Wrapt without plugins. Used as it stands, never
 * through a constant of our own, so that the build drops what only a plugin needs.
 */
declare const __WRAPT_CORE__: boolean;
