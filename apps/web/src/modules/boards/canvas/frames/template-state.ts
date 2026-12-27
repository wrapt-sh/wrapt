import { Cell } from '../board-ui';

/** The frame the "Save as template" dialog is open for, or `null` (one board is open at a time). */
export interface FrameTemplateRequest {
  frameId: string;
  title: string;
}

export const frameTemplateRequest = new Cell<FrameTemplateRequest | null>(null);
