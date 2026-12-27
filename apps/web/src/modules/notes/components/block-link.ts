import { useLocation } from '@tanstack/react-router';
import { useEffect, useState, type RefObject } from 'react';

/** How long the block stays highlighted. */
export const FLASH_MS = 2000;
/** The editor draws the document from the synced `Y.Doc` a moment after `synced`; wait this long for the block. */
const FIND_MS = 1500;

const reducedMotion = (): boolean =>
  typeof window.matchMedia === 'function' &&
  window.matchMedia('(prefers-reduced-motion: reduce)').matches;

/**
 * Block deep links (NTS-FR-16, ADR-0026): once the page has synced, the URL hash `#<block id>`
 * scrolls to the first `[data-id="<id>"]` inside `container` and reports the id as `flashId` for
 * 2 s (the screen styles it with a token background in a style element: the editor re-renders its
 * nodes and drops attributes set from outside). No smooth scroll under `prefers-reduced-motion`.
 * `missing` is true when the id is not on the page.
 */
export function useBlockLink(
  container: RefObject<HTMLElement | null>,
  synced: boolean,
): { missing: boolean; flashId: string | null } {
  const hash = useLocation({ select: (location) => location.hash });
  const id = decodeHash(hash);
  const [missing, setMissing] = useState<string | null>(null);
  const [flashId, setFlashId] = useState<string | null>(null);

  useEffect(() => {
    if (!synced || id === '') return;
    const root = container.current;
    if (!root) return;
    let flashTimer: ReturnType<typeof setTimeout> | undefined;
    let giveUp: ReturnType<typeof setTimeout> | undefined;
    const selector = `[data-id="${CSS.escape(id)}"]`;

    const show = (): boolean => {
      const block = root.querySelector(selector);
      if (!block) return false;
      observer.disconnect();
      clearTimeout(giveUp);
      block.scrollIntoView({ behavior: reducedMotion() ? 'auto' : 'smooth', block: 'center' });
      setFlashId(id);
      flashTimer = setTimeout(() => {
        setFlashId(null);
      }, FLASH_MS);
      setMissing(null);
      return true;
    };
    const observer = new MutationObserver(() => {
      show();
    });
    if (!show()) {
      observer.observe(root, { childList: true, subtree: true });
      giveUp = setTimeout(() => {
        observer.disconnect();
        setMissing(id);
      }, FIND_MS);
    }
    return () => {
      observer.disconnect();
      clearTimeout(giveUp);
      clearTimeout(flashTimer);
      setFlashId(null);
    };
  }, [id, synced, container]);

  return { missing: id !== '' && missing === id, flashId };
}

function decodeHash(hash: string): string {
  const raw = hash.startsWith('#') ? hash.slice(1) : hash;
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}
