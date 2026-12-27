/** A screen G9 or G10 fills in; it names the screen so the routes can be tested. */
export function Placeholder({ label }: { label: string }) {
  return (
    <section aria-label={label} className="px-7 py-6 text-md text-fg-3">
      {label}
    </section>
  );
}
