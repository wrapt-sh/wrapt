import { useEffect, useState } from 'react';

export function useDelayedLoading(pending: boolean) {
  const [state, setState] = useState({ pending, visible: false });
  if (state.pending !== pending) setState({ pending, visible: false });
  useEffect(() => {
    if (!pending) return;
    const timer = setTimeout(() => {
      setState({ pending, visible: true });
    }, 300);
    return () => {
      clearTimeout(timer);
    };
  }, [pending]);
  return pending && state.pending && state.visible;
}
