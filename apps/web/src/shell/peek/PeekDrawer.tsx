import { parseRef, refUrl } from '@wrapt/api-client/refs';
import {
  Button,
  Drawer,
  DrawerBody,
  DrawerClose,
  DrawerContent,
  DrawerTitle,
  Icon,
  cn,
} from '@wrapt/ui';
import { Check, ChevronRight, Link as LinkIcon, Maximize, X } from 'lucide-react';
import { lazy, Suspense, useCallback, useEffect, useId, useRef, useState } from 'react';
import { contactHome, isContactRef } from '../directory/contact-home';
import { ButtonLink, type ButtonLinkProps } from '../frame/ButtonLink';
import { announce } from '../frame/announcer';
import { isModuleVisible } from '../gating';
import { useShortcut, useShortcutScope } from '../keyboard/hooks';
import type { ResolvedRef } from '../refs/types';
import { resolveRefRoute } from '../refs/resolve-route';
import type { ExternalRefSpec } from '../sdk/manifest';
import { missingPluginOfRef } from '../plugins/missing';
import { usePluginAnswer } from '../plugins/use-plugin-states';
import { notInstalledText } from '../plugins/NotAvailable';
import { toPublicPath } from '../projects/public-url';
import { useShellServices } from '../services';
import { PeekActionsTarget } from './PeekActionsSlot';
import { PlaceholderPeek } from './PlaceholderPeek';
import { useResolvedRef } from './use-resolved-ref';

/** The panel of a person or an organization, which only the Directory knows: the core has none. */
const ContactPanel = __WRAPT_CORE__ ? undefined : lazy(() => import('../directory/ContactPanel'));

export interface PeekDrawerProps {
  /** The ref in `?peek=`. */
  peekRef: string;
  /** Close (Esc, scrim, the Close button, a swipe). */
  onClose: () => void;
  /** A merged or aliased ref: replace `peek` with the canonical ref, without a new history entry. */
  onReplace: (canonical: string) => void;
  /** Where to portal to; stories use it to lay out a narrow screen. */
  container?: HTMLElement | null | undefined;
}

/** `/r/<ref>` split into the router's `to` and `hash` (the fragment anchor, decoded). */
function fullPageLink(ref: string): { to: NonNullable<ButtonLinkProps['to']>; hash: string } {
  const url = refUrl(ref);
  const at = url.indexOf('#');
  const fragment = at < 0 ? '' : url.slice(at + 1);
  let hash = fragment;
  try {
    hash = decodeURIComponent(fragment);
  } catch {
    // keep the encoded text
  }
  return { to: (at < 0 ? url : url.slice(0, at)) as NonNullable<ButtonLinkProps['to']>, hash };
}

/** The drawer's title: SHL-FR-21's words for the states, the entity's title otherwise. */
function headline(ref: string, resolved: ResolvedRef | undefined): string {
  if (!resolved) return ref;
  switch (resolved.state) {
    case 'restricted':
      return `${resolved.ref} · no access`;
    case 'deleted':
      return `${resolved.ref} · deleted`;
    case 'unavailable':
    case 'merged':
      return 'Not found';
    case 'active':
    case 'archived':
      return resolved.title ?? resolved.ref;
  }
}

/**
 * What every peek drawer shares: Esc in its own `overlay:peek` scope, a close that fires once, and
 * the "Copied" flash of the Copy link button. Esc reaches both Base UI and the `overlay:peek`
 * binding; a second Back would leave the page before the peek, so the first close wins until the
 * drawer is gone (or half a second passes).
 */
/**
 * Focuses the peek's title on the next frame, unless the focus has moved to another overlay that is
 * open above the peek in the meantime (⌘J's Ask, the palette): a title that mounts late must not
 * take it back. An overlay on its way out (Ask closing for a citation's peek) does not count.
 */
function focusTitleSoon(node: HTMLHeadingElement): number {
  return requestAnimationFrame(() => {
    const active = document.activeElement;
    const drawer = node.closest('[role="dialog"]');
    const elsewhere = active !== null && active !== document.body && !drawer?.contains(active);
    if (elsewhere && active.closest('[role="dialog"][data-open]') !== null) return;
    node.focus({ preventScroll: true });
  });
}

