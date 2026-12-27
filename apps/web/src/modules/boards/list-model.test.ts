import { describe, expect, it } from 'vitest';
import {
  accessLabel,
  boardsSubtitle,
  FOLDER_NAME_MAX,
  folderChips,
  folderDeletedText,
  folderNameProblem,
  folderOfBoard,
  folderParam,
  listedTemplates,
  pickerTemplates,
  previewFor,
  searchTemplates,
  templateCategories,
} from './list-model';
import type { BoardFolder, BoardTemplate, TemplatePreview } from './types';

const PREVIEW: TemplatePreview = { x: 0, y: 0, width: 10, height: 10, shapes: [] };
const template = (id: string, title: string, category: string, extra = {}): BoardTemplate => ({
  id,
  kind: 'builtin',
  title,
  description: '',
  category,
  item_count: 1,
  shape: 'board',
  preview: PREVIEW,
  ref: null,
  thumbnail_file_id: null,
  owner_id: null,
  editable: false,
  ...extra,
});
const TEMPLATES = [
  template('blank', 'Blank board', 'All', { preview: null }),
  template('retro', 'Retrospective', 'Retrospectives'),
  template('kanban', 'Kanban', 'Planning'),
  template('storymap', 'User story map', 'Planning'),
  template('B-20', 'Customer discovery', 'Company', { kind: 'company', ref: 'B-20' }),
];

describe('list model (BD3 T2)', () => {
  it('words the subtitle in the singular and the plural', () => {
    expect(boardsSubtitle(1)).toBe('1 board · agents read and write here too');
    expect(boardsSubtitle(6)).toBe('6 boards · agents read and write here too');
  });

  it('takes the categories in the order the templates bring them, Blank having none', () => {
    expect(templateCategories(TEMPLATES)).toEqual(['All', 'Retrospectives', 'Planning', 'Company']);
    expect(templateCategories([])).toEqual(['All']);
  });

  it('shows Blank only under All, and narrows by category and title', () => {
    expect(pickerTemplates(TEMPLATES, 'All', '').map((t) => t.id)).toEqual([
      'blank',
      'retro',
      'kanban',
      'storymap',
      'B-20',
    ]);
    expect(pickerTemplates(TEMPLATES, 'Planning', '').map((t) => t.id)).toEqual([
      'kanban',
      'storymap',
    ]);
    expect(pickerTemplates(TEMPLATES, 'All', ' STORY ').map((t) => t.id)).toEqual(['storymap']);
    expect(pickerTemplates(TEMPLATES, 'Planning', 'retro')).toEqual([]);
  });

  it('lists every template but Blank on the Templates tab', () => {
    expect(listedTemplates(TEMPLATES, '').map((t) => t.id)).toEqual([
      'retro',
      'kanban',
      'storymap',
      'B-20',
    ]);
    expect(listedTemplates(TEMPLATES, 'discovery').map((t) => t.id)).toEqual(['B-20']);
  });

  it('searches title, description and category: every word, case-insensitively, title matches first', () => {
    const all = [
      template('blank', 'Blank board', 'All', { preview: null }),
      template('a', 'Weekly review', 'Planning', { description: 'Look back at the sprint.' }),
      template('b', 'Sprint planning', 'Planning', { description: 'Cards for the sprint.' }),
      template('c', 'Customer journey map', 'Flows', { description: 'Stages and pain points.' }),
    ];
    const ids = (q: string) => searchTemplates(all, q).map((t) => t.id);
    expect(ids('')).toEqual(['blank', 'a', 'b', 'c']);
    expect(ids('   ')).toEqual(['blank', 'a', 'b', 'c']);
    // A description match is found, but the title match comes first.
    expect(ids('SPRINT')).toEqual(['b', 'a']);
    // A category match.
    expect(ids('flows')).toEqual(['c']);
    // Every word must occur, in any of the three fields and in any order.
    expect(ids('pain  journey')).toEqual(['c']);
    expect(ids('planning sprint')).toEqual(['b', 'a']);
    expect(ids('sprint flows')).toEqual([]);
    // Without a title match the order is kept.
    expect(ids('the')).toEqual(['a', 'b']);
  });

  it('lets the picker and the Templates tab search descriptions too, keeping the Blank rules', () => {
    const withText = [
      template('blank', 'Blank board', 'All', { preview: null, description: 'An empty canvas.' }),
      template('swot', 'SWOT analysis', 'Planning', { description: 'Four frames for strengths.' }),
      template('kanban', 'Kanban', 'Planning', { description: 'Frames with cards.' }),
    ];
    expect(pickerTemplates(withText, 'All', 'frames').map((t) => t.id)).toEqual(['swot', 'kanban']);
    expect(pickerTemplates(withText, 'All', 'canvas').map((t) => t.id)).toEqual(['blank']);
    expect(pickerTemplates(withText, 'Planning', 'canvas')).toEqual([]);
    expect(listedTemplates(withText, 'canvas')).toEqual([]);
    expect(listedTemplates(withText, 'planning cards').map((t) => t.id)).toEqual(['kanban']);
  });

  it('picks the thumbnail: the template preview, Blank for an empty board, else none', () => {
    const from = (ref: string | undefined, items: number) => ({
      item_count: items,
      source: ref === undefined ? null : { kind: 'template', ref },
    });
    expect(previewFor(from('retro', 9), TEMPLATES)).toBe(PREVIEW);
    expect(previewFor(from('retro', 0), TEMPLATES)).toBeNull();
    expect(previewFor(from(undefined, 0), TEMPLATES)).toBeNull();
    expect(previewFor(from(undefined, 5), TEMPLATES)).toBeUndefined();
    expect(previewFor(from('B-20', 5), TEMPLATES)).toBe(PREVIEW);
    expect(previewFor(from('gone', 5), TEMPLATES)).toBeUndefined();
    expect(previewFor({ item_count: 5, source: { kind: 'miro' } }, TEMPLATES)).toBeUndefined();
  });

  it('names the access of a board', () => {
    expect(accessLabel({ visibility: 'org' })).toBe('Workspace');
    expect(accessLabel({ visibility: 'restricted' })).toBe('Restricted');
  });
});

