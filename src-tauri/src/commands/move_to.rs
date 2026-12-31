//! "Move to…": put a note on exactly one other desktop, in one step.
//!
//! This is deliberately not the desktop menu's tick-box path. Unticking goes
//! through an intermediate state with no desktops at all, and the sticky window
//! treats "no desktops left" as "delete this note" - so moving by unticking one
//! desktop and ticking another could lose the note. Move replaces the stored
//! assignment instead.
//!
//! Order matters for recovery: the window moves first and the assignment is
//! saved second. If the OS refuses the move, nothing was saved. If the save
//! fails, the window is moved back. Either way the window and the stored
//! assignment never disagree for long, so the desktop monitor never fights the
//! user over where the note lives.

use crate::platform::desktop_id::{usable_desktop, DesktopId, DesktopIdError};
use crate::platform::virtual_desktops::{DesktopError, VirtualDesktops, WindowHandle};
use crate::storage::repo::{StickyPatch, StickyRepo};

#[derive(Debug, Clone, PartialEq)]
pub enum MoveError {
    /// The target is not somewhere a note can live.
    BadTarget(DesktopIdError),
    NoSuchNote(String),
    /// The OS refused to move the window. Nothing was changed.
    Desktop(DesktopError),
    /// The new assignment could not be saved. The window was moved back if
    /// it could be.
    Storage(String),
}

impl std::fmt::Display for MoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadTarget(e) => write!(f, "cannot move there: {e}"),
            Self::NoSuchNote(id) => write!(f, "no note {id}"),
            Self::Desktop(e) => write!(f, "{e}"),
            Self::Storage(e) => write!(f, "could not save the move: {e}"),
        }
    }
}

impl std::error::Error for MoveError {}

