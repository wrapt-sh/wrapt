import { useNavigate } from '@tanstack/react-router';
import { usePhoneLayout, useWriteState } from '@/shell/sdk';

/**
 * Opens the new-thread composer: `/threads` on a desktop, the composer step (`/threads?new=1`) on a
 * phone, where `/threads` is the list. The list filter travels along. Does nothing while writes are
 * off (offline, maintenance).
 */
export function useNewThread(): () => void {
  const navigate = useNavigate();
  const write = useWriteState();
  const phone = usePhoneLayout();
  return () => {
    if (write.disabled) return;
    void navigate({
      to: '/threads',
      search: (previous) => ({
        owner: previous.owner,
        agent: previous.agent,
        ...(phone ? { new: 1 as const } : {}),
      }),
    });
  };
}
