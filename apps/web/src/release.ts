/** Release id injected by Vite's `define`; 'dev' when the define is absent. */
export const release: string =
  typeof __HARNESS_RELEASE__ === 'string' ? __HARNESS_RELEASE__ : 'dev';
