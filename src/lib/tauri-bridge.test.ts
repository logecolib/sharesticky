import { beforeEach, describe, expect, it, vi } from "vitest";

// The bridge is now a thin invoke() layer over Rust commands. What's worth
// checking here is the command name and argument shape; the SQL behaviour it
// used to build (column whitelist, updated_at stamping, zero/empty handling)
// moved into Rust and is tested there (src-tauri storage::repo).
// vi.mock is hoisted above the file, so the mock fn must be hoisted too.
const { invoke } = vi.hoisted(() => ({ invoke: vi.fn(() => Promise.resolve()) }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import {
  receiveSharedSticky,
  syncWindowClosed,
  moveStickyTo,
  createSticky,
  deleteSticky,
  getAllStickies,
  getStickyDoc,
  saveStickyDoc,
  sendSyncFrame,
  sharingJoin,
  sharingEndpointId,
  updateSticky,
  updateStickyWindowState,
} from "./tauri-bridge";

beforeEach(() => invoke.mockClear());

function lastCall(): [string, unknown] {
  const calls = invoke.mock.calls;
  return calls[calls.length - 1] as unknown as [string, unknown];
}

describe("getAllStickies", () => {
  it("calls the list command", async () => {
    await getAllStickies();
    expect(lastCall()[0]).toBe("list_stickies");
  });
});

describe("createSticky", () => {
  it("passes the colour to the create command", async () => {
    await createSticky("#c8e6c9");
    expect(lastCall()).toEqual(["create_sticky", { color: "#c8e6c9" }]);
  });

  it("defaults the colour when none is given", async () => {
    await createSticky();
    const [cmd, args] = lastCall();
    expect(cmd).toBe("create_sticky");
    expect((args as { color: string }).color).toBeTruthy();
  });
});

describe("updateSticky", () => {
  it("sends the edit as a patch under the sticky id", async () => {
    await updateSticky("abc", { color: "#fff", content: "hi" });
    expect(lastCall()).toEqual([
      "update_sticky",
      { id: "abc", patch: { color: "#fff", content: "hi" } },
    ]);
  });
});

describe("updateStickyWindowState", () => {
  // A distinct command so Rust knows not to stamp updated_at (which would
  // reorder the manager on open/drag).
  it("uses the window-state command, not the edit command", async () => {
    await updateStickyWindowState("abc", { position_x: 5, is_open: 1 });
    expect(lastCall()).toEqual([
      "update_sticky_window_state",
      { id: "abc", patch: { position_x: 5, is_open: 1 } },
    ]);
  });
});

describe("deleteSticky", () => {
  it("names the sticky to delete", async () => {
    await deleteSticky("abc");
    expect(lastCall()).toEqual(["delete_sticky", { id: "abc" }]);
  });
});

describe("getStickyDoc", () => {
  it("returns the note's Yjs bytes as a Uint8Array", async () => {
    invoke.mockResolvedValueOnce([1, 2, 3] as never);
    const bytes = await getStickyDoc("abc");
    expect(lastCall()).toEqual(["get_sticky_doc", { id: "abc" }]);
    expect(bytes).toEqual(new Uint8Array([1, 2, 3]));
  });
});

describe("saveStickyDoc", () => {
  it("sends the doc bytes (as a number array) and the content projection", async () => {
    await saveStickyDoc("abc", new Uint8Array([9, 8, 7]), '{"type":"doc"}');
    expect(lastCall()).toEqual([
      "save_sticky_doc",
      { id: "abc", bytes: [9, 8, 7], content: '{"type":"doc"}' },
    ]);
  });
});

describe("sharing", () => {
  it("asks for our endpoint id", async () => {
    await sharingEndpointId();
    expect(lastCall()[0]).toBe("sharing_endpoint_id");
  });

  it("joins a shared note through the peer that shared it", async () => {
    await sharingJoin("PEER", "note1");
    expect(lastCall()).toEqual(["sharing_join", { peerId: "PEER", noteId: "note1" }]);
  });

  it("sends a sync frame as a number array under its note id", async () => {
    await sendSyncFrame("note1", new Uint8Array([1, 2, 3]));
    expect(lastCall()).toEqual(["send_sync_frame", { noteId: "note1", frame: [1, 2, 3] }]);
  });

  it("tells the backend a shared note's window closed", async () => {
    await syncWindowClosed("note1");
    expect(lastCall()).toEqual(["sync_window_closed", { noteId: "note1" }]);
  });

  it("receives a shared note by id", async () => {
    await receiveSharedSticky("note1");
    expect(lastCall()).toEqual(["receive_shared_sticky", { id: "note1" }]);
  });

  it("moves a note to one desktop", async () => {
    await moveStickyTo("note1", "{DESK}");
    expect(lastCall()).toEqual(["move_sticky_to", { stickyId: "note1", desktopId: "{DESK}" }]);
  });
});
