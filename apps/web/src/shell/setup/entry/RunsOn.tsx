/** "This server · wrapt.northwind.example": where Wrapt runs, in Review. */
export const RunsOn = ({ where, host }: { where: string; host: string }) => (
  <>
    {where.charAt(0).toUpperCase() + where.slice(1)} · <span className="mono">{host}</span>
  </>
);
