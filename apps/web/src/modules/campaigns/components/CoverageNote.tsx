import { Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Lock } from 'lucide-react';
import { measurementQuery } from '../api';
import { coverageLabel, formatCount, NO_CONSENT_TEXT } from '../measure-model';
import type { Coverage } from '../types';

/** The coverage line in words: the API's label when it sends one, else the counts. */
export function coverageText(coverage: Coverage, corrections: number): string {
  const label = coverageLabel(coverage.label);
  const parts: string[] = [];
  if (label !== undefined) {
    parts.push(`Coverage: ${label}.`);
  } else {
    const unconsented = coverage.events.all_conversions - coverage.events.by_consented;
    parts.push(
      `${formatCount(coverage.events.by_consented)} of ${formatCount(coverage.events.all_conversions)} conversion events come from consented visitors.`,
    );
    if (unconsented > 0)
      parts.push(
        `${formatCount(unconsented)} ${unconsented === 1 ? 'event' : 'events'}: ${NO_CONSENT_TEXT}.`,
      );
    parts.push(
      `${formatCount(coverage.persons.converted_no_tracked_touch)} converting ${coverage.persons.converted_no_tracked_touch === 1 ? 'person has' : 'people have'} no tracked touch.`,
    );
  }
  if (corrections > 0)
    parts.push(
      `${formatCount(corrections)} ${corrections === 1 ? 'correction' : 'corrections'} applied.`,
    );
  parts.push('Attribution is observational.');
  return parts.join(' ');
}

/** The faint line under the funnel (mockup `cpLeads` footnote): what the figures cover. */
export function CoverageNote({ campaignKey }: { campaignKey: string }) {
  const measurement = useQuery(measurementQuery(campaignKey));
  const m = measurement.data;
  if (m === undefined) return null;
  return (
    <p className="flex items-start gap-1.5 text-[12.5px] text-fg-3">
      <Icon icon={Lock} size={14} className="mt-0.5 flex-none" />
      <span>{coverageText(m.coverage, m.corrections)}</span>
    </p>
  );
}
