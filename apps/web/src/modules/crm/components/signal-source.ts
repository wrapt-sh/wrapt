import { Activity, CircleDollarSign, FlaskConical, Globe, type LucideIcon } from 'lucide-react';
import type { SignalModule } from '../types';

/** The mockup's `SIG_ICON` and `SIG_LABEL` (`views.js`), with the revenue source added. */
export const SIGNAL_SOURCE: Record<SignalModule, { icon: LucideIcon; label: string }> = {
  web: { icon: Globe, label: 'Web' },
  product: { icon: Activity, label: 'Product' },
  revenue: { icon: CircleDollarSign, label: 'Revenue' },
  ab: { icon: FlaskConical, label: 'A/B' },
};
