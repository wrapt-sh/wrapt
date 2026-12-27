/** IIFE entry bundled as `dist/f.js`: registers the forms module with the loaded tracker. */
import { forms } from './forms.ts';
import { registerModule } from './register.ts';

registerModule(forms);
