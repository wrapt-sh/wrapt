import { migrateLegacyStorage } from './legacy-storage';

// Imported first by `main.tsx`: ES modules run in import order, so the keys are moved before any
// other module reads storage.
migrateLegacyStorage();
