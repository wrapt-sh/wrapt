import { useLayoutEffect, useRef, type ComponentPropsWithRef } from 'react';
import { cn } from '../lib/cn';

export type TextareaProps = ComponentPropsWithRef<'textarea'> & { autoHeight?: boolean };

/** A multiline input; autoHeight grows and shrinks to fit the value when enabled. */
export function Textarea({
  className,
  ref,
  autoHeight = false,
  onInput,
  value,
  ...props
}: TextareaProps) {
  const element = useRef<HTMLTextAreaElement>(null);
  const resize = () => {
    if (!autoHeight || !element.current) return;
    element.current.style.height = 'auto';
    const border = element.current.offsetHeight - element.current.clientHeight;
    element.current.style.height = `${String(element.current.scrollHeight + border)}px`;
  };
  useLayoutEffect(resize, [autoHeight, value]);
  return (
    <textarea
      {...props}
      value={value}
      ref={(node) => {
        element.current = node;
        if (typeof ref === 'function') return ref(node);
        if (ref) ref.current = node;
      }}
      data-slot="textarea"
      className={cn(
        'min-h-control w-full min-w-0 resize-y rounded-[7px] border border-line-control bg-surface px-2.25 py-1.5 text-md text-fg max-md:text-[16px] outline-none placeholder:text-fg-3 hover:border-fg-3 focus:border-accent focus:[box-shadow:var(--ring-focus)] disabled:cursor-default disabled:opacity-50 read-only:bg-sunken aria-invalid:border-bad aria-invalid:focus:border-accent',
        autoHeight && 'resize-none overflow-hidden',
        className,
      )}
      onInput={(event) => {
        resize();
        onInput?.(event);
      }}
    />
  );
}
