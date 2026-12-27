import { refUrl } from '@wrapt/api-client/refs';
import { useRouter } from '@tanstack/react-router';
import type { ComponentProps, MouseEvent } from 'react';
import { usePeek } from '../peek/usePeek';
import { useRefPluginOff } from '../plugins/ref-plugins';
import { HoverCardHost } from './HoverCardHost';

export interface EntityLinkProps extends Omit<ComponentProps<'a'>, 'href' | 'ref'> {
  /** The ref text, for example `T-205` or `L-3/run-42`. */
  refId: string;
}

/**
 * A link to an entity (SHL-FR-20): `<a href="/r/<ref>">` with ADR-0026's click semantics.
 *
 * | Gesture | Result |
 * |---|---|
 * | plain click, Enter | peek (`preventDefault`); the link is the invoker that gets focus back |
 * | Cmd/Ctrl-click, Alt-click, middle-click | native (new tab, download); the shell does nothing |
 * | Shift-click | the full page, `/r/<ref>` |
 *
 * Inside an open peek a plain click replaces the peek (the history rules of `usePeek`). Hovering or
 * focusing the link shows the module's hover card, when its ref spec has one (`HoverCardHost`).
 */
export function EntityLink({ refId, onClick, children, ...anchor }: EntityLinkProps) {
  const router = useRouter();
  const peek = usePeek();
  const href = refUrl(refId);
  // The ref belongs to a plugin that is not enabled (MET with Product Analytics off, PL7): text.
  const pluginOff = useRefPluginOff(refId);

  const handleClick = (event: MouseEvent<HTMLAnchorElement>) => {
    onClick?.(event);
    if (event.defaultPrevented) return;
    // Anything but the primary button, or with Cmd/Ctrl/Alt held, is the browser's.
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.altKey) return;
    event.preventDefault();
    if (event.shiftKey) {
      void router.navigate({ href } as never);
      return;
    }
    void peek.open(refId, { invoker: event.currentTarget });
  };

  if (pluginOff) {
    const { className, style, title } = anchor;
    return (
      <span data-ref={refId} className={className} style={style} title={title}>
        {children}
      </span>
    );
  }

  return (
    <HoverCardHost
      refId={refId}
      anchor={(content) => (
        <a {...anchor} href={href} data-ref={refId} onClick={handleClick}>
          {content}
        </a>
      )}
    >
      {children}
    </HoverCardHost>
  );
}
