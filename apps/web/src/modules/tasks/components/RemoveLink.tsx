import { Button, Icon } from '@wrapt/ui';
import { X } from 'lucide-react';

/**
 * Takes a link off the task, at the end of its row (mockup `.tv-rm`). It shows when the row is
 * pointed at or focused, and always on a touch screen. The row is `group relative`.
 */
export function RemoveLink({
  label,
  disabled,
  onClick,
}: {
  label: string;
  disabled: boolean;
  onClick: () => void;
}) {
  return (
    <Button
      size="icon-sm"
      variant="ghost"
      aria-label={label}
      title={label}
      disabled={disabled}
      className="absolute top-2 -right-1 size-6 bg-hover opacity-0 [@media(hover:none)]:opacity-100 [@media(hover:none)]:bg-transparent group-hover:opacity-100 focus-visible:opacity-100 max-md:size-9"
      onClick={onClick}
    >
      <Icon icon={X} size={12} />
    </Button>
  );
}
