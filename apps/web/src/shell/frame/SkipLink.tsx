/** First in the tab order: jumps to `<main id="main">` without touching the router's history. */
export function SkipLink() {
  return (
    <a
      href="#main"
      onClick={(event) => {
        event.preventDefault();
        document.getElementById('main')?.focus();
      }}
      className="sr-only focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-(--z-popover) focus:rounded-sm focus:border focus:border-line-2 focus:bg-surface focus:px-3 focus:py-2 focus:text-md focus:text-fg focus:shadow-md"
    >
      Skip to content
    </a>
  );
}
