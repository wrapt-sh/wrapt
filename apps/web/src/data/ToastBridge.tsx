import { Toaster, useToast } from '@wrapt/ui';
import { useEffect, useRef } from 'react';
import { subscribeNotifications, takeNotifications } from './notify';

/** Render inside `<Toaster>`: shows what `notify` queued. Renders nothing. */
export function ToastBridge(): null {
  const toast = useToast();
  const keyed = useRef(new Map<string, string>());
  useEffect(() => {
    const flush = () => {
      for (const { key, action, ...rest } of takeNotifications()) {
        if (key !== undefined) {
          const previous = keyed.current.get(key);
          if (previous !== undefined) toast.close(previous);
          keyed.current.delete(key);
        }
        // An action (Undo, Retry) is single-use: running it also closes its toast, so a spent
        // action never stays on screen.
        let shown: string | undefined;
        const input =
          action === undefined
            ? rest
            : {
                ...rest,
                action: {
                  label: action.label,
                  onClick: () => {
                    action.onClick();
                    if (shown !== undefined) toast.close(shown);
                  },
                },
              };
        const result = toast.add(input);
        if (result.ok) shown = result.id;
        if (key !== undefined && result.ok) keyed.current.set(key, result.id);
      }
    };
    flush();
    return subscribeNotifications(flush);
  }, [toast]);
  return null;
}

/** The `Toaster` with its bridge: the unit `LazyToaster` loads on the first `notify`. */
export default function BridgedToaster() {
  return (
    <Toaster>
      <ToastBridge />
    </Toaster>
  );
}
