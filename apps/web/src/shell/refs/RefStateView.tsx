import { Button } from '@wrapt/ui';
import { use } from 'react';
import { ButtonLink } from '../frame/ButtonLink';
import { ShellServicesContext } from '../services';
import type { ResolvedRef } from './types';

export interface RefStateViewProps {
  resolved: ResolvedRef;
  /** The heading level; the view bar owns the page's `h1`, so the default is 2. */
  level?: 1 | 2 | 3;
  /**
   * Omit the heading (and the "Go to Home" button) because the caller shows the same headline
   * itself, as the peek drawer does in its title. The body text and the actions stay.
   */
  headless?: boolean;
}

/** The names of modules only the server has: a contact the CRM does not open is the Directory's. */
const SERVER_MODULES: Readonly<Record<string, string>> = { directory: 'Contacts' };

/**
 * Renders ADR-0008's resolve states exactly as PRD-00 SHL-FR-21 asks, for `/r/`, the placeholder
 * peek and the palette's exact-ref row:
 *
 * - `restricted`: "C-41 · no access" (key, module and kind), a "Request access" button, no title;
 * - `deleted`: "T-12 · deleted", with "Restore" only when the response allows it;
 * - `unavailable` (and every unparsable ref): "Not found", the same words for a private and a
 *   nonexistent entity, so nothing about the ask is echoed;
 * - `active` and `archived` (reached when the entity has no page to open): its title and key.
 *
 * Request access and Restore are disabled until their flows exist.
 */
export function RefStateView({ resolved, level = 2, headless = false }: RefStateViewProps) {
  const services = use(ShellServicesContext);
  const Heading = `h${level.toString()}` as 'h1' | 'h2' | 'h3';
  const module = resolved.module
    ? (services?.registry.get(resolved.module)?.label ??
      SERVER_MODULES[resolved.module] ??
      resolved.module)
    : null;
  const kind = [module, resolved.entity_type].filter(Boolean).join(' · ');

  switch (resolved.state) {
    case 'restricted':
      return (
        <section
          {...(headless ? {} : { 'aria-labelledby': 'ref-state-heading' })}
          className="flex flex-col items-start gap-3 p-6"
        >
          {!headless && (
            <Heading id="ref-state-heading" className="text-xl font-semibold">
              {resolved.ref} · no access
            </Heading>
          )}
          {kind && <p className="text-md text-fg-2">{kind}</p>}
          <p className="text-md text-fg-2">You can see that this exists, but not what it says.</p>
          <Button disabled>Request access</Button>
        </section>
      );
    case 'deleted':
      return (
        <section
          {...(headless ? {} : { 'aria-labelledby': 'ref-state-heading' })}
          className="flex flex-col items-start gap-3 p-6"
        >
          {!headless && (
            <Heading id="ref-state-heading" className="text-xl font-semibold">
              {resolved.ref} · deleted
            </Heading>
          )}
          {kind && <p className="text-md text-fg-2">{kind}</p>}
          {resolved.can_restore && <Button disabled>Restore</Button>}
        </section>
      );
    case 'active':
    case 'archived':
    case 'merged':
      if (resolved.state === 'merged') return <NotFoundBody level={level} headless={headless} />;
      return (
        <section
          {...(headless ? {} : { 'aria-labelledby': 'ref-state-heading' })}
          className="flex flex-col items-start gap-3 p-6"
        >
          {!headless && (
            <Heading id="ref-state-heading" className="text-xl font-semibold">
              {resolved.title ?? resolved.ref}
            </Heading>
          )}
          <p className="font-mono text-sm text-fg-3">
            {resolved.ref}
            {kind ? ` · ${kind}` : ''}
            {resolved.state === 'archived' ? ' · archived' : ''}
          </p>
          <p className="text-md text-fg-2">There is no page for this item in the app yet.</p>
        </section>
      );
    case 'unavailable':
      return <NotFoundBody level={level} headless={headless} />;
  }
}

function NotFoundBody({ level, headless }: { level: 1 | 2 | 3; headless: boolean }) {
  const Heading = `h${level.toString()}` as 'h1' | 'h2' | 'h3';
  return (
    <section
      {...(headless ? {} : { 'aria-labelledby': 'ref-state-heading' })}
      className="flex flex-col items-start gap-3 p-6"
    >
      {!headless && (
        <Heading id="ref-state-heading" className="text-xl font-semibold">
          Not found
        </Heading>
      )}
      <p className="text-md text-fg-2">There is nothing at this address.</p>
      {!headless && <ButtonLink to="/">Go to Home</ButtonLink>}
    </section>
  );
}
