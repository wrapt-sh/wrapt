import { createContext, useContext } from 'react';
import type { EditorHostServices } from '../types.ts';

/** The host services, for the React node views (they render inside the editor's portals). */
export const ServicesContext = createContext<EditorHostServices | null>(null);

export function useServices(): EditorHostServices {
  const services = useContext(ServicesContext);
  if (services === null) throw new Error('node views must render inside RichTextEditor');
  return services;
}
