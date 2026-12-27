import { closeSync, openSync, readSync, statSync } from 'node:fs';
import { extname } from 'node:path';
import type { Attachment } from './events.ts';

// Attachments with a `path` are files threadd downloaded into the workspace (attachments_v1);
// the others are entity refs and are never listed.
export type FileAttachment = Attachment & { path: string };

// The largest image sent to a model as an image (the API's per-image limit is 5 MB of base64).
export const MAX_IMAGE_BYTES = 3_932_160; // 3.75 MB
// The most image bytes one message sends: about 21 MB of base64, under the API's 32 MB request
// limit with room for the rest of the turn. Images past it are only listed by path.
export const MAX_IMAGES_TOTAL_BYTES = 15_728_640; // 15 MB
export const IMAGE_TYPES: Readonly<Record<string, 'image/png' | 'image/jpeg' | 'image/gif' | 'image/webp'>> = {
  '.png': 'image/png', '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg', '.gif': 'image/gif', '.webp': 'image/webp',
};

export function fileAttachments(attachments: Attachment[]): FileAttachment[] {
  return attachments.filter((attachment): attachment is FileAttachment =>
    typeof attachment.path === 'string' && attachment.path.length > 0);
}

// The prompt text with the list of the files' workspace paths; the text itself when there are none.
export function promptText(text: string, files: FileAttachment[]): string {
  return files.length === 0 ? text : `${text}\n\nAttached files:\n${files.map(file => `- ${file.path}`).join('\n')}`;
}

// The image type of a file's first bytes, so a misnamed file is never sent as the wrong type
// (the API refuses a block whose bytes do not match its media type).
export function sniffImage(head: Uint8Array): 'image/png' | 'image/jpeg' | 'image/gif' | 'image/webp' | undefined {
  const at = (i: number, ...bytes: number[]) => bytes.every((b, k) => head[i + k] === b);
  if (at(0, 0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)) return 'image/png';
  if (at(0, 0xff, 0xd8, 0xff)) return 'image/jpeg';
  if (at(0, 0x47, 0x49, 0x46, 0x38)) return 'image/gif';
  if (at(0, 0x52, 0x49, 0x46, 0x46) && at(8, 0x57, 0x45, 0x42, 0x50)) return 'image/webp';
  return undefined;
}

// The files a model can look at: a known image extension, no larger than the cap, readable now,
// and bytes that are that kind of image (the media type comes from the bytes); in order, while
// their total stays within MAX_IMAGES_TOTAL_BYTES.
export function images(files: FileAttachment[]): { path: string; mediaType: string }[] {
  let total = 0;
  return files.flatMap(file => {
    if (!IMAGE_TYPES[extname(file.path).toLowerCase()]) return [];
    try {
      const stat = statSync(file.path);
      if (!stat.isFile() || stat.size > MAX_IMAGE_BYTES) return [];
      if (total + stat.size > MAX_IMAGES_TOTAL_BYTES) return [];
      const head = Buffer.alloc(12);
      const fd = openSync(file.path, 'r');
      try { readSync(fd, head, 0, 12, 0); } finally { closeSync(fd); }
      const mediaType = sniffImage(head);
      if (!mediaType) return [];
      total += stat.size;
      return [{ path: file.path, mediaType }];
    } catch { return []; }
  });
}
