import { Button, Popover, PopoverContent, PopoverTitle, PopoverTrigger } from '@wrapt/ui';
import {
  GROUPS,
  ORDERS,
  PROPERTIES,
  WINDOWS,
  type ChangeTaskSearch,
  type TaskSearch,
} from '../hooks/task-search';
import { TaskSelect } from './TaskSelect';

const groupLabels = [
  'Status',
  'Assignee',
  'Priority',
  'Type',
  'Label',
  'Parent',
  'Due date',
  'None',
];
const orderLabels = ['Priority', 'Manual', 'Due date', 'Created', 'Updated', 'Title'];
const windowLabels = ['1 day', '7 days', '14 days', '30 days', 'All'];
const propertyLabels = ['Priority', 'Type', 'Labels', 'Due date', 'Assignee'];

export default function DisplayMenu({
  state,
  onChange,
}: {
  state: TaskSearch;
  onChange: ChangeTaskSearch;
}) {
  const properties = state.props === undefined ? [...PROPERTIES] : state.props.split(',');
  return (
    <Popover>
      <PopoverTrigger render={<Button variant="ghost" size="sm" />}>Display</PopoverTrigger>
      <PopoverContent className="w-72 space-y-4">
        <PopoverTitle>Display</PopoverTitle>
        <div className="grid grid-cols-[1fr_auto] items-center gap-3 text-sm text-fg-2">
          <span>Group by</span>
          <TaskSelect
            label="Group by"
            value={state.group ?? 'status'}
            options={GROUPS.map((value, i) => ({ value, label: groupLabels[i] ?? value }))}
            onChange={(value) => {
              onChange({ group: value as TaskSearch['group'] });
            }}
          />
          <span>Order by</span>
          <TaskSelect
            label="Order by"
            value={state.order ?? 'priority'}
            options={ORDERS.map((value, i) => ({ value, label: orderLabels[i] ?? value }))}
            onChange={(value) => {
              onChange({ order: value });
            }}
          />
          <span>Completed tasks</span>
          <TaskSelect
            label="Completed tasks"
            value={state.done ?? '14d'}
            options={WINDOWS.map((value, i) => ({ value, label: windowLabels[i] ?? value }))}
            onChange={(value) => {
              onChange({ done: value as TaskSearch['done'] });
            }}
          />
        </div>
        <fieldset className="space-y-2 border-t border-line pt-3">
          <legend className="text-sm font-medium">Visible properties</legend>
          {PROPERTIES.map((property, i) => (
            <label key={property} className="flex items-center gap-2 text-sm text-fg">
              <input
                type="checkbox"
                checked={properties.includes(property)}
                onChange={(event) => {
                  const next = event.target.checked
                    ? [...properties, property]
                    : properties.filter((p) => p !== property);
                  onChange({ props: PROPERTIES.filter((p) => next.includes(p)).join(',') });
                }}
              />
              {propertyLabels[i]}
            </label>
          ))}
        </fieldset>
      </PopoverContent>
    </Popover>
  );
}
