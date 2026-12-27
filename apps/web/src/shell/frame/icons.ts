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

/**
 * View-bar icons by name: the ten modules' `icon` names (C16) and the shell routes' `staticData.icon`.
 * An unknown name has no icon (the title stands alone).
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

export function iconFor(name: string | undefined): LucideIcon | undefined {
  return name === undefined ? undefined : ICONS[name];
}
