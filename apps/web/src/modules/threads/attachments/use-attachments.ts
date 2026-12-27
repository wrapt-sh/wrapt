import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { MAX_ATTACHMENT_BYTES, uploadThreadFile } from './upload';

export const MAX_ATTACHMENTS = 10;
export const OUTDATED_IMAGE_REASON = 'Restart the thread on a newer machine image to use this';

export interface AttachmentItem {
  id: string;
  name: string;
  size: number;
  status: 'uploading' | 'ready' | 'failed';
  fileId?: string;
  error?: string;
}

/** Why *Attach files* is disabled: the machine announced its capabilities without `attachments_v1`. */
export function attachDisabledReason(
  sandbox: { capabilities?: readonly string[] | null } | null | undefined,
): string | undefined {
  const capabilities = sandbox?.capabilities;
  if (!capabilities) return undefined;
  return capabilities.includes('attachments_v1') ? undefined : OUTDATED_IMAGE_REASON;
}

/** What a batch upload ended with: the ready files' ids in order, and the files that failed. */
export interface UploadOutcome {
  fileIds: string[];
  failures: { id: string; name: string; error: string }[];
}

export interface Attachments {
  items: AttachmentItem[];
  /** A refusal from the last `add` (too many files); the composer shows it. */
  message: string | undefined;
  add: (files: readonly File[]) => void;
  remove: (id: string) => void;
  retry: (id: string) => void;
  /** New thread: uploads the held files against the key of the created thread. */
  uploadAll: (threadKey: string) => Promise<UploadOutcome>;
  /** The ready files' ids, in order. */
  fileIds: string[];
  /** Any file is uploading or failed: send waits. */
  blocked: boolean;
  /** Drops the files a sent message carried; files added meanwhile stay. */
  discard: (fileIds: readonly string[]) => void;
  clear: () => void;
}

const outcome = (items: readonly AttachmentItem[]): UploadOutcome => ({
  fileIds: items.flatMap((i) => (i.status === 'ready' && i.fileId ? [i.fileId] : [])),
  failures: items
    .filter((i) => i.status === 'failed')
    .map((i) => ({ id: i.id, name: i.name, error: i.error ?? 'The upload failed.' })),
});

interface Entry {
  file: File;
  controller?: AbortController;
}

/**
 * A composer's attachment list. With a `threadKey` (follow-up) a file uploads at once; without
 * one (new thread) it waits for `uploadAll(key)`.
 */
export function useAttachments(threadKey?: string): Attachments {
  const [items, setItems] = useState<AttachmentItem[]>([]);
  const [message, setMessage] = useState<string | undefined>();
  const entries = useRef(new Map<string, Entry>());
  const itemsRef = useRef<AttachmentItem[]>([]);
  const counter = useRef(0);
  const uploadedTo = useRef<string | undefined>(undefined);

  const commit = useCallback((next: AttachmentItem[]) => {
    itemsRef.current = next;
    setItems(next);
  }, []);
  const patch = useCallback(
    (id: string, change: Partial<AttachmentItem>) => {
      commit(itemsRef.current.map((i) => (i.id === id ? { ...i, ...change } : i)));
    },
    [commit],
  );

  const upload = useCallback(
    async (id: string, key: string) => {
      const entry = entries.current.get(id);
      if (!entry) return;
      const controller = new AbortController();
      entry.controller = controller;
      patch(id, { status: 'uploading' });
      try {
        const done = await uploadThreadFile(key, entry.file, { signal: controller.signal });
        if (controller.signal.aborted) return;
        commit(
          itemsRef.current.map((i) => {
            if (i.id !== id) return i;
            const ready: AttachmentItem = { ...i, status: 'ready', fileId: done.fileId };
            delete ready.error;
            return ready;
          }),
        );
      } catch (error) {
        if (controller.signal.aborted) return;
        patch(id, {
          status: 'failed',
          error: error instanceof Error ? error.message : 'The upload failed.',
        });
      }
    },
    [commit, patch],
  );

  const add = useCallback(
    (files: readonly File[]) => {
      const room = MAX_ATTACHMENTS - itemsRef.current.length;
      const accepted = files.slice(0, Math.max(room, 0));
      setMessage(
        accepted.length < files.length
          ? `You can attach at most ${String(MAX_ATTACHMENTS)} files. ${String(files.length - accepted.length)} not added.`
          : undefined,
      );
      if (accepted.length === 0) return;
      const created = accepted.map((file) => {
        counter.current += 1;
        const id = `att-${String(counter.current)}`;
        entries.current.set(id, { file });
        // A file over the limit fails at once, held or not: it never uploads.
        if (file.size > MAX_ATTACHMENT_BYTES) {
          const item: AttachmentItem = {
            id,
            name: file.name,
            size: file.size,
            status: 'failed',
            error: `“${file.name}” is over 25 MB. Choose a smaller file.`,
          };
          return item;
        }
        const item: AttachmentItem = {
          id,
          name: file.name,
          size: file.size,
          // Held files (new thread) wait for `uploadAll`; they have no `fileId` until then.
          status: threadKey === undefined ? 'ready' : 'uploading',
        };
        return item;
      });
      commit([...itemsRef.current, ...created]);
      if (threadKey !== undefined) {
        for (const item of created)
          if (item.status === 'uploading') void upload(item.id, threadKey);
      }
    },
    [commit, threadKey, upload],
  );

  const remove = useCallback(
    (id: string) => {
      entries.current.get(id)?.controller?.abort();
      entries.current.delete(id);
      setMessage(undefined);
      commit(itemsRef.current.filter((i) => i.id !== id));
    },
    [commit],
  );

  const retry = useCallback(
    (id: string) => {
      // A held file retries against the thread `uploadAll` created.
      const key = threadKey ?? uploadedTo.current;
      if (key !== undefined) void upload(id, key);
    },
    [threadKey, upload],
  );

  const uploadAll = useCallback(
    async (key: string): Promise<UploadOutcome> => {
      uploadedTo.current = key;
      const pending = itemsRef.current.filter(
        (i) => i.fileId === undefined && i.size <= MAX_ATTACHMENT_BYTES,
      );
      await Promise.all(pending.map((i) => upload(i.id, key)));
      return outcome(itemsRef.current);
    },
    [upload],
  );

  const discard = useCallback(
    (fileIds: readonly string[]) => {
      const sent = new Set(fileIds);
      const kept = itemsRef.current.filter((i) => i.fileId === undefined || !sent.has(i.fileId));
      for (const item of itemsRef.current)
        if (!kept.includes(item)) entries.current.delete(item.id);
      commit(kept);
    },
    [commit],
  );

  const clear = useCallback(() => {
    for (const entry of entries.current.values()) entry.controller?.abort();
    entries.current.clear();
    setMessage(undefined);
    commit([]);
  }, [commit]);

  useEffect(
    () => () => {
      for (const entry of entries.current.values()) entry.controller?.abort();
    },
    [],
  );

  const fileIds = useMemo(() => outcome(items).fileIds, [items]);
  const blocked = items.some((i) => i.status !== 'ready');

  return { items, message, add, remove, retry, uploadAll, fileIds, blocked, discard, clear };
}
