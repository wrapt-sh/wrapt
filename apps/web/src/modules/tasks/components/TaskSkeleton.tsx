export function TaskSkeleton() {
  return (
    <div role="status" aria-label="Loading tasks" className="space-y-3 p-4">
      <span className="sr-only">Loading tasks…</span>
      {Array.from({ length: 5 }, (_, i) => (
        <div
          key={i}
          className="h-10 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
        />
      ))}
    </div>
  );
}
