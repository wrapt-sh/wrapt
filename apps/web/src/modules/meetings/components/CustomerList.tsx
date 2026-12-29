import { Button } from '@wrapt/ui';
import { useId } from 'react';
import { EntityChip, useContact, usePluginEnabled } from '@/shell/sdk';
import { relationshipLabel } from '../format';
import { useMeetingWrites } from '../hooks/useMeetingWrites';
import { companiesOf, type MeetingDetail } from '../types';

/**
 * "Larkspur (larkspur.example) is not in the CRM": Add makes the company, Not relevant stops the
 * suggestion for good. Only the meeting's owner or an admin decides (`can_decide_crm`).
 */
function CrmPrompt({
  meeting,
  suggestion,
}: {
  meeting: MeetingDetail;
  suggestion: { domain: string; derived_name: string };
}) {
  const writes = useMeetingWrites(meeting.key);
  const reasonId = useId();
  const may = meeting.capabilities.can_decide_crm === true;
  const off = !may || writes.pending;
  return (
    <div
      role="group"
      aria-label="Add to CRM"
      className="flex flex-col gap-1.5 rounded-md border border-line-2 bg-surface px-2.5 py-2 text-sm"
    >
      <span>
        <b className="font-medium">{suggestion.derived_name}</b> ({suggestion.domain}) is not in the
        CRM
      </span>
      <div className="flex items-center gap-1.5">
        <Button
          size="sm"
          variant="primary"
          disabled={off}
          aria-describedby={may ? undefined : reasonId}
          title={may ? undefined : NOT_ALLOWED}
          onClick={() => {
            void writes.addToCrm(suggestion.domain, suggestion.derived_name);
          }}
        >
          Add
        </Button>
        <Button
          size="sm"
          disabled={off}
          aria-describedby={may ? undefined : reasonId}
          title={may ? undefined : NOT_ALLOWED}
          onClick={() => {
            void writes.dismissCrm(suggestion.domain);
          }}
        >
          Not relevant
        </Button>
      </div>
      {!may && (
        <span id={reasonId} className="text-xs text-fg-3">
          {NOT_ALLOWED}
        </span>
      )}
      {writes.notice && (
        <span role="alert" className="text-xs text-bad-ink">
          {writes.notice.text}
        </span>
      )}
    </div>
  );
}

const NOT_ALLOWED = 'Only the meeting owner or an admin can decide this.';

/** A company as a chip where it opens for the reader (the CRM, or its panel), else its name. */
function Company({ refId, name }: { refId: string; name: string }) {
  const { opens } = useContact(refId);
  return opens ? (
    <EntityChip refId={refId} title={name} className="min-w-0" />
  ) : (
    <span className="min-w-0 truncate text-sm">{name}</span>
  );
}

/**
 * The Customer section's rows: each company with its relationship, then the "Add to CRM" prompts.
 * There are no prompts while the CRM plugin is not enabled (PL7).
 */
export function CustomerList({ meeting }: { meeting: MeetingDetail }) {
  const crm = usePluginEnabled('crm');
  const companies = companiesOf(meeting);
  const suggestions = crm ? (meeting.crm_suggestions ?? []) : [];
  return (
    <div className="flex flex-col gap-1.75">
      {companies.map((c) => (
        <div key={c.ref || c.name} className="flex min-w-0 items-center gap-2">
          <Company refId={c.ref} name={c.name} />
          <span className="ml-auto text-sm whitespace-nowrap text-fg-3">
            {relationshipLabel(c.relationship)}
          </span>
        </div>
      ))}
      {suggestions.map((s) => (
        <CrmPrompt key={s.domain} meeting={meeting} suggestion={s} />
      ))}
    </div>
  );
}
