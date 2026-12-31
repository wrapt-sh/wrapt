import { Dsec, type TaskExtraProps } from '@wrapt/plugin-web-sdk';
import { useQuery } from '@tanstack/react-query';
import { countersQuery } from './api';
import { CounterRow } from './Counter';
import './counters.css';

/** The section that this plugin adds to a task. */
export default function TaskCounters({ taskKey }: TaskExtraProps) {
  const counters = useQuery(countersQuery(taskKey));
  if (!counters.data || counters.data.items.length === 0) return null;
  return (
    <Dsec title="Counters">
      <ul className="rounded-lg border border-line">
        {counters.data.items.map((counter) => (
          <CounterRow key={counter.key} counter={counter} />
        ))}
      </ul>
    </Dsec>
  );
}
