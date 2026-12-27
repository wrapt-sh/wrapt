import { act, render, screen, waitFor } from '@testing-library/react';
import axe from 'axe-core';
import { useEffect } from 'react';
import { afterEach, describe, expect, it } from 'vitest';
import { userEvent } from 'vitest/browser';
import { Toaster, useToast } from './toast';

/*
 * Base UI sets `aria-hidden` on Toast.Close whenever the viewport is collapsed (not hovered and
 * not keyboard-focused) and the Close itself has no focus, yet leaves it at tabindex 0. axe
 * flags that as aria-hidden-focus (serious), but only while no toast is visible on screen:
 * axe treats a visible `role="dialog"` (every toast root) as an open modal and skips the check.
 * So the violation shows in the frames where the toasts are at opacity 0, entering or leaving,
 * which is why the e2e journeys failed only now and then (run 40441200970,
 * e2e/admin-threads.spec.ts:96). These tests hold those frames still by pausing the CSS
 * transitions, so the scan is deterministic.
 */

type ToastApi = ReturnType<typeof useToast>;
const api: { current: ToastApi | null } = { current: null };

function Capture() {
  const toast = useToast();
  useEffect(() => {
    api.current = toast;
  });
  return null;
}

function renderToaster() {
  render(
    <Toaster timeout={0}>
      <button type="button">Before the toasts</button>
      <Capture />
    </Toaster>,
  );
}

function add(title: string): string {
  let id = '';
  act(() => {
    const result = api.current?.add({ title, description: 'T-142 was updated.' });
    if (result?.ok) id = result.id;
  });
  if (id === '') throw new Error('add did not run');
  return id;
}

function toastRoots(): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>('[data-slot="toast"]')];
}

function onlyToastRoot(): HTMLElement {
  const roots = toastRoots();
  const [root] = roots;
  if (roots.length !== 1 || root === undefined) {
    throw new Error(`expected one toast, found ${String(roots.length)}`);
  }
  return root;
}

function opacityOf(element: HTMLElement): string {
  return getComputedStyle(element).opacity;
}

function dismissButtons(): HTMLButtonElement[] {
  return [...document.querySelectorAll<HTMLButtonElement>('button[aria-label="Dismiss"]')];
}

/**
 * Flushes styles so the toasts' CSS transitions start, then holds each one still: at its first
 * frame (`start`) or at its last (`end`). An `end` hold keeps the final value (fill) and pushes the
 * animation's end out (endDelay), so the transition never finishes and Base UI keeps the closing
 * toast mounted while axe scans it. Returns how many transitions it holds.
 */
function holdTransitions(at: 'start' | 'end'): number {
  for (const root of toastRoots()) opacityOf(root);
  const animations = document.getAnimations();
  for (const animation of animations) {
    animation.pause();
    if (at === 'start') {
      animation.currentTime = 0;
    } else {
      const duration = Number(animation.effect?.getComputedTiming().duration ?? 0);
      animation.effect?.updateTiming({ fill: 'both', endDelay: 60_000 });
      animation.currentTime = duration;
    }
  }
  return animations.length;
}

/** The serious and critical violations axe finds on the whole document, as the e2e helper does. */
async function seriousViolations(): Promise<string[]> {
  const result = await axe.run(document, { resultTypes: ['violations'] });
  return result.violations
    .filter((v) => v.impact === 'serious' || v.impact === 'critical')
    .map((v) => `${v.id}: ${v.nodes.map((n) => n.html.slice(0, 120)).join(' | ')}`);
}

/** Every Dismiss that is hidden from assistive tech is also out of the tab order. */
function expectHiddenDismissNotTabbable(): void {
  const buttons = dismissButtons();
  expect(buttons.length).toBeGreaterThan(0);
  for (const button of buttons) {
    if (button.getAttribute('aria-hidden') === 'true') {
      expect(button.tabIndex, button.outerHTML.slice(0, 160)).toBe(-1);
    }
  }
}

afterEach(() => {
  for (const animation of document.getAnimations()) animation.cancel();
});

describe('Toast Dismiss: hidden from assistive tech means out of the tab order (aria-hidden-focus)', () => {
  it('passes axe while the first toast is entering (at opacity 0)', async () => {
    renderToaster();
    add('Task saved');
    expect(holdTransitions('start')).toBeGreaterThan(0);
    expect(opacityOf(onlyToastRoot())).toBe('0');
    expect(await seriousViolations()).toEqual([]);
    expectHiddenDismissNotTabbable();
  });

  it('passes axe while the last toast is closing (its exit at opacity 0)', async () => {
    renderToaster();
    const id = add('Task saved');
    await waitFor(() => {
      expect(opacityOf(onlyToastRoot())).toBe('1');
    });
    act(() => {
      api.current?.close(id);
    });
    expect(holdTransitions('end')).toBeGreaterThan(0);
    const root = onlyToastRoot();
    expect(root).toHaveAttribute('data-ending-style');
    expect(opacityOf(root)).toBe('0');
    expect(await seriousViolations()).toEqual([]);
    // The closing toast was there for the whole scan.
    expect(onlyToastRoot()).toBe(root);
    expectHiddenDismissNotTabbable();
  });

  it('keeps every hidden Dismiss of a collapsed stack out of the tab order', async () => {
    renderToaster();
    add('Build finished');
    add('Meeting summary ready');
    add('Task archived');
    await waitFor(() => {
      const roots = toastRoots();
      expect(roots).toHaveLength(3);
      for (const root of roots) expect(opacityOf(root)).toBe('1');
    });
    expect(dismissButtons().every((b) => b.getAttribute('aria-hidden') === 'true')).toBe(true);
    expectHiddenDismissNotTabbable();
    expect(await seriousViolations()).toEqual([]);
  });

  it('exposes Dismiss and puts it in the tab order once the stack is hovered', async () => {
    renderToaster();
    add('Task saved');
    await userEvent.hover(onlyToastRoot());
    const dismiss = screen.getByRole('button', { name: 'Dismiss' });
    await waitFor(() => {
      expect(dismiss).toHaveAttribute('aria-hidden', 'false');
    });
    expect(dismiss.tabIndex).toBe(0);
  });

  it('lets a keyboard user Tab from the toast to its Dismiss and close it', async () => {
    renderToaster();
    add('Task saved');
    screen.getByRole('button', { name: 'Before the toasts' }).focus();
    await userEvent.tab();
    expect(document.activeElement).toBe(onlyToastRoot());
    await userEvent.tab();
    const dismiss = screen.getByRole('button', { name: 'Dismiss' });
    expect(document.activeElement).toBe(dismiss);
    expect(dismiss).toHaveAttribute('aria-hidden', 'false');
    await userEvent.keyboard('{Enter}');
    await waitFor(() => {
      expect(screen.queryByText('Task saved')).toBeNull();
    });
  });
});
