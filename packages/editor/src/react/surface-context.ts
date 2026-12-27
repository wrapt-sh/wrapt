import { createContext } from 'react';

/** The per-instance id an editor stamps on its surface attributes ('' when the host gave none). */
export const SurfaceIdContext = createContext('');