const folder = (id: string, name: string, board_count: number): BoardFolder => ({
  id,
  name,
  version: 1,
  board_count,
  created_at: '2026-10-01T00:00:00Z',
  updated_at: '2026-10-01T00:00:00Z',
});
const FOLDERS = [
  folder('f-1', 'Planning', 2),
  folder('f-2', 'Retros', 1),
  folder('f-3', 'Research', 0),
];

describe('folders (BD7b C6)', () => {
  it('builds the chips: All boards, each folder with its count and a menu, No folder', () => {
    expect(folderChips(FOLDERS, {})).toEqual([
      { value: 'all', label: 'All boards', count: null, menu: false },
      { value: 'f-1', label: 'Planning', count: 2, menu: true },
      { value: 'f-2', label: 'Retros', count: 1, menu: true },
      { value: 'f-3', label: 'Research', count: 0, menu: true },
      { value: 'none', label: 'No folder', count: null, menu: false },
    ]);
  });

  it('shows the counts of All boards and No folder only when they are known', () => {
    const chips = folderChips(FOLDERS, { all: 6, none: 3 });
    expect(chips[0]?.count).toBe(6);
    expect(chips[4]?.count).toBe(3);
  });

  it('works out a missing count from the other two', () => {
    expect(folderChips(FOLDERS, { all: 6 })[4]?.count).toBe(3);
    expect(folderChips(FOLDERS, { none: 3 })[0]?.count).toBe(6);
  });

  it('maps the chip to the list filter: nothing for All boards, none, or the folder id', () => {
    expect(folderParam('all')).toBeUndefined();
    expect(folderParam('none')).toBe('none');
    expect(folderParam('f-2')).toBe('f-2');
  });

  it('finds the folder of a board, or null for none or an unknown folder', () => {
    expect(folderOfBoard({ folder_id: 'f-2' }, FOLDERS)?.name).toBe('Retros');
    expect(folderOfBoard({ folder_id: null }, FOLDERS)).toBeNull();
    expect(folderOfBoard({}, FOLDERS)).toBeNull();
    expect(folderOfBoard({ folder_id: 'gone' }, FOLDERS)).toBeNull();
  });

  it('checks a folder name as the mockup words it', () => {
    expect(folderNameProblem('', FOLDERS, null)).toBe('Use 1 to 80 characters.');
    expect(folderNameProblem('   ', FOLDERS, null)).toBe('Use 1 to 80 characters.');
    expect(folderNameProblem('x'.repeat(FOLDER_NAME_MAX + 1), FOLDERS, null)).toBe(
      'Use 1 to 80 characters.',
    );
    expect(folderNameProblem('x'.repeat(FOLDER_NAME_MAX), FOLDERS, null)).toBeNull();
    expect(folderNameProblem('  retros ', FOLDERS, null)).toBe(
      'A folder with this name already exists.',
    );
    // A folder may keep its own name (changing only the case).
    expect(folderNameProblem('RETROS', FOLDERS, 'f-2')).toBeNull();
    expect(folderNameProblem('Planning', FOLDERS, 'f-2')).toBe(
      'A folder with this name already exists.',
    );
  });

  it('words the toast of a deleted folder in the singular and the plural', () => {
    expect(folderDeletedText('Retros', 1)).toBe(
      'Folder Retros deleted. 1 board is now in No folder',
    );
    expect(folderDeletedText('Retros', 0)).toBe(
      'Folder Retros deleted. 0 boards are now in No folder',
    );
    expect(folderDeletedText('Retros', 3)).toBe(
      'Folder Retros deleted. 3 boards are now in No folder',
    );
  });
});
