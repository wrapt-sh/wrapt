import { Button, Checkbox, Icon } from '@wrapt/ui';
import { Copy } from 'lucide-react';
import { notify } from '@/data/notify';
import { WriteGate } from '@/shell/states/WriteGate';
import { formatDateTime } from '../format';
import type { MoveLinks } from './api';
import { Fine, Panel, Row } from './ui';

/** Puts `text` on the clipboard; false when the browser refuses or has no clipboard. */
async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/** "One-time links" (mockup `mvReady`): each person who needs one, with Copy; Refresh links. */
export function LinksCard({
  links,
  busy,
  onRefresh,
}: {
  links: MoveLinks['links'];
  busy: boolean;
  onRefresh: () => void;
}) {
  return (
    <Panel
      title="One-time links"
      hint={
        <WriteGate>
          {(disabled) => (
            <Button variant="ghost" size="sm" disabled={disabled || busy} onClick={onRefresh}>
              Refresh links
            </Button>
          )}
        </WriteGate>
      }
    >
      <div>
        {links.map((link) => (
          <Row
            key={link.user.id}
            actions={
              <Button
                size="sm"
                aria-label={`Copy the link for ${link.user.name}`}
                onClick={() => {
                  void copyText(link.url).then((copied) => {
                    notify({ title: copied ? 'Link copied' : "Couldn't copy the link" });
                  });
                }}
              >
                <Icon icon={Copy} size={13} />
                Copy
              </Button>
            }
          >
            <b className="font-medium">{link.user.name}</b>
            <code className="text-[12.5px] text-fg-2 [overflow-wrap:anywhere]">{link.url}</code>
            <span className="text-[12.5px] text-fg-2">
              Valid until {formatDateTime(link.valid_until)}
            </span>
          </Row>
        ))}
      </div>
      <Fine>Send each link to its person. It sets a password at the new address.</Fine>
    </Panel>
  );
}

/** The keep-a-copy box and Switch (mockup `mvReady`). */
export function SwitchCard({
  keep,
  busy,
  onKeep,
  onSwitch,
}: {
  keep: boolean;
  busy: boolean;
  onKeep: (keep: boolean) => void;
  onSwitch: () => void;
}) {
  return (
    <Panel>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-2 text-md">
          <Checkbox
            aria-labelledby="move-keep-label"
            checked={keep}
            onCheckedChange={(next) => {
              onKeep(next);
            }}
          />
          <span id="move-keep-label">Keep a copy on this computer for 30 days (recommended)</span>
        </div>
        <WriteGate>
          {(disabled) => (
            <Button variant="primary" disabled={disabled || busy} onClick={onSwitch}>
              Switch to the new address
            </Button>
          )}
        </WriteGate>
      </div>
    </Panel>
  );
}
