/** IIFE entry bundled as `dist/s.js`. */
import { installGlobal } from './bootstrap.ts';

installGlobal({}, typeof document === 'undefined' ? null : document.currentScript);
