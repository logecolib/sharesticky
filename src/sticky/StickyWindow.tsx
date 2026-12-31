import { useEffect, useState, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, emit } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import * as Y from "yjs";
import StickyDragHandle from "./StickyDragHandle";
import StickyEditor from "./StickyEditor";
import StickyToolbar from "./StickyToolbar";
import { useStickiesStore } from "../store/stickies";
import { parseDesktopIds } from "../lib/desktop-visibility";
import { debounce, placementChangeFor, STICKY_UPDATED_EVENT, type StickyUpdatePayload } from "../lib/sticky-sync";
import { SyncEngine } from "../lib/sync-protocol";
import {
  docFromBytes,
  encodeDoc,
  projectToContent,
  seedDocFromContent,
} from "../lib/sticky-doc";
import {
  moveStickyToDesktop,
  setStickyDesktops,
  getCurrentDesktopId,
  getStickyDoc,
  saveStickyDoc,
  sendSyncFrame,
  onSyncFrame,
} from "../lib/tauri-bridge";
import type { Sticky } from "../lib/tauri-bridge";
import "../styles/sticky.css";

interface StickyWindowProps {
  label: string;
}

function StickyWindow({ label }: StickyWindowProps) {
  const stickyId = label.replace("sticky-", "");
  const loadStickies = useStickiesStore((s) => s.loadStickies);
  const loaded = useStickiesStore((s) => s.loaded);
  const getSticky = useStickiesStore((s) => s.getSticky);
  const updateStickyMeta = useStickiesStore((s) => s.updateStickyMeta);
  const applyRemoteUpdate = useStickiesStore((s) => s.applyRemoteUpdate);
  const [sticky, setSticky] = useState<Sticky | undefined>();
  const [ydoc, setYdoc] = useState<Y.Doc | null>(null);

  useEffect(() => {
    if (!loaded) loadStickies();
  }, [loaded, loadStickies]);

  // Load (or lazily create) this note's Yjs document. Runs once: guarded by
  // `ydoc` so store updates to `sticky` (colour, desktop) don't rebuild it.
  useEffect(() => {
    if (!sticky || ydoc) return;
    let cancelled = false;
    (async () => {
      const bytes = await getStickyDoc(stickyId).catch(() => new Uint8Array());
      if (cancelled) return;
      let doc: Y.Doc;
      if (bytes.length > 0) {
        doc = docFromBytes(bytes);
      } else {
        // First time for this note: migrate its stored TipTap JSON into a doc
        // and persist immediately, so `yjs_state` becomes the source of truth.
        doc = seedDocFromContent(sticky.content);
        await saveStickyDoc(stickyId, encodeDoc(doc), projectToContent(doc)).catch((e) =>
          console.error("seed sticky doc:", e),
        );
      }
      if (cancelled) {
        doc.destroy();
        return;
      }
      setYdoc(doc);
    })();
    return () => {
      cancelled = true;
    };
  }, [sticky, stickyId, ydoc]);

  // Persist edits (debounced) and announce the derived preview to the manager.
  useEffect(() => {
    if (!ydoc) return;
    const save = debounce(() => {
      const content = projectToContent(ydoc);
      saveStickyDoc(stickyId, encodeDoc(ydoc), content).catch((e) =>
        console.error("save sticky doc:", e),
      );
      // The manager updates its preview + re-sorts off this event (unchanged bus).
      emit(STICKY_UPDATED_EVENT, {
        id: stickyId,
        changes: { content, updated_at: Date.now() },
      }).catch(() => {});
    }, 400);

    ydoc.on("update", save);
    return () => {
      ydoc.off("update", save);
      save.cancel();
      // Best-effort flush of the final state on unmount/close.
      saveStickyDoc(stickyId, encodeDoc(ydoc), projectToContent(ydoc)).catch(() => {});
    };
  }, [ydoc, stickyId]);

  // Live sharing: while this note is shared, sync its Yjs doc with connected
  // peers. The engine sends local edits out and applies inbound frames; the
  // persistence effect above then saves whatever it merges and updates the
  // manager preview, so remote edits are stored and shown like local ones.
  useEffect(() => {
    if (!ydoc || !sticky || sticky.sharing_tier < 1) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    const engine = new SyncEngine(ydoc, (frame) => {
      sendSyncFrame(stickyId, frame).catch((e) => console.error("sendSyncFrame:", e));
    });
    onSyncFrame(({ noteId, frame }) => {
      if (noteId === stickyId) engine.receive(frame);
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });

    // Bootstrap the handshake across the connect race: a peer session may not
    // exist yet when we first announce (dial is async), and both sides must send
    // step-1 for a full two-way catch-up. Re-announcing a few times covers that;
    // repeat step-1s are idempotent, and live updates carry edits afterwards.
    engine.start();
    let ticks = 0;
    const bootstrap = setInterval(() => {
      if (cancelled || ticks >= 10) {
        clearInterval(bootstrap);
        return;
      }
      ticks += 1;
      engine.start();
    }, 2000);

    return () => {
      cancelled = true;
      clearInterval(bootstrap);
      unlisten?.();
      engine.destroy();
    };
  }, [ydoc, sticky?.sharing_tier, stickyId]);

  // Destroy the doc when the window goes away.
  useEffect(() => () => ydoc?.destroy(), [ydoc]);

  useEffect(() => {
    if (loaded) setSticky(getSticky(stickyId));
  }, [loaded, stickyId, getSticky]);

  useEffect(() => {
    const unsub = useStickiesStore.subscribe((state) => {
      const updated = state.stickies.get(stickyId);
      if (updated) setSticky(updated);
    });
    return unsub;
  }, [stickyId]);

  // Remember where this note is and that it is showing, so a restart can put
  // it back. Dragging and resizing fire continuously, hence the debounce.
  useEffect(() => {
    if (!loaded) return;

    const window_state = useStickiesStore.getState().updateWindowState;
    const window = getCurrentWindow();
    const save = debounce((partial: Parameters<typeof window_state>[1]) => {
      window_state(stickyId, partial);
    }, 400);

    const saveGeometry = async () => {
      try {
        // outerPosition and innerSize report *physical* pixels, while the
        // window builder that restores them takes *logical* ones. On a scaled
        // display those differ, and saving physical values would make every
        // restore land in the wrong place - then save that wrong place back,
        // so the note walks across the screen a little further each restart.
        const scale = await window.scaleFactor();
        const [physicalPos, physicalSize] = await Promise.all([
          window.outerPosition(),
          window.innerSize(),
        ]);
        const pos = physicalPos.toLogical(scale);
        const size = physicalSize.toLogical(scale);

        save({
          position_x: pos.x,
          position_y: pos.y,
          width: size.width,
          height: size.height,
        });
      } catch {
        // Window is going away; nothing worth saving.
      }
    };

    // Mark it open now, in case this window was restored or opened directly.
    window_state(stickyId, { is_open: 1 });

    const unlistenMoved = window.onMoved(saveGeometry);
    const unlistenResized = window.onResized(saveGeometry);

    return () => {
      save.cancel();
      unlistenMoved.then((fn) => fn());
      unlistenResized.then((fn) => fn());
    };
  }, [loaded, stickyId]);

  // "Move to" is handled in Rust, which then announces the new assignment.
  // Take it, so the next desktop menu ticks the right desktop.
  useEffect(() => {
    const unlisten = listen<StickyUpdatePayload>(STICKY_UPDATED_EVENT, (event) => {
      const change = placementChangeFor(event.payload, stickyId);
      if (change) applyRemoteUpdate(change);
    });
    return () => { unlisten.then((fn) => fn()); };
  }, [stickyId, applyRemoteUpdate]);

  // Handle desktop menu actions from the Rust global on_menu_event handler
  useEffect(() => {
    const unlisten = listen<{ sticky_id: string; desktop_id: string }>(
      "desktop-menu-action",
      async (event) => {
        const { sticky_id, desktop_id } = event.payload;
        if (sticky_id !== stickyId) return;

        const currentSticky = useStickiesStore.getState().stickies.get(stickyId);
        if (!currentSticky) return;

        const assigned = parseDesktopIds(currentSticky.desktop_id);
        const isAll = assigned.has("*");

        if (desktop_id === "*") {
          // Toggle "All desktops"
          if (isAll) {
            const currentId = await getCurrentDesktopId().catch(() => "");
            await updateStickyMeta(stickyId, { desktop_id: currentId });
            await setStickyDesktops(stickyId, []).catch(() => {});
          } else {
            await updateStickyMeta(stickyId, { desktop_id: "*" });
            await setStickyDesktops(stickyId, ["*"]).catch(() => {});
          }
        } else {
          // Toggle a specific desktop
          const newSet = new Set(assigned);
          newSet.delete("*");
          if (assigned.has(desktop_id) && !isAll) {
            newSet.delete(desktop_id);
          } else {
            newSet.add(desktop_id);
          }
          const newIds = Array.from(newSet);

          if (newIds.length === 0) {
            // Last desktop unselected → delete the sticky entirely
            const deleteSticky = useStickiesStore.getState().deleteSticky;
            await setStickyDesktops(stickyId, []).catch(() => {});
            await deleteSticky(stickyId);
            await getCurrentWindow().close();
            return;
          }

          await updateStickyMeta(stickyId, { desktop_id: newIds.join(",") });

          // If we just removed the current desktop, move window to a remaining one
          const currentDesktop = await getCurrentDesktopId().catch(() => "");
          if (currentDesktop && !newSet.has(currentDesktop)) {
            await moveStickyToDesktop(stickyId, newIds[0]).catch((err) =>
              console.error("moveStickyToDesktop:", err)
            );
          }

          await setStickyDesktops(stickyId, newIds.length > 1 ? newIds : []).catch(() => {});
        }
      }
    );
    return () => { unlisten.then((fn) => fn()); };
  }, [stickyId, updateStickyMeta]);

  const handleContextMenu = useCallback(
    (e: React.MouseEvent) => {
      e.preventDefault();
      if (!sticky) return;
      // Fire and forget — the menu shows natively, events come back via listener
      invoke("show_desktop_menu", {
        stickyId,
        currentDesktopId: sticky.desktop_id || "",
      }).catch((err) => console.error("show_desktop_menu:", err));
    },
    [sticky, stickyId]
  );

  // Closing a note hides it; it is not deleted. Record that so a restart does
  // not bring back something the user deliberately put away.
  const handleClose = useCallback(async () => {
    // Window state, not an edit - closing a note must not reorder the manager.
    await useStickiesStore.getState().updateWindowState(stickyId, { is_open: 0 }).catch(() => {});
    await getCurrentWindow().close();
  }, [stickyId]);

  if (!sticky || !ydoc) {
    return (
      <div className="sticky-window" style={{ backgroundColor: sticky?.color ?? "#fff9c4" }}>
        <StickyDragHandle />
        <div className="sticky-editor" style={{ padding: 12, opacity: 0.5 }}>Loading...</div>
      </div>
    );
  }

  return (
    <div className="sticky-window" style={{ backgroundColor: sticky.color }} onContextMenu={handleContextMenu}>
      <StickyDragHandle onClose={handleClose} />
      <StickyEditor doc={ydoc} />
      <StickyToolbar stickyId={stickyId} currentColor={sticky.color} pinned={sticky.pinned} />
    </div>
  );
}

export default StickyWindow;
