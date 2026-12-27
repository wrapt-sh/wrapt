/** The filler row for rows left out of a windowed table: no border, no padding, only height. */
export function TableSpacer({ height, colSpan }: { height: number; colSpan: number }) {
  return (
    <tr aria-hidden="true" data-table-spacer="" style={{ height }}>
      <td colSpan={colSpan} style={{ height, padding: 0, border: 0 }} />
    </tr>
  );
}
