/** IIFE entry bundled as `dist/x.js`: registers the flags module with the loaded tracker. */
import { createFlagsModule } from './module.ts';
import { registerModule } from './register.ts';

registerModule(createFlagsModule());
