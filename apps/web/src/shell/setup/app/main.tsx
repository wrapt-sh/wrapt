import './app.css';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { AppSetup } from './AppSetup';
import { desktopHost } from './host';

/** The desktop app's own page (`apps/desktop/shell-ui/setup/`, built by `vite.app.config.ts`). */
const root = document.getElementById('root');
if (root !== null) {
  createRoot(root).render(
    <StrictMode>
      <AppSetup host={desktopHost} search={window.location.search} />
    </StrictMode>,
  );
}