function usePeekChrome(onClose: () => void) {
  const [copied, setCopied] = useState(false);
  const closing = useRef(false);
  const closeOnce = useCallback(() => {
    if (closing.current) return;
    closing.current = true;
    setTimeout(() => {
      closing.current = false;
    }, 500);
    onClose();
  }, [onClose]);

  useShortcutScope('overlay:peek');
  useShortcut({
    id: 'peek.close',
    keys: 'esc',
    scope: 'overlay:peek',
    group: 'Peek',
    label: 'Close peek',
    run: closeOnce,
  });

  useEffect(() => {
    if (!copied) return undefined;
    const timer = setTimeout(() => {
      setCopied(false);
    }, 2000);
    return () => {
      clearTimeout(timer);
    };
  }, [copied]);
  return { closeOnce, copied, setCopied };
}

/**
 * The peek drawer (SHL-FR-23, ADR-0026 "Peeks"): 560 px, or 800 px for a kind with `peekLayout:
 * 'rail'`; full screen below 600 px. A header with the canonical ref, optional module extras and
 * actions; a body with the title and module's `Peek` for the prefix, or the placeholder. Lazy: it
 * carries the Base UI drawer, so `PeekHost` loads it only when `peek` is set. Closing is the host's
 * job (`onClose`); this component binds Esc in its own `overlay:peek` shortcut scope, because a
 * lower scope's Esc binding would otherwise fire.
 */
