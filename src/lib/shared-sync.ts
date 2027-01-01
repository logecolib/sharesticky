// Shared notes are kept by the backend (the sync hub), which syncs them with
// their peers whether or not a window is open. A shared note's window is just
// another client of that backend copy.

import type { Sticky } from "./tauri-bridge";
import { docFromBytes, projectToContent } from "./sticky-doc";

/**
 * Does this note's window sync with the backend rather than save its document
 * itself? Shared notes do: the backend is the only writer of their document,
 * so a window cannot overwrite a newer merged state with an older one.
 */
export function syncsThroughBackend(sticky: Pick<Sticky, "sharing_tier">): boolean {
  return sticky.sharing_tier >= 1;
}

interface PreviewDeps {
  getDoc: (id: string) => Promise<Uint8Array>;
  saveContent: (id: string, content: string) => Promise<void>;
}

/**
 * Rebuild a note's preview from its saved document. The backend merges a
 * peer's change while the note's window may be closed, and it cannot render
 * the editor's JSON - the webview can.
 */
export async function refreshPreview(id: string, { getDoc, saveContent }: PreviewDeps): Promise<void> {
  const bytes = await getDoc(id);
  if (bytes.length === 0) return;
  const doc = docFromBytes(bytes);
  try {
    await saveContent(id, projectToContent(doc));
  } finally {
    doc.destroy();
  }
}
