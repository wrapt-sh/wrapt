import { useRouteContext } from '@tanstack/react-router';

/** Fall back to the browser only when both profile settings are absent. */
function profileZone(preference: string | null | undefined, identity: string | null | undefined) {
  return preference ?? identity ?? Intl.DateTimeFormat().resolvedOptions().timeZone;
}

/** The root context carries the same bootstrap as ShellServices, through the module boundary. */
export function useViewerZone(): string {
  const {
    shell: { bootstrap },
  } = useRouteContext({ from: '__root__' });
  return profileZone(bootstrap.preferences.time_zone, bootstrap.user.timezone);
}