/// Move note `sticky_id` to `target`, replacing whatever desktops it was on.
///
/// `window` is the note's window if it is open; a closed note only has its
/// assignment changed, and appears on `target` when next opened.
/// Returns the stored assignment.
pub fn move_to<V: VirtualDesktops + ?Sized, R: StickyRepo + ?Sized>(
    desktops: &V,
    repo: &R,
    window: Option<WindowHandle>,
    sticky_id: &str,
    target: &str,
) -> Result<DesktopId, MoveError> {
    let target = usable_desktop(target).map_err(MoveError::BadTarget)?;
    let storage = |e: crate::storage::repo::RepoError| MoveError::Storage(e.to_string());
    if repo.get(sticky_id).map_err(storage)?.is_none() {
        return Err(MoveError::NoSuchNote(sticky_id.to_string()));
    }

    // Where the window is now, so a failed save can put it back.
    let previous = window.and_then(|w| desktops.desktop_of_window(w).ok());
    if let Some(w) = window {
        desktops.move_window_to(w, &target).map_err(MoveError::Desktop)?;
    }

    let patch = StickyPatch { desktop_id: Some(target.clone()), ..Default::default() };
    if let Err(e) = repo.update(sticky_id, &patch, false) {
        if let (Some(w), Some(back)) = (window, previous) {
            let _ = desktops.move_window_to(w, &back);
        }
        return Err(storage(e));
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::placement::ALL_DESKTOPS;
    use crate::platform::virtual_desktops::fake::FakeVirtualDesktops;
    use crate::storage::repo::{test_repo, RepoError, SqliteRepo, Sticky};

    const NOTE: &str = "7d1c9a8e-4b1f-4c55-9a0e-3f2b6d7e8a91";
    const DESK_A: &str = "{3F9D399E-C0CF-41D2-9743-5A229563DEDA}";
    const DESK_B: &str = "{0EDBDC61-DD54-40A1-B6D9-E36E5BA42B7A}";
    const NULL_DESK: &str = "{00000000-0000-0000-0000-000000000000}";
    const WINDOW: WindowHandle = WindowHandle(0x51C4);

    fn note_on(desktop_id: &str) -> Sticky {
        Sticky {
            id: NOTE.into(),
            doc_id: "doc".into(),
            content: "{}".into(),
            color: "#c8e6c9".into(),
            desktop_id: desktop_id.into(),
            position_x: 0.0,
            position_y: 0.0,
            width: 250.0,
            height: 200.0,
            pinned: 0,
            is_open: 1,
            sharing_tier: 1,
            share_key: String::new(),
            created_at: 1000,
            updated_at: 1000,
        }
    }

    fn repo_with(desktop_id: &str) -> SqliteRepo {
        let repo = test_repo();
        repo.create(&note_on(desktop_id)).unwrap();
        repo
    }

    fn stored(repo: &impl StickyRepo) -> String {
        repo.get(NOTE).unwrap().unwrap().desktop_id
    }

    /// A repository whose writes fail, to exercise recovery.
    struct WritesFail(SqliteRepo);

    impl StickyRepo for WritesFail {
        fn list(&self) -> Result<Vec<Sticky>, RepoError> {
            self.0.list()
        }
        fn create(&self, sticky: &Sticky) -> Result<(), RepoError> {
            self.0.create(sticky)
        }
        fn get(&self, id: &str) -> Result<Option<Sticky>, RepoError> {
            self.0.get(id)
        }
        fn update(&self, _: &str, _: &StickyPatch, _: bool) -> Result<(), RepoError> {
            Err(RepoError::Db("disk full".into()))
        }
        fn delete(&self, id: &str) -> Result<(), RepoError> {
            self.0.delete(id)
        }
        fn get_doc(&self, id: &str) -> Result<Option<Vec<u8>>, RepoError> {
            self.0.get_doc(id)
        }
        fn save_doc(&self, id: &str, bytes: &[u8], content: &str) -> Result<(), RepoError> {
            self.0.save_doc(id, bytes, content)
        }
    }

    mod a_successful_move {
        use super::*;

        #[test]
        fn carries_the_open_window_to_the_target() {
            let desktops = FakeVirtualDesktops::new(DESK_A).with_window_on(WINDOW, DESK_A);
            let repo = repo_with(DESK_A);

            move_to(&desktops, &repo, Some(WINDOW), NOTE, DESK_B).unwrap();

            assert_eq!(desktops.desktop_of(WINDOW).as_deref(), Some(DESK_B));
        }

        #[test]
        fn replaces_the_assignment_with_only_the_target() {
            let desktops = FakeVirtualDesktops::new(DESK_A).with_window_on(WINDOW, DESK_A);
            let repo = repo_with(&format!("{DESK_A},{DESK_B}"));

            let assigned = move_to(&desktops, &repo, Some(WINDOW), NOTE, DESK_B).unwrap();

            assert_eq!(assigned, DESK_B);
            assert_eq!(stored(&repo), DESK_B);
        }

        #[test]
        fn takes_a_note_off_all_desktops() {
            let desktops = FakeVirtualDesktops::new(DESK_A).with_window_on(WINDOW, DESK_A);
            let repo = repo_with(ALL_DESKTOPS);

            move_to(&desktops, &repo, Some(WINDOW), NOTE, DESK_B).unwrap();

            assert_eq!(stored(&repo), DESK_B);
        }

        #[test]
        fn of_a_closed_note_only_changes_its_assignment() {
            let desktops = FakeVirtualDesktops::new(DESK_A);
            let repo = repo_with(DESK_A);

            move_to(&desktops, &repo, None, NOTE, DESK_B).unwrap();

            assert_eq!(stored(&repo), DESK_B);
            assert_eq!(desktops.move_count(), 0);
        }
    }

    mod a_refused_move {
        use super::*;

        #[test]
        fn rejects_the_null_desktop_before_touching_anything() {
            let desktops = FakeVirtualDesktops::new(DESK_A).with_window_on(WINDOW, DESK_A);
            let repo = repo_with(DESK_A);

            let result = move_to(&desktops, &repo, Some(WINDOW), NOTE, NULL_DESK);

            assert_eq!(result, Err(MoveError::BadTarget(DesktopIdError::Null)));
            assert_eq!(desktops.move_count(), 0);
            assert_eq!(stored(&repo), DESK_A);
        }

        #[test]
        fn rejects_a_malformed_target() {
            let desktops = FakeVirtualDesktops::new(DESK_A).with_window_on(WINDOW, DESK_A);
            let repo = repo_with(DESK_A);

            let result = move_to(&desktops, &repo, Some(WINDOW), NOTE, "*");

            assert!(matches!(result, Err(MoveError::BadTarget(_))));
            assert_eq!(desktops.move_count(), 0);
        }

        #[test]
        fn rejects_a_note_that_does_not_exist() {
            let desktops = FakeVirtualDesktops::new(DESK_A);
            let repo = test_repo();

            let result = move_to(&desktops, &repo, None, NOTE, DESK_B);

            assert_eq!(result, Err(MoveError::NoSuchNote(NOTE.into())));
        }

        #[test]
        fn saves_nothing_when_the_os_refuses_to_move_the_window() {
            let desktops = FakeVirtualDesktops::new(DESK_A).unavailable("no shell");
            let repo = repo_with(DESK_A);

            let result = move_to(&desktops, &repo, Some(WINDOW), NOTE, DESK_B);

            assert!(matches!(result, Err(MoveError::Desktop(_))));
            assert_eq!(stored(&repo), DESK_A);
        }

        #[test]
        fn moves_the_window_back_when_the_save_fails() {
            let desktops = FakeVirtualDesktops::new(DESK_A).with_window_on(WINDOW, DESK_A);
            let repo = WritesFail(repo_with(DESK_A));

            let result = move_to(&desktops, &repo, Some(WINDOW), NOTE, DESK_B);

            assert!(matches!(result, Err(MoveError::Storage(_))));
            assert_eq!(desktops.desktop_of(WINDOW).as_deref(), Some(DESK_A));
            assert_eq!(stored(&repo), DESK_A);
        }
    }

    #[test]
    fn errors_explain_themselves() {
        assert!(MoveError::BadTarget(DesktopIdError::Null).to_string().contains("null"));
        assert!(MoveError::NoSuchNote(NOTE.into()).to_string().contains(NOTE));
        assert!(MoveError::Desktop(DesktopError::Failed("refused".into())).to_string().contains("refused"));
        assert!(MoveError::Storage("disk full".into()).to_string().contains("disk full"));
    }
}
