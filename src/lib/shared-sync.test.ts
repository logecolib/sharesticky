import { describe, expect, it, vi } from "vitest";
import { prosemirrorJSONToYDoc } from "y-prosemirror";
import { getSchema } from "@tiptap/core";
import { editorExtensions } from "../sticky/editor-extensions";
import { DOC_FIELD, encodeDoc } from "./sticky-doc";
import { refreshPreview, syncsThroughBackend } from "./shared-sync";

const schema = getSchema(editorExtensions);

function savedNote(text: string): Uint8Array {
  const doc = prosemirrorJSONToYDoc(
    schema,
    { type: "doc", content: [{ type: "paragraph", content: [{ type: "text", text }] }] },
    DOC_FIELD,
  );
  return encodeDoc(doc);
}

describe("syncsThroughBackend", () => {
  // The backend keeps shared notes' documents, so their windows sync with it
  // instead of saving the document themselves.
  it("is true for a shared note", () => {
    expect(syncsThroughBackend({ sharing_tier: 1 })).toBe(true);
  });

  it("is false for a private note, which keeps saving itself", () => {
    expect(syncsThroughBackend({ sharing_tier: 0 })).toBe(false);
  });
});

describe("refreshPreview", () => {
  // A change merged in the background (its window closed) is saved by the
  // backend, which cannot render the preview. The manager rebuilds it.
  it("saves the preview of the note's saved document", async () => {
    const getDoc = vi.fn().mockResolvedValue(savedNote("from the other desk"));
    const saveContent = vi.fn().mockResolvedValue(undefined);

    await refreshPreview("n1", { getDoc, saveContent });

    expect(getDoc).toHaveBeenCalledWith("n1");
    const [id, content] = saveContent.mock.calls[0];
    expect(id).toBe("n1");
    expect(JSON.parse(content)).toEqual({
      type: "doc",
      content: [{ type: "paragraph", content: [{ type: "text", text: "from the other desk" }] }],
    });
  });

  it("does nothing for a note with no saved document", async () => {
    const saveContent = vi.fn();

    await refreshPreview("n1", { getDoc: vi.fn().mockResolvedValue(new Uint8Array()), saveContent });

    expect(saveContent).not.toHaveBeenCalled();
  });

});
