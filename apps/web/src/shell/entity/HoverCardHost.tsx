import { parseRef } from '@wrapt/api-client/refs';
import { Tooltip, TooltipContent, TooltipTrigger } from '@wrapt/ui';
import { Suspense, use, type ReactElement, type ReactNode } from 'react';
import { isContactRef } from '../directory/contact-home';
import { useCrmOn } from '../directory/use-crm-on';
import { isModuleVisible } from '../gating';
import { useRefPluginOff } from '../plugins/ref-plugins';
import { ShellServicesContext } from '../services-context';

/** The wait before a card opens on hover or focus, so a pointer passing over a chip shows nothing. */
export const HOVER_CARD_DELAY_MS = 400;

/** The card of a contact is the CRM's. The core has neither. */
const useContactCardOn = __WRAPT_CORE__
  ? () => true
  : (refId: string) => useCrmOn(isContactRef(refId));

export interface HoverCardHostProps {
  /** The ref the link points to, for example `B-12`. */
  refId: string;
  /** Builds the anchor element around the given content. */
  anchor: (content: ReactNode) => ReactElement;
  children: ReactNode;
}

/**
 * Renders the module ref spec's `HoverCard` slot when the pointer rests on the anchor or it has
 * focus (SHL-FR-20). The anchor itself is unchanged. A ref whose spec has no `HoverCard`, an
 * unknown or external ref, a module the viewer cannot see, a ref whose plugin is not enabled (MET
 * with Product Analytics off, PL7), a contact while the CRM, whose card it is, is off, or a tree
 * without shell services gets the bare anchor and nothing else: no wrapper, no listener. The card
 * reads the entity as the viewer; what the viewer may not read is the module component's to
 * withhold.
 */
export function HoverCardHost({ refId, anchor, children }: HoverCardHostProps) {
  const services = use(ShellServicesContext);
  const refPluginOff = useRefPluginOff(refId);
  const contactCardOn = useContactCardOn(refId);
  const pluginOff = refPluginOff || !contactCardOn;
  const parsed = parseRef(refId);
  const prefix = parsed.ok && parsed.value.type === 'key' ? parsed.value.prefix : undefined;
  const spec = services && prefix ? services.registry.refSpecFor(prefix) : undefined;
  const HoverCard = spec?.HoverCard;
  const owner =
    services && prefix
      ? services.registry.modules.find((m) => m.refs?.some((r) => r.prefix === prefix))
      : undefined;
  const visible =
    services !== null &&
    (owner === undefined ||
      isModuleVisible(owner, { role: services.user.role, features: services.features }));
  if (!HoverCard || !services || !visible || !parsed.ok || pluginOff) {
    return anchor(children);
  }
  return (
    <Tooltip>
      <TooltipTrigger delay={HOVER_CARD_DELAY_MS} render={anchor(children)}>
        {children}
      </TooltipTrigger>
      <TooltipContent
        side="bottom"
        align="start"
        data-slot="hover-card"
        className="w-72 px-3 py-2.5 text-base"
      >
        <Suspense fallback={<p className="text-sm text-fg-2">Loading…</p>}>
          <HoverCard refId={refId} />
        </Suspense>
      </TooltipContent>
    </Tooltip>
  );
}
