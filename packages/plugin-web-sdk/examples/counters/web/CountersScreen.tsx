import { useQuery } from '@tanstack/react-query';
import { countersQuery } from './api';
import { CounterRow } from './Counter';
import './counters.css';

export default function CountersScreen({ only }: { only?: string }) {
  const counters = useQuery(countersQuery());
  if (counters.isPending) {
    return (
      <p role="status" className="p-6 text-sm text-fg-2">
        Loading counters…
      </p>
    );
  }
  if (counters.isError) {
    return (
      <p role="alert" className="p-6 text-sm text-bad-ink">
        The counters could not be loaded.
      </p>
    );
  }
  const items = counters.data.items.filter((c) => only === undefined || c.key === only);
  return (
    <section className="mx-auto w-full max-w-[680px] py-6">
      <h2 className="px-3 pb-3 text-lg font-semibold sm:px-5">Counters</h2>
      <ul className="divide-y divide-line border-y border-line">
        {items.map((counter) => (
          <CounterRow key={counter.key} counter={counter} />
        ))}
      </ul>
      {items.length === 0 && <p className="p-5 text-md text-fg-3">Nothing to count.</p>}
    </section>
  );
}
