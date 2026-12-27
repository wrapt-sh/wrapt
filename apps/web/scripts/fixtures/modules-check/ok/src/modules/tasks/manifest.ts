const Row = () => null;

export default {
  id: 'tasks',
  label: 'Tasks',
  basePath: '/tasks',
  refs: [
    {
      prefix: 'T',
      kind: 'task',
      collection: 'tasks',
      Peek: Row,
      HoverCard: Row,
    },
  ],
  search: { task: Row },
  inbox: { 'tasks.assigned': Row, 'tasks.due_soon': Row },
  proposals: { 'tasks.create': Row },
};
