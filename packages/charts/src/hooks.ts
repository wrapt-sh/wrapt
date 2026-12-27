import { useCallback, useEffect, useRef, useState } from 'react';

/**
 * The width of an element, tracked with a `ResizeObserver` and applied in an animation frame so a
 * burst of resizes costs one render. `fixed` wins when given (tests, server rendering).
 */
export function useElementWidth(fixed?: number, fallback = 600) {
  const [el, setEl] = useState<HTMLElement | null>(null);
  const [width, setWidth] = useState(fixed ?? fallback);
  const ref = useCallback((node: HTMLElement | null) => {
    setEl(node);
  }, []);

  useEffect(() => {
    if (fixed != null || !el) return;
    const measure = () => {
      const w = el.clientWidth;
      if (w > 0) setWidth(Math.max(60, w));
    };
    measure();
    let frame = 0;
    const observer = new ResizeObserver(() => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(measure);
    });
    observer.observe(el);
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
    };
  }, [el, fixed]);

  return { ref, width: fixed ?? width };
}

/**
 * Mirrors `text` into a value that changes at most once per `interval` ms (leading and trailing
 * update), for a polite live region that must not chatter while a crosshair moves.
 */
export function useThrottledText(text: string, interval = 300): string {
  const [out, setOut] = useState(text);
  const shown = useRef(text);
  const last = useRef(0);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  useEffect(() => {
    if (text === shown.current) return;
    const show = () => {
      last.current = Date.now();
      shown.current = text;
      setOut(text);
    };
    const wait = last.current + interval - Date.now();
    if (wait <= 0) {
      show();
      return;
    }
    timer.current = setTimeout(show, wait);
    return () => {
      clearTimeout(timer.current);
    };
  }, [text, interval]);

  return out;
}
