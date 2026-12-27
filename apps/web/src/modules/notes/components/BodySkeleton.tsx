export function BodySkeleton() {
  return (
    <div
      role="status"
      aria-busy="true"
      aria-label="Loading page"
      className="flex flex-col gap-3 py-2"
    >
      <div className="h-4 w-2/3 animate-pulse rounded-sm bg-sunken" />
      <div className="h-4 w-full animate-pulse rounded-sm bg-sunken" />
      <div className="h-4 w-5/6 animate-pulse rounded-sm bg-sunken" />
    </div>
  );
}
