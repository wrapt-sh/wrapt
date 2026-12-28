/** What everybody but an administrator sees while no site sends its visits (PRD-15 section 5.5). */
export const AwaitsSetup = () => (
  <div className="flex flex-col gap-1 text-md">
    <p className="font-medium text-fg">No data yet</p>
    <p className="text-fg-3">An administrator can set up Web analytics.</p>
  </div>
);
