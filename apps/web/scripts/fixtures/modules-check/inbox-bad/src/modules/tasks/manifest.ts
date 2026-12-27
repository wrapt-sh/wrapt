const Row = () => null;

export default {
  id: 'tasks',
  label: 'Tasks',
  basePath: '/tasks',
  inbox: { 'notes.assigned': Row, 'tasks.Bad': Row, tasks: Row },
};
