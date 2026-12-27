import { TaskPanel } from './TaskPanel';

export default function TaskPage({ taskKey }: { taskKey: string }) {
  return <TaskPanel key={taskKey} taskKey={taskKey} />;
}
