/** IIFE entry bundled as `dist/a.js`: registers autocapture with the loaded tracker. */
import { autocapture } from './autocapture.ts';
import { registerModule } from './register.ts';

registerModule(autocapture);
