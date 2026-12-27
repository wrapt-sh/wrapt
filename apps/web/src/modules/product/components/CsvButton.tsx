import { Button } from '@wrapt/ui';
import { downloadCsv } from '../csv';

/**
 * "Export CSV" of one table (PRD-07 §2.3): the header and the rows as they are shown, as raw
 * values. `name` becomes the file name.
 */
export function CsvButton({
  name,
  header,
  rows,
  label = 'Export CSV',
}: {
  name: readonly string[];
  header: readonly string[];
  rows: readonly (readonly string[])[];
  label?: string;
}) {
  return (
    <Button
      size="sm"
      disabled={rows.length === 0}
      onClick={() => {
        downloadCsv(name, header, rows);
      }}
    >
      {label}
    </Button>
  );
}
