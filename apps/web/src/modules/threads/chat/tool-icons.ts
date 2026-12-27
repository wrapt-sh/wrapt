import {
  Bot,
  Building2,
  CalendarDays,
  CheckSquare,
  FlaskConical,
  Globe,
  LineChart,
  NotebookText,
  Pencil,
  Plug,
  Search,
  SquareTerminal,
  Wallet,
  Wrench,
  FileText,
  BarChart3,
  type LucideIcon,
} from 'lucide-react';
import type { ToolFamily } from '../types';

/** The mockup's `SRC_ICON`: the Wrapt module a tool belongs to wins; else the tool family. */
const MODULE_ICON: Record<string, { icon: LucideIcon; label: string }> = {
  meetings: { icon: CalendarDays, label: 'Meetings' },
  notes: { icon: NotebookText, label: 'Notes' },
  tasks: { icon: CheckSquare, label: 'Tasks' },
  crm: { icon: Building2, label: 'CRM' },
  ab: { icon: FlaskConical, label: 'A/B tests' },
  web: { icon: BarChart3, label: 'Web analytics' },
  product: { icon: LineChart, label: 'Product analytics' },
  revenue: { icon: Wallet, label: 'Revenue' },
};

const FAMILY_ICON: Record<ToolFamily, { icon: LucideIcon; label: string }> = {
  shell: { icon: SquareTerminal, label: 'Shell' },
  edit: { icon: Pencil, label: 'Edit' },
  read: { icon: FileText, label: 'Read' },
  search: { icon: Search, label: 'Search' },
  mcp: { icon: Plug, label: 'MCP' },
  web: { icon: Globe, label: 'Web' },
  subagent: { icon: Bot, label: 'Subagent' },
  other: { icon: Wrench, label: 'Tool' },
};

/** The icon and the short source label of a tool card. */
export function toolSource(
  family: ToolFamily,
  module: string | undefined,
): { icon: LucideIcon; label: string } {
  return (module ? MODULE_ICON[module] : undefined) ?? FAMILY_ICON[family];
}
