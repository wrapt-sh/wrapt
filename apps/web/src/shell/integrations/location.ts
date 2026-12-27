/** Leaves the SPA for the provider's consent screen; a function so tests and stories can stub it. */
export type Redirect = (url: string) => void;

export const assignLocation: Redirect = (url) => {
  window.location.assign(url);
};
