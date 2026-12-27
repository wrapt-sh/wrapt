import type { ThreadOptions } from '../types';

/** The options a model-controls test reads: fictional models. */
export const options = {
  agents: [
    {
      agent: 'claude',
      label: 'Claude Code',
      models: ['opus-5-5', 'sonnet-5-5'],
      model_options: [
        {
          id: 'opus-5-5',
          label: 'Opus 5.5',
          efforts: ['low', 'medium', 'high', 'xhigh', 'max'],
          default_effort: 'high',
          fast: true,
          plan_mode: true,
        },
        {
          id: 'sonnet-5-5',
          label: 'Sonnet 5.5',
          efforts: ['low', 'medium', 'high'],
          default_effort: 'medium',
          fast: false,
          plan_mode: true,
        },
      ],
      default_model: 'opus-5-5',
      autonomy: ['autonomous', 'auto', 'ask'],
      disabled_reason: null,
    },
    {
      agent: 'codex',
      label: 'Codex',
      models: ['gpt-6'],
      model_options: [
        {
          id: 'gpt-6',
          label: 'GPT-6',
          efforts: ['low', 'high'],
          default_effort: 'low',
          fast: false,
          plan_mode: false,
        },
      ],
      default_model: 'gpt-6',
      autonomy: ['autonomous'],
      disabled_reason: null,
    },
  ],
  default_agent: 'claude',
  image_channels: ['stable'],
  sizes: [],
  projects: [],
  runners: [],
  default_runner: null,
} as unknown as ThreadOptions;
