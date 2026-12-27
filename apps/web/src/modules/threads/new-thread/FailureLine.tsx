import { useRouter } from '@tanstack/react-router';

const RUNNERS_HREF = '/admin/threads.runners';
const RUNNERS_PHRASE = 'Admin > Runners';

/**
 * A refusal's sentence with "Admin > Runners" as a link to that page, where the server says to
 * choose a runner (`runner_unconfigured`). Any other sentence is shown as it is.
 */
export function FailureText({ text }: { text: string }) {
  const router = useRouter();
  const at = text.indexOf(RUNNERS_PHRASE);
  if (at < 0) return <>{text}</>;
  return (
    <>
      {text.slice(0, at)}
      <a
        href={RUNNERS_HREF}
        onClick={(event) => {
          // Keep the single-page navigation; the Admin route is outside this module's tree.
          if (event.metaKey || event.ctrlKey || event.shiftKey || event.button !== 0) return;
          event.preventDefault();
          router.history.push(RUNNERS_HREF);
        }}
        className="text-accent-ink underline underline-offset-2"
      >
        {RUNNERS_PHRASE}
      </a>
      {text.slice(at + RUNNERS_PHRASE.length)}
    </>
  );
}
