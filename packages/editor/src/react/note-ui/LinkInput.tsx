import { useEffect, useRef, useState } from 'react';

/** The selection toolbar's link field: Enter applies, an empty value removes the link, Escape cancels. */
export function LinkInput({
  initial,
  onSubmit,
  onCancel,
}: {
  initial: string;
  /** Returns false when the address is refused (the field stays open). */
  onSubmit: (href: string) => boolean;
  onCancel: () => void;
}) {
  const [value, setValue] = useState(initial);
  const [invalid, setInvalid] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    input.current?.focus();
  }, []);
  return (
    <div className="fmt-link">
      <input
        ref={input}
        type="text"
        value={value}
        aria-label="Link URL"
        aria-invalid={invalid || undefined}
        placeholder="Paste a link, or leave empty to remove it"
        spellCheck={false}
        onChange={(event) => {
          setValue(event.target.value);
          setInvalid(false);
        }}
        onKeyDown={(event) => {
          if (event.key === 'Enter') {
            event.preventDefault();
            if (!onSubmit(value.trim())) setInvalid(true);
          } else if (event.key === 'Escape') {
            event.preventDefault();
            event.stopPropagation();
            onCancel();
          }
        }}
      />
      {invalid && (
        <span role="alert">Use an https:// or mailto: address, or a path starting with /</span>
      )}
    </div>
  );
}
