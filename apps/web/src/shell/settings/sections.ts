/** The Settings sections the shell owns (ADR-0026 URL map), in menu order. */
export const SETTINGS_SECTIONS = [
  { id: 'profile', title: 'Profile' },
  { id: 'account', title: 'My account' },
  { id: 'appearance', title: 'Appearance' },
  { id: 'shortcuts', title: 'Shortcuts' },
  { id: 'notifications', title: 'Notifications' },
  { id: 'tokens', title: 'Tokens' },
  { id: 'sessions', title: 'Sessions' },
  { id: 'passkeys', title: 'Passkeys' },
  { id: 'connections', title: 'My connections' },
  { id: 'move', title: 'Move Wrapt' },
] as const;

export type SettingsSectionId = (typeof SETTINGS_SECTIONS)[number]['id'];
