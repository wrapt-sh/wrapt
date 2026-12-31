/**
 * The one copy of the libraries that the app and its plugins share. A plugin's file imports `react`;
 * the page's import map leads that to a small file (`vite-plugin-host.ts` makes them) which hands out
 * what is registered here. This module is loaded only when a plugin is installed.
 *
 * The list is `packages/plugin-web-sdk/shared.json`, and `shared.test.ts` compares both.
 */
import * as query from '@tanstack/react-query';
import * as router from '@tanstack/react-router';
import * as editor from '@wrapt/editor';
import { SHARED_KEY } from '@wrapt/plugin-web-sdk/host';
import * as ui from '@wrapt/ui';
import * as react from 'react';
import * as reactDom from 'react-dom';
import * as jsxRuntime from 'react/jsx-runtime';
import * as api from './api';
import * as sdk from './sdk';

export const SHARED: Readonly<Record<string, object>> = {
  react,
  'react/jsx-runtime': jsxRuntime,
  'react-dom': reactDom,
  '@tanstack/react-query': query,
  '@tanstack/react-router': router,
  '@wrapt/plugin-web-sdk': sdk,
  '@wrapt/plugin-web-sdk/api': api,
  '@wrapt/plugin-web-sdk/editor': editor,
  '@wrapt/plugin-web-sdk/ui': ui,
};

export function provideShared(): void {
  (globalThis as Record<symbol, unknown>)[Symbol.for(SHARED_KEY)] = SHARED;
}