function PrefixPeekDrawer({ peekRef, onClose, onReplace, container }: PeekDrawerProps) {
  const { registry, user, features } = useShellServices();
  const state = useResolvedRef(peekRef, onReplace);
  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const titleId = useId();
  // A lazy module's title can mount after Base UI has already performed initial focus.
  const bindModuleTitle = useCallback((node: HTMLHeadingElement | null) => {
    titleRef.current = node;
    if (!node) return;
    const frame = focusTitleSoon(node);
    return () => {
      titleRef.current = null;
      cancelAnimationFrame(frame);
    };
  }, []);
  const { closeOnce, copied, setCopied } = usePeekChrome(onClose);

  const resolved = state.status === 'ready' ? state.resolved : undefined;
  const parsed = parseRef(peekRef);
  const prefix = parsed.ok && parsed.value.type === 'key' ? parsed.value.prefix : undefined;
  const spec = prefix ? registry.refSpecFor(prefix) : undefined;
  const owner = prefix
    ? registry.modules.find((m) => m.refs?.some((r) => r.prefix === prefix))
    : undefined;
  const ownerVisible = owner ? isModuleVisible(owner, { role: user.role, features }) : false;
  // A ref in an old address whose plugin this Wrapt does not have, unless the server names it.
  const { states, asked } = usePluginAnswer();
  const absent = missingPluginOfRef(peekRef, registry);
  const missing = absent && asked && !states.has(absent.id) ? absent : undefined;
  const kind = spec?.kind ?? resolved?.entity_type ?? undefined;
  const moduleLabel = owner?.label;
  // `unavailable` and `merged` echo nothing: not even the ref the caller asked for (SHL-FR-21).
  const showRef = resolved !== undefined && resolved.state !== 'unavailable';
  const readable =
    resolved?.state === 'active' || resolved?.state === 'archived' ? resolved : undefined;
  // A person or an organization opens in the CRM or in the shell's panel, which has no full page.
  const contact = !__WRAPT_CORE__ && isContactRef(peekRef);
  const home = contact && readable ? contactHome(readable, ownerVisible) : undefined;
  const hasFullPage = !contact || home === 'crm';
  const inPanel = home === 'panel' ? readable : undefined;
  const Peek = readable && ownerVisible && !inPanel ? spec?.Peek : undefined;
  const HeaderExtras = Peek ? spec?.PeekHeaderExtras : undefined;
  // The body draws the title itself, with the props below.
  const moduleTitle = Boolean(inPanel ?? (Peek && spec?.peekRendersTitle));
  const rail = spec?.peekLayout === 'rail';
  const [actions, setActions] = useState<HTMLElement | null>(null);
  const markOpen = () => performance.mark('peek:open');

  // The path and the fragment go to the router apart, never as one string with a literal `#`.
  const target = resolveRefRoute({ splat: peekRef }, registry, { role: user.role, features });
  const fullPage = (
    target.kind === 'redirect'
      ? { to: target.to, params: target.params, search: target.search, hash: target.hash ?? '' }
      : fullPageLink(peekRef)
  ) as Pick<ButtonLinkProps, 'to' | 'params' | 'search' | 'hash'>;

  const copy = () => {
    const url = refUrl(peekRef, { origin: window.location.origin });
    navigator.clipboard.writeText(url).then(
      () => {
        setCopied(true);
        announce('Link copied');
      },
      () => {
        announce('Could not copy the link');
      },
    );
  };

  const refKey = showRef && (
    <span className="text-sm font-medium text-fg-3 tabular-nums">{resolved.canonical_ref}</span>
  );
  const extras = inPanel ? (
    <span className="inline-flex h-5.5 items-center rounded-sm bg-sunken px-2 text-sm text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]">
      {prefix === 'P' ? 'Person' : 'Organization'}
    </span>
  ) : (
    HeaderExtras && (
      <Suspense fallback={null}>
        <HeaderExtras refId={peekRef} />
      </Suspense>
    )
  );
  const title = !moduleTitle && (
    <DrawerTitle
      id={titleId}
      ref={titleRef}
      tabIndex={-1}
      onFocus={markOpen}
      className="text-[19px] leading-[1.3] font-semibold tracking-[-0.015em] outline-none"
    >
      {missing ? `${missing.name} is not installed` : headline(peekRef, resolved)}
    </DrawerTitle>
  );
  const titleProps = {
    id: titleId,
    ref: bindModuleTitle,
    tabIndex: -1 as const,
    onFocus: markOpen,
  };
  const body =
    inPanel && ContactPanel ? (
      <ContactPanel
        refId={inPanel.canonical_ref}
        name={headline(peekRef, inPanel)}
        project={inPanel.project}
        titleProps={titleProps}
        onGone={state.status === 'ready' ? state.refresh : undefined}
      />
    ) : (
      resolved && Peek && <Peek refId={peekRef} {...(moduleTitle ? { titleProps } : {})} />
    );
  const peek = body && (
    <Suspense fallback={<p className={cn('text-md text-fg-2', rail && 'px-6 py-4.5')}>Loading…</p>}>
      {body}
    </Suspense>
  );

  return (
    <Drawer
      open
      onOpenChange={(open) => {
        if (!open) closeOnce();
      }}
    >
      <DrawerContent
        container={container}
        initialFocus={titleRef}
        finalFocus={false}
        onFocusCapture={(event) => {
          // Base UI falls back to the popup when a lazy title is replaced during opening.
          // Complete that handoff, including when its queued focus runs after the title mounts.
          if (moduleTitle && event.target === event.currentTarget) {
            titleRef.current?.focus({ preventScroll: true });
          }
        }}
        aria-labelledby={titleId}
        // Until the body has drawn its title. A contact's own answer may hide the resolver's name,
        // so its panel is named by the key here.
        aria-label={
          inPanel?.canonical_ref ?? (moduleTitle ? headline(peekRef, resolved) : undefined)
        }
        {...(rail ? { 'data-layout': 'rail', className: '@min-[600px]:w-[min(800px,100%)]' } : {})}
      >
        {rail ? (
          <div
            data-slot="drawer-header"
            className="flex h-12 flex-none items-center gap-1.5 border-b border-line pr-2.5 pl-4 sm:pl-6"
          >
            {/* The extras may still load, or have nothing to say: then no chevron either. */}
            <span className="peer inline-flex min-w-0 items-center text-[12.5px] text-fg-2 empty:hidden">
              {extras}
            </span>
            {refKey && (
              <Icon
                icon={ChevronRight}
                size={12}
                className="shrink-0 text-fg-3 peer-empty:hidden"
              />
            )}
            {refKey}
            <span className="flex-1" />
            {hasFullPage && (
              <ButtonLink
                size="icon-sm"
                variant="ghost"
                aria-label="Open full page"
                title="Open full page"
                {...fullPage}
              >
                <Icon icon={Maximize} size={15} />
              </ButtonLink>
            )}
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label={copied ? 'Copied' : 'Copy link'}
              title={copied ? 'Copied' : 'Copy link'}
              onClick={copy}
            >
              <Icon icon={copied ? Check : LinkIcon} size={15} />
            </Button>
            <div ref={setActions} className="contents" />
            <DrawerClose
              render={<Button variant="ghost" size="icon-sm" aria-label="Close" title="Close" />}
            >
              <Icon icon={X} size={15} />
            </DrawerClose>
          </div>
        ) : (
          <div
            data-slot="drawer-header"
            className="flex items-center gap-2 border-b border-line px-4 py-3"
          >
            {refKey}
            {extras}
            <span className="flex-1" />
            {hasFullPage && (
              <ButtonLink size="sm" variant="ghost" {...fullPage}>
                Open full page
              </ButtonLink>
            )}
            <Button size="sm" variant="ghost" onClick={copy}>
              {copied ? 'Copied' : 'Copy link'}
            </Button>
            <DrawerClose render={<Button variant="ghost" size="icon-sm" aria-label="Close" />}>
              <Icon icon={X} />
            </DrawerClose>
          </div>
        )}
        {rail && peek ? (
          <PeekActionsTarget value={actions}>
            {title}
            <div data-slot="peek-body" className="flex min-h-0 flex-1 flex-col">
              {peek}
            </div>
          </PeekActionsTarget>
        ) : (
          <DrawerBody>
            {title}
            {state.status === 'loading' && <p className="text-md text-fg-2">Loading…</p>}
            {state.status === 'error' && (
              <div role="alert" className="flex flex-col items-start gap-3">
                <p className="text-md">Could not load this item.</p>
                <Button size="sm" onClick={state.retry}>
                  Retry
                </Button>
              </div>
            )}
            {missing && (
              <p className="text-md text-fg-2">
                {notInstalledText(missing.name, user.role === 'admin')}
              </p>
            )}
            {resolved &&
              !missing &&
              (peek ?? (
                <PlaceholderPeek resolved={resolved} kind={kind} moduleLabel={moduleLabel} />
              ))}
          </DrawerBody>
        )}
      </DrawerContent>
    </Drawer>
  );
}

