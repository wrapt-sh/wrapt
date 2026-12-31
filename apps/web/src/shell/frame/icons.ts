import {
  Activity,
  CircleDollarSign,
  FileText,
  FlaskConical,
  Globe,
  House,
  Inbox,
  Link2,
  ListChecks,
  Megaphone,
  PanelsTopLeft,
  Repeat,
  Search,
  Settings,
  Shield,
  Terminal,
  Users,
  Video,
  type LucideIcon,
} from 'lucide-react';
import type { ModuleManifest } from '../sdk/manifest';

/**
 * View-bar icons by name: the ten modules' `icon` names (C16) and the shell routes' `staticData.icon`.
 * A plugin may bring its own icon under another name; a name that nobody knows has no icon (the
 * title stands alone).
 */
const ICONS: Readonly<Record<string, LucideIcon>> = {
  home: House,
  tasks: ListChecks,
  meetings: Video,
  threads: Terminal,
  loops: Repeat,
  notes: FileText,
  boards: PanelsTopLeft,
  web: Globe,
  // The mockup's product icon is a pulse line (`mockup/app.js`).
  product: Activity,
  revenue: CircleDollarSign,
  ab: FlaskConical,
  crm: Users,
  campaigns: Megaphone,
  inbox: Inbox,
  search: Search,
  settings: Settings,
  admin: Shield,
  link: Link2,
};

/** The icons that plugins bring (`ModuleManifest.Icon`), by the name in the manifest. */
const own = new Map<string, LucideIcon>();

/** Makes the modules' own icons known. A name of the app's list keeps the app's icon. */
export function setModuleIcons(modules: readonly Pick<ModuleManifest, 'icon' | 'Icon'>[]): void {
  own.clear();
  for (const { icon, Icon } of modules) {
    if (Icon && !own.has(icon)) own.set(icon, Icon as LucideIcon);
  }
}

export function iconFor(name: string | undefined): LucideIcon | undefined {
  if (name === undefined) return undefined;
  return Object.hasOwn(ICONS, name) ? ICONS[name] : own.get(name);
}
