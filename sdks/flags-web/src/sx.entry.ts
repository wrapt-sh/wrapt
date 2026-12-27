/**
 * IIFE entry bundled as `dist/sx.js`: the tracker (`s.js`) and the flags module in one file, so a
 * script in `<head>` hides `[data-hx-exp]` before the body renders (anti-flicker, ADR-0071 7.4).
 */
import { installGlobal } from '@wrapt/analytics-web/bootstrap';
import { createFlagsModule } from './module.ts';

const hx = installGlobal({}, typeof document === 'undefined' ? null : document.currentScript);
hx.use(createFlagsModule());
