import { Button } from '@wrapt/ui';
export function NewItemsPill({ count, onClick }: { count: number; onClick: () => void }) {
  return count > 0 ? (
    <div className="absolute inset-x-0 top-2 z-10 flex justify-center">
      <Button size="sm" onClick={onClick}>
        {count} new
      </Button>
    </div>
  ) : null;
}
