import {
  cpSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { SDK_VERSION } from '../host.ts';
import { buildPluginWeb, describedAt, servedAs } from './index.ts';

const EXAMPLE = resolve(import.meta.dirname, '../../examples/counters');

describe('buildPluginWeb', () => {
  let folder: string;
  let root: string;
  let outDir: string;
  beforeEach(() => {
    folder = mkdtempSync(join(tmpdir(), 'plugin-build-'));
    cpSync(EXAMPLE, folder, { recursive: true });
    root = join(folder, 'web');
    outDir = join(folder, 'out');
    // Nothing is installed next to this copy.
    writeFileSync(join(root, 'tsconfig.json'), '{}');
  });
  afterEach(() => {
    rmSync(folder, { recursive: true, force: true });
  });
  const add = (file: string, text: string) => {
    writeFileSync(join(root, file), text);
  };
  const first = (text: string) => {
    const manifest = readFileSync(join(root, 'manifest.ts'), 'utf8');
    add('manifest.ts', `${text}\n${manifest}`);
  };

  it('finds the manifest above the web folder, and in the folder that is packed', () => {
    const counters = { id: 'counters', name: 'Counters', version: '1.0.0' };
    expect(describedAt(root)).toEqual(counters);
    mkdirSync(join(folder, 'package'));
    renameSync(join(folder, 'wrapt-plugin.json'), join(folder, 'package/wrapt-plugin.json'));
    expect(describedAt(root)).toEqual(counters);
  });

  it('writes the files of the package and what they are', async () => {
    const web = await buildPluginWeb({ root, outDir });
    const files = readdirSync(outDir);
    expect(web).toEqual({
      sdk: SDK_VERSION,
      entry: expect.stringMatching(/^entry-.+\.js$/) as string,
      preload: expect.any(Array) as string[],
      styles: [expect.stringMatching(/^style-.+\.css$/) as string],
      modules: [
        {
          id: 'counters',
          label: 'Counters',
          icon: 'counters',
          basePath: '/counters',
          nav: { placement: 'top', order: 200 },
          prefixes: ['CNT'],
        },
      ],
    });
    expect(files).toEqual(
      expect.arrayContaining([web.entry, ...web.preload, ...web.styles, 'plugin-web.json']),
    );
    expect(JSON.parse(readFileSync(join(outDir, 'plugin-web.json'), 'utf8'))).toEqual(web);
    expect(files).toContain('THIRD_PARTY_NOTICES.md');

    // One copy of the shared libraries, and it is not here.
    const code = files.filter((file) => file.endsWith('.js'));
    const text = code.map((file) => readFileSync(join(outDir, file), 'utf8')).join('\n');
    expect(text).toMatch(/from\s*["']react\/jsx-runtime["']/);
    expect(text).not.toContain('react.transitional.element');
    expect(servedAs({ id: 'c', name: 'C', version: '1.0.0' }, web).web?.entry).toBe(
      `/plugins/c/1.0.0/${web.entry}`,
    );
  });

  it('marks every class list and every utility rule', async () => {
    const web = await buildPluginWeb({ root, outDir });
    const css = readFileSync(join(outDir, web.styles[0] ?? ''), 'utf8');
    expect(css).toContain('.truncate:where(.wp-counters)');
    expect(css).toContain('.counters-tile{');
    // No reset and no values of the theme: those are the page's.
    expect(css).not.toMatch(/:root|box-sizing:border-box/);
  });

  it.each([
    ["import '@/shell/router';", /@\/shell\/router/],
    ["import '@wrapt/ui';", /"@wrapt\/ui" is a part of Wrapt that plugins cannot use/],
    ["import 'react-dom/client';", /of react-dom Wrapt shares react-dom/],
    [
      "import { createRoot } from 'react-dom'; console.log(createRoot);",
      /createRoot from "react-dom"/,
    ],
    [
      "import { appRouter } from '@wrapt/plugin-web-sdk'; console.log(appRouter);",
      /The SDK does not have:\n {2}appRouter/,
    ],
    ['document.title = String(window.innerWidth);', /manifest cannot be read without a page/],
  ])('refuses %s', async (line, reason) => {
    first(line);
    await expect(buildPluginWeb({ root, outDir })).rejects.toThrow(reason);
  });

  it('refuses styles that would reach the app', async () => {
    add('counters.css', '.counters-tile { top: 0 }\nbutton { top: 0 }\n.hidden { top: 0 }\n');
    await expect(buildPluginWeb({ root, outDir })).rejects.toThrow(
      /counters\.css:2: "button"\n.*counters\.css:3: "\.hidden"/,
    );
  });

  it('says what is missing', async () => {
    rmSync(join(folder, 'wrapt-plugin.json'));
    await expect(buildPluginWeb({ root, outDir })).rejects.toThrow(/no wrapt-plugin\.json/);
    rmSync(join(root, 'manifest.ts'));
    await expect(buildPluginWeb({ root, outDir, plugin: 'x' })).rejects.toThrow(/no manifest\.ts/);
  });
});
