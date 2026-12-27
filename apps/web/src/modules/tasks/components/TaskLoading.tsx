export function TaskLoading({
  label = 'Loading task',
  className = 'h-12',
}: {
  label?: string;
  className?: string;
}) {
  return (
    <div
      role="status"
      aria-label={label}
      className={`${className} animate-pulse rounded-md bg-sunken motion-reduce:animate-none`}
    />
  );
}