/**
 * The drawer of an external ref a module contributes (`stripe:<source>:<customer>`): the module's
 * `Peek` renders the title and the body. There is no resolver ask (an external ref has no ledger
 * row); the module's own read answers access, so a refusal shows inside the peek.
 */
function ExternalPeekDrawer({
  peekRef,
  onClose,
  container,
  spec,
}: PeekDrawerProps & { spec: ExternalRefSpec }) {
  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const titleId = useId();
  const bindTitle = useCallback((node: HTMLHeadingElement | null) => {
    titleRef.current = node;
    if (!node) return;
    const frame = focusTitleSoon(node);
    return () => {
      titleRef.current = null;
      cancelAnimationFrame(frame);
    };
  }, []);
  const { closeOnce, copied, setCopied } = usePeekChrome(onClose);
  const { registry } = useShellServices();
  const Peek = spec.Peek;
  const markOpen = () => performance.mark('peek:open');
  const copy = () => {
    const path = spec.canonicalPath?.(peekRef);
    const url = path
      ? `${window.location.origin}${toPublicPath(
          path,
          registry.modules.map((m) => m.basePath),
        )}`
      : refUrl(peekRef, { origin: window.location.origin });
    navigator.clipboard.writeText(url).then(
      () => {
        setCopied(true);
        announce('Link copied');
      },
      () => {
        announce('Could not copy the link');
      },
    );
  };
  return (
    <Drawer
      open
      onOpenChange={(open) => {
        if (!open) closeOnce();
      }}
    >
      <DrawerContent
        container={container}
        initialFocus={titleRef}
        finalFocus={false}
        onFocusCapture={(event) => {
          if (event.target === event.currentTarget)
            titleRef.current?.focus({ preventScroll: true });
        }}
        aria-labelledby={titleId}
      >
        <div
          data-slot="drawer-header"
          className="flex items-center gap-2 border-b border-line px-4 py-3"
        >
          <span className="flex-1" />
          <Button size="sm" variant="ghost" onClick={copy}>
            {copied ? 'Copied' : 'Copy link'}
          </Button>
          <DrawerClose render={<Button variant="ghost" size="icon-sm" aria-label="Close" />}>
            <Icon icon={X} />
          </DrawerClose>
        </div>
        <DrawerBody>
          <Suspense fallback={<p className="text-md text-fg-2">Loading…</p>}>
            <Peek
              refId={peekRef}
              titleProps={{ id: titleId, ref: bindTitle, tabIndex: -1, onFocus: markOpen }}
            />
          </Suspense>
        </DrawerBody>
      </DrawerContent>
    </Drawer>
  );
}

/** The peek drawer: a module's external-ref peek when one claims the ref, else the prefix drawer. */
export default function PeekDrawer(props: PeekDrawerProps) {
  const { registry, user, features } = useShellServices();
  const parsed = parseRef(props.peekRef);
  const claim =
    parsed.ok && parsed.value.type === 'external'
      ? registry.externalRefSpecFor(parsed.value.namespace)
      : undefined;
  if (claim && isModuleVisible(claim.owner, { role: user.role, features })) {
    return <ExternalPeekDrawer {...props} spec={claim.spec} />;
  }
  return <PrefixPeekDrawer {...props} />;
}
