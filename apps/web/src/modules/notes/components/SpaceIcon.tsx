/**
 * A teamspace's icon: its emoji when it has one, else a tile with the first letter of its name
 * (mockup `.ts-tile`). Decorative: the name stands beside it. The letter is drawn with CSS, so that it
 * is not part of the row's text: "P Product" would not match the row's name (WCAG 2.5.3).
 */
export function SpaceIcon({ name, icon }: { name: string; icon: string | null }) {
  if (icon) {
    return (
      <span
        aria-hidden="true"
        className="grid size-4 shrink-0 place-items-center text-[13px] leading-none"
      >
        {icon}
      </span>
    );
  }
  return (
    <span
      aria-hidden="true"
      data-letter={(Array.from(name.trim())[0] ?? '').toUpperCase()}
      className="grid size-4 shrink-0 place-items-center rounded-[4px] bg-line text-[10px] leading-none font-semibold text-fg-2 before:content-[attr(data-letter)]"
    />
  );
}
