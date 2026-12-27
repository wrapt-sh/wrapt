/**
 * What a Product analytics screen says when the analytics store (ClickHouse) is not set up on this
 * server or cannot be reached (`503`). Nothing the person did caused it, so the text says what is
 * missing and what an administrator does about it, in plain words.
 */
export function StoreUnavailable({ what = 'This screen' }: { what?: string }) {
  return (
    <div role="alert" className="flex max-w-prose flex-col gap-1 text-md">
      <p className="font-medium text-fg">Analytics storage isn&apos;t set up on this server</p>
      <p className="text-fg-3">
        {what} reads events from the analytics database (ClickHouse), and this server has none
        connected, or cannot reach it. An administrator adds its address to the server&apos;s
        configuration and restarts Wrapt. Until then events are not recorded and there is nothing to
        show.
      </p>
    </div>
  );
}
