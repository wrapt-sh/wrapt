import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@wrapt/ui';
import { useRef, useState } from 'react';
import { Options } from '../../look/choices';
import { AgentIcon } from '../../look/parts';
import type { AiCard } from '../credentials';
import { keyGuide, type KeyVendor } from './keys';

export interface KeysDialogProps {
  /** Whose steps to show; `null` while it is closed. */
  card: AiCard | null;
  onClose: () => void;
  /** The field the key is pasted into. */
  field: (card: AiCard) => HTMLElement | null;
}

/** "How to get a key": the steps, and a last button that puts the cursor in the field. */
export function KeysDialog({ card, onClose, field }: KeysDialogProps) {
  const [vendor, setVendor] = useState<KeyVendor>('anthropic');
  // The card stays while the dialog fades out, so its text does not change on the way.
  const [last, setLast] = useState<AiCard>('claude');
  if (card !== null && card !== last) setLast(card);
  const paste = useRef(false);
  const guide = keyGuide(last, vendor);
  return (
    <Dialog
      open={card !== null}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent
        className="ob3 ob3-modal"
        finalFocus={() => {
          const to = paste.current ? field(last) : null;
          paste.current = false;
          return to ?? true;
        }}
      >
        <div className="ob3-keys">
          <DialogTitle>{guide.title}</DialogTitle>
          <DialogDescription className="ob3-sub">{guide.sub}</DialogDescription>
          {last === 'opencode' ? (
            <Options<KeyVendor>
              two
              label="Whose key"
              value={vendor}
              onChange={setVendor}
              options={[
                {
                  value: 'anthropic',
                  title: 'Anthropic',
                  line: 'For Claude models',
                  icon: <AgentIcon agent="claude" label="Anthropic" />,
                },
                {
                  value: 'openai',
                  title: 'OpenAI',
                  line: 'For GPT models',
                  icon: <AgentIcon agent="codex" label="OpenAI" />,
                },
              ]}
            />
          ) : null}
          <ol className="ob3-how">
            {guide.steps.map((step, at) => (
              <li key={at}>
                <span>{step.text}</span>
                {step.detail === undefined ? null : <span className="ob3-hd">{step.detail}</span>}
                {step.extra}
              </li>
            ))}
          </ol>
          <p className="ob3-hn">{guide.note}</p>
          <div className="ob3-nav">
            <button type="button" className="ob3-back" onClick={onClose}>
              Close
            </button>
            <button
              type="button"
              className="ob3-cta"
              onClick={() => {
                paste.current = true;
                onClose();
              }}
            >
              {guide.done}
            </button>
          </div>
        </div>
      </DialogContent>
    </Dialog>
  );
}
