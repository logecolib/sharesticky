import { describe, expect, it } from "vitest";
import * as Y from "yjs";
import { SyncEngine } from "./sync-protocol";
import { projectToContent } from "./sticky-doc";

// Shared notes are kept by the backend in yrs (the Rust port of Yjs), and the
// windows sync with it. These bytes come from the Rust suite
// (produces_the_step2_the_webview_is_tested_against in note_doc.rs): a note
// with one paragraph, written by yrs. If yrs and the webview disagree about the
// wire format or the document shape, this fails.
const RUST_STEP2 =
  "01330103010007010764656661756c7403097061726167726170680700010006040001010f68656c6c6f2066726f6d207275737400";

function hex(s: string): Uint8Array {
  return new Uint8Array(s.match(/../g)!.map((b) => parseInt(b, 16)));
}

describe("sync with the Rust backend", () => {
  it("applies a step2 written by yrs and shows its text in the editor's shape", () => {
    const doc = new Y.Doc();
    const engine = new SyncEngine(doc, () => {});

    engine.receive(hex(RUST_STEP2));

    expect(JSON.parse(projectToContent(doc))).toEqual({
      type: "doc",
      content: [{ type: "paragraph", content: [{ type: "text", text: "hello from rust" }] }],
    });
  });
});
