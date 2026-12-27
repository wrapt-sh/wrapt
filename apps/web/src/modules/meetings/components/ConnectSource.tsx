import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useProjectSlug } from '@/shell/sdk';
import { granolaConnected } from '../format';
import { recorderQuery } from '../requests';

/**
 * The next step under an empty Calls list: where calls come from. Without a connected source the
 * place to connect one is Admin > Integrations; with Granola connected, calls arrive on the next
 * import. Nothing is shown until the recorder status has answered, so it never flashes.
 */
export function ConnectSource() {
  const project = useProjectSlug();
  const recorder = useQuery(recorderQuery(project));
  if (recorder.data === undefined) return null;
  if (granolaConnected(recorder.data.connections))
    return (
      <span className="mt-1 block text-sm">
        Granola is connected, so calls appear here after the next import.
      </span>
    );
  return (
    <span className="mt-1 block text-sm">
      Calls come from Granola and from Google Meet or Zoom recordings. Connect a source in{' '}
      <Link
        to="/admin/$section"
        params={{ section: 'integrations' }}
        className="text-accent-ink hover:underline"
      >
        Admin &gt; Integrations
      </Link>{' '}
      (an admin does this once).
    </span>
  );
}
