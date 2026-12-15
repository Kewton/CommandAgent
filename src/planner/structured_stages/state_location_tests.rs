use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use std::cell::Cell;
use std::collections::BTreeMap;
use std::os::unix::fs::DirBuilderExt;
use std::sync::Arc;

use super::{MAX_SYMLINK_JUMPS, OpenMode, PinnedDirectory, test_hook, test_hook::Boundary};
use crate::planner::structured_stages::StageRun;
use crate::planner::structured_stages::argument_archive::{self, CommittedArguments};
use crate::planner::structured_stages::contract::{
    NarrowedStageLimits, StageContractDraft, StageRunFacts, StageSetDeclaration,
};
use crate::planner::structured_stages::ledger::{
    LEDGER_FILE, LedgerRefusal, LedgerRegistry, encode, ledger_directory,
};
use crate::planner::structured_stages::receipt::sha256_hex;
use crate::planner::structured_stages::saved_stage_boundary_copy;
use crate::planner::structured_stages::state::StageMachine;
use crate::planner::structured_stages::test_support::{facts, one_target};
use crate::tools::os_sandbox::SandboxPolicy;

fn checked(path: &Path, workspace: &Path) -> Result<(), LedgerRefusal> {
    PinnedDirectory::open_checked(path, workspace, OpenMode::Create).map(drop)
}

struct Base {
    _root: tempfile::TempDir,
    root: PathBuf,
    workspace: PathBuf,
}

impl Base {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        Self {
            _root: temp,
            root,
            workspace,
        }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

#[test]
fn a_workspace_link_is_refused_at_the_first_step_and_in_a_two_step_chain() {
    let base = Base::new();
    let safe = base.path().join("safe");
    fs::create_dir_all(&safe).unwrap();
    let one_step = base.workspace.join(".state");
    symlink(&safe, &one_step).unwrap();
    assert_eq!(
        checked(&one_step, &base.workspace),
        Err(LedgerRefusal::StateDirInsideWorkspace)
    );
    assert_eq!(
        checked(&one_step.join("below"), &base.workspace),
        Err(LedgerRefusal::StateDirInsideWorkspace)
    );

    let m = base.workspace.join("m");
    symlink(&safe, &m).unwrap();
    let outer = base.path().join("outer");
    symlink(base.workspace.join("m").join("."), &outer).unwrap();
    assert_eq!(
        checked(&outer, &base.workspace),
        Err(LedgerRefusal::StateDirInsideWorkspace)
    );
    assert_eq!(
        checked(&outer.join("below"), &base.workspace),
        Err(LedgerRefusal::StateDirInsideWorkspace)
    );
}

#[test]
fn a_relative_link_through_the_workspace_is_refused_too() {
    let base = Base::new();
    let safe = base.path().join("safe");
    fs::create_dir_all(&safe).unwrap();
    symlink("../safe", base.workspace.join("m")).unwrap();
    let outer = base.path().join("outer");
    symlink("workspace/m/.", &outer).unwrap();
    assert_eq!(
        checked(&outer, &base.workspace),
        Err(LedgerRefusal::StateDirInsideWorkspace)
    );
}

#[test]
fn an_outside_link_is_a_positive_control() {
    let base = Base::new();
    let safe = base.path().join("safe");
    fs::create_dir_all(&safe).unwrap();
    let outside = base.path().join("outside-link");
    symlink("safe", &outside).unwrap();
    assert_eq!(checked(&outside, &base.workspace), Ok(()));
    assert_eq!(checked(&outside.join("new"), &base.workspace), Ok(()));
    let _ = &safe;
}

#[test]
fn a_missing_tail_under_an_outside_directory_is_allowed_and_under_the_workspace_is_refused() {
    let base = Base::new();
    let outside = base.path().join("state");
    assert_eq!(checked(&outside.join("a/b"), &base.workspace), Ok(()));
    assert_eq!(
        checked(&base.workspace.join("a/b"), &base.workspace),
        Err(LedgerRefusal::StateDirInsideWorkspace)
    );
    assert_eq!(
        checked(&base.path().join("not-made/../state"), &base.workspace),
        Err(LedgerRefusal::Unavailable)
    );
}

#[test]
fn dangling_links_cycles_and_too_many_jumps_are_never_safe() {
    let base = Base::new();
    let dangling = base.path().join("dangling");
    symlink(base.path().join("missing"), &dangling).unwrap();
    assert_eq!(
        checked(&dangling, &base.workspace),
        Err(LedgerRefusal::Unavailable)
    );

    let one = base.path().join("one");
    let two = base.path().join("two");
    symlink(&two, &one).unwrap();
    symlink(&one, &two).unwrap();
    assert_eq!(
        PinnedDirectory::open_test_directory(&one).map(drop),
        Err(LedgerRefusal::Unavailable)
    );

    let mut previous = base.path().join("safe");
    fs::create_dir_all(&previous).unwrap();
    for index in 0..=MAX_SYMLINK_JUMPS {
        let next = base.path().join(format!("chain-{index}"));
        symlink(&previous, &next).unwrap();
        previous = next;
    }
    assert_eq!(
        PinnedDirectory::open_test_directory(&previous).map(drop),
        Err(LedgerRefusal::Unavailable)
    );
}

#[test]
fn a_workspace_spelled_with_another_case_is_still_the_workspace_on_a_folding_volume() {
    let base = Base::new();
    let safe = base.path().join("safe");
    fs::create_dir_all(&safe).unwrap();
    let alias = base.path().join("WORKSPACE");
    if !alias.exists() {
        return;
    }
    symlink(&safe, base.workspace.join("link")).unwrap();
    let through_alias = alias.join("link");
    assert_eq!(
        checked(&through_alias, &base.workspace),
        Err(LedgerRefusal::StateDirInsideWorkspace)
    );
}

#[test]
fn a_pinned_directory_keeps_its_handle_when_the_checked_path_is_swapped() {
    let base = Base::new();
    let safe = base.path().join("safe");
    let elsewhere = base.path().join("elsewhere");
    fs::create_dir_all(&safe).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    let link = base.path().join("state-link");
    symlink(&safe, &link).unwrap();
    let pin = PinnedDirectory::open_checked(&link, &base.workspace, OpenMode::Create)
        .unwrap()
        .unwrap();

    fs::remove_file(&link).unwrap();
    symlink(&elsewhere, &link).unwrap();
    let mut file = pin
        .open_child(
            "held",
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            0o600,
        )
        .unwrap();
    use std::io::Write as _;
    file.write_all(b"pinned").unwrap();
    assert!(safe.join("held").exists());
    assert!(!elsewhere.join("held").exists());
}

#[test]
fn the_after_check_boundary_can_swap_a_link_without_redirecting_the_pin() {
    let base = Base::new();
    let safe = base.path().join("safe");
    let elsewhere = base.path().join("elsewhere");
    fs::create_dir_all(&safe).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    let link = base.path().join("state-link");
    symlink(&safe, &link).unwrap();
    let hook_link = link.clone();
    let hook_elsewhere = elsewhere.clone();
    let _hook = test_hook::install(move |boundary| {
        if boundary == Boundary::AfterCheck {
            fs::remove_file(&hook_link).unwrap();
            symlink(&hook_elsewhere, &hook_link).unwrap();
        }
    });
    let pin = PinnedDirectory::open_checked(&link, &base.workspace, OpenMode::Create)
        .unwrap()
        .unwrap();
    let mut file = pin
        .open_child(
            "held",
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            0o600,
        )
        .unwrap();
    use std::io::Write as _;
    file.write_all(b"pinned").unwrap();
    assert!(safe.join("held").exists());
    assert!(!elsewhere.join("held").exists());
}

mod state_location_989 {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use crate::planner::structured_stages::ledger::tests::{
        NOW, World, alpha, both_sealed, start, world,
    };
    use crate::planner::structured_stages::ledger::{
        HeldLedger, LEDGER_FILE, LEDGER_LEAF, LEDGER_TEMPORARY, LedgerEntry, LedgerRefusal,
        LedgerRegistry, LedgerRequest, decode, ledger_directory, refuse_state_dir_inside_workspace,
    };
    use crate::planner::structured_stages::state::{BeginDecision, BytesSource, ObservedBytes};
    use crate::planner::structured_stages::state_location::test_hook;
    use crate::planner::structured_stages::state_location::test_hook::Boundary;
    use crate::planner::structured_stages::test_support::request_for;

    #[derive(Debug, PartialEq, Eq)]
    enum Entry {
        Dir,
        File(Vec<u8>),
        Link(PathBuf),
    }

    fn inventory(root: &Path) -> BTreeMap<String, Entry> {
        fn walk(root: &Path, current: &Path, out: &mut BTreeMap<String, Entry>) {
            let Ok(entries) = fs::read_dir(current) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let relative = path.strip_prefix(root).unwrap().display().to_string();
                let metadata = fs::symlink_metadata(&path).unwrap();
                if metadata.file_type().is_symlink() {
                    out.insert(relative, Entry::Link(fs::read_link(&path).unwrap()));
                } else if metadata.is_dir() {
                    out.insert(relative, Entry::Dir);
                    walk(root, &path, out);
                } else {
                    out.insert(relative, Entry::File(fs::read(&path).unwrap()));
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    struct Located {
        world: World,
        root: PathBuf,
        safe: PathBuf,
        elsewhere: PathBuf,
        mark: Option<Vec<u8>>,
    }

    impl Located {
        fn new(marked: bool) -> Self {
            let mut world = world();
            let root = world.workspace.parent().unwrap().to_path_buf();
            let safe = root.join("safe");
            let elsewhere = root.join("elsewhere");
            fs::create_dir_all(&safe).unwrap();
            fs::create_dir_all(&elsewhere).unwrap();
            world.state_dir = safe.clone();
            let mark = if marked {
                let held = both_sealed(&mut world);
                let mut snapshot = world.saved();
                snapshot.ended_by_secret_value = true;
                world.save(&snapshot);
                drop(held);
                let bytes = fs::read(world.file()).unwrap();
                assert!(decode(&bytes).unwrap().ended_by_secret_value);
                Some(bytes)
            } else {
                None
            };
            Self {
                world,
                root,
                safe,
                elsewhere,
                mark,
            }
        }

        fn canonical_workspace(&self) -> PathBuf {
            fs::canonicalize(&self.world.workspace).unwrap()
        }

        fn safe_directory(&self) -> PathBuf {
            ledger_directory(&self.safe, &self.canonical_workspace(), "synthetic")
        }

        fn safe_file(&self) -> PathBuf {
            self.safe_directory().join(LEDGER_FILE)
        }

        fn request<'a>(&'a self, state_dir: &'a Path, entry: LedgerEntry) -> LedgerRequest<'a> {
            LedgerRequest {
                state_dir,
                workspace: &self.world.workspace,
                profile: "synthetic",
                entry,
                contract: self.world.contract.clone(),
                now_ms: NOW,
                bytes: &self.world.bytes,
                pins: &self.world.pins,
            }
        }

        fn open(&self, state_dir: &Path, entry: LedgerEntry) -> Result<HeldLedger, LedgerRefusal> {
            LedgerRegistry::default().open(&self.request(state_dir, entry))
        }

        fn assert_mark_kept(&self) {
            let mark = self.mark.as_ref().expect("a marked ledger");
            let bytes = fs::read(self.safe_file()).unwrap();
            assert_eq!(&bytes, mark);
            assert!(decode(&bytes).unwrap().ended_by_secret_value);
        }
    }

    #[test]
    fn low_level_open_refuses_workspace_links_and_creates_nothing() {
        let located = Located::new(true);
        let safe_before = inventory(&located.safe);
        let elsewhere_before = inventory(&located.elsewhere);

        let one_step = located.world.workspace.join(".state");
        symlink(&located.safe, &one_step).unwrap();
        for entry in [
            LedgerEntry::Fresh,
            LedgerEntry::Resume,
            LedgerEntry::FreshSession,
        ] {
            assert_eq!(
                located.open(&one_step, entry).map(|_| ()).unwrap_err(),
                LedgerRefusal::StateDirInsideWorkspace,
                "{entry:?}"
            );
        }
        assert_eq!(inventory(&located.safe), safe_before);
        assert_eq!(inventory(&located.elsewhere), elsewhere_before);
        located.assert_mark_kept();

        fs::remove_file(&one_step).unwrap();
        symlink(&located.elsewhere, &one_step).unwrap();
        assert_eq!(
            refuse_state_dir_inside_workspace(&one_step, &located.world.workspace),
            Ok(())
        );
        for entry in [
            LedgerEntry::Fresh,
            LedgerEntry::Resume,
            LedgerEntry::FreshSession,
        ] {
            assert_eq!(
                located.open(&one_step, entry).map(|_| ()).unwrap_err(),
                LedgerRefusal::StateDirInsideWorkspace,
                "{entry:?}"
            );
        }
        assert_eq!(inventory(&located.safe), safe_before);
        assert_eq!(inventory(&located.elsewhere), elsewhere_before);
        located.assert_mark_kept();

        let inner = located.world.workspace.join("m");
        symlink(&located.elsewhere, &inner).unwrap();
        let outer = located.root.join("outer");
        symlink(located.world.workspace.join("m").join("."), &outer).unwrap();
        assert_eq!(
            refuse_state_dir_inside_workspace(&outer, &located.world.workspace),
            Ok(())
        );
        for entry in [
            LedgerEntry::Fresh,
            LedgerEntry::Resume,
            LedgerEntry::FreshSession,
        ] {
            assert_eq!(
                located.open(&outer, entry).map(|_| ()).unwrap_err(),
                LedgerRefusal::StateDirInsideWorkspace,
                "{entry:?}"
            );
        }
        assert_eq!(inventory(&located.safe), safe_before);
        assert_eq!(inventory(&located.elsewhere), elsewhere_before);
        located.assert_mark_kept();

        // Links below state_dir: the structured-stages leaf and the
        // workspace/profile directory itself.
        for which in ["structured-stages", "identity"] {
            let state_dir = located.root.join(format!("below-{which}"));
            let leaf = state_dir.join(LEDGER_LEAF);
            if which == "identity" {
                fs::create_dir_all(&leaf).unwrap();
                let identity =
                    ledger_directory(&state_dir, &located.canonical_workspace(), "synthetic");
                symlink(&outer, &identity).unwrap();
            } else {
                fs::create_dir_all(&state_dir).unwrap();
                symlink(&outer, &leaf).unwrap();
            }
            let before = inventory(&located.root);
            for entry in [
                LedgerEntry::Fresh,
                LedgerEntry::Resume,
                LedgerEntry::FreshSession,
            ] {
                assert_eq!(
                    located.open(&state_dir, entry).map(|_| ()).unwrap_err(),
                    LedgerRefusal::StateDirInsideWorkspace,
                    "{which} {entry:?}"
                );
            }
            assert_eq!(inventory(&located.root), before, "{which}");
            located.assert_mark_kept();
            assert!(fs::read_dir(&located.elsewhere).unwrap().next().is_none());
        }
    }

    #[test]
    fn a_swapped_workspace_link_cannot_bypass_the_mark_in_a_new_registry() {
        let located = Located::new(true);

        let one_step = located.world.workspace.join(".state");
        symlink(&located.safe, &one_step).unwrap();
        for entry in [
            LedgerEntry::Fresh,
            LedgerEntry::Resume,
            LedgerEntry::FreshSession,
        ] {
            assert_eq!(
                located.open(&one_step, entry).map(|_| ()).unwrap_err(),
                LedgerRefusal::StateDirInsideWorkspace,
                "{entry:?}"
            );
        }
        fs::remove_file(&one_step).unwrap();
        symlink(&located.elsewhere, &one_step).unwrap();
        for entry in [
            LedgerEntry::Fresh,
            LedgerEntry::Resume,
            LedgerEntry::FreshSession,
        ] {
            assert_eq!(
                located.open(&one_step, entry).map(|_| ()).unwrap_err(),
                LedgerRefusal::StateDirInsideWorkspace,
                "swapped {entry:?}"
            );
        }
        located.assert_mark_kept();
        assert!(fs::read_dir(&located.elsewhere).unwrap().next().is_none());

        let inner = located.world.workspace.join("m");
        symlink(&located.safe, &inner).unwrap();
        let outer = located.root.join("outer");
        symlink(located.world.workspace.join("m").join("."), &outer).unwrap();
        for entry in [
            LedgerEntry::Fresh,
            LedgerEntry::Resume,
            LedgerEntry::FreshSession,
        ] {
            assert_eq!(
                located.open(&outer, entry).map(|_| ()).unwrap_err(),
                LedgerRefusal::StateDirInsideWorkspace,
                "{entry:?}"
            );
        }
        fs::remove_file(&inner).unwrap();
        symlink(&located.elsewhere, &inner).unwrap();
        for entry in [
            LedgerEntry::Fresh,
            LedgerEntry::Resume,
            LedgerEntry::FreshSession,
        ] {
            assert_eq!(
                located.open(&outer, entry).map(|_| ()).unwrap_err(),
                LedgerRefusal::StateDirInsideWorkspace,
                "swapped {entry:?}"
            );
        }
        located.assert_mark_kept();
        assert!(fs::read_dir(&located.elsewhere).unwrap().next().is_none());
    }

    #[test]
    fn a_link_swapped_after_the_check_still_uses_the_checked_marked_ledger() {
        let located = Located::new(true);
        let link = located.root.join("state-link");
        symlink(&located.safe, &link).unwrap();
        let hook_link = link.clone();
        let hook_elsewhere = located.elsewhere.clone();
        let swapped = Cell::new(false);
        let _hook = test_hook::install(move |boundary| {
            if boundary == Boundary::AfterCheck && !swapped.replace(true) {
                fs::remove_file(&hook_link).unwrap();
                symlink(&hook_elsewhere, &hook_link).unwrap();
            }
        });
        assert_eq!(
            located
                .open(&link, LedgerEntry::Fresh)
                .map(|_| ())
                .unwrap_err(),
            LedgerRefusal::EndedBySecretValue
        );
        located.assert_mark_kept();
        assert!(fs::read_dir(&located.elsewhere).unwrap().next().is_none());
    }

    #[test]
    fn a_link_swapped_before_the_lock_still_locks_the_pinned_directory() {
        let located = Located::new(true);
        let link = located.root.join("state-link");
        symlink(&located.safe, &link).unwrap();
        let hook_link = link.clone();
        let hook_elsewhere = located.elsewhere.clone();
        let swapped = Cell::new(false);
        let _hook = test_hook::install(move |boundary| {
            if boundary == Boundary::BeforeLock && !swapped.replace(true) {
                fs::remove_file(&hook_link).unwrap();
                symlink(&hook_elsewhere, &hook_link).unwrap();
            }
        });
        assert_eq!(
            located
                .open(&link, LedgerEntry::Fresh)
                .map(|_| ())
                .unwrap_err(),
            LedgerRefusal::EndedBySecretValue
        );
        located.assert_mark_kept();
        assert!(fs::read_dir(&located.elsewhere).unwrap().next().is_none());
    }

    #[test]
    fn a_pinned_write_and_rename_stay_in_the_checked_directory() {
        for boundary in [Boundary::BeforeWrite, Boundary::BeforeRename] {
            let located = Located::new(false);
            let link = located.root.join("state-link");
            symlink(&located.safe, &link).unwrap();
            let registry = LedgerRegistry::default();
            let held = registry
                .open(&located.request(&link, LedgerEntry::Fresh))
                .unwrap();
            let directory = located.safe_directory();
            let moved = directory.parent().unwrap().join("moved");
            let hook_directory = directory.clone();
            let hook_moved = moved.clone();
            let hook_elsewhere = located.elsewhere.clone();
            let swapped = Cell::new(false);
            let _hook = test_hook::install(move |event| {
                if event == boundary && !swapped.replace(true) {
                    fs::rename(&hook_directory, &hook_moved).unwrap();
                    symlink(&hook_elsewhere, &hook_directory).unwrap();
                }
            });
            let mut ledger = held.lock().unwrap();
            start(&mut ledger, &alpha(), &located.world.bytes, 1, "a");
            assert!(fs::read_dir(&located.elsewhere).unwrap().next().is_none());
            let saved = decode(&fs::read(moved.join(LEDGER_FILE)).unwrap()).unwrap();
            assert_eq!(saved.attempts_used, 1, "{boundary:?}");
            assert!(!saved.ended_by_secret_value);
            assert!(!directory.join(LEDGER_FILE).exists());
        }
    }

    #[test]
    fn a_held_ledger_keeps_its_pinned_directory_and_never_falls_back() {
        let located = Located::new(false);
        let link = located.root.join("state-link");
        symlink(&located.safe, &link).unwrap();
        let registry = LedgerRegistry::default();
        let held = registry
            .open(&located.request(&link, LedgerEntry::Fresh))
            .unwrap();
        start(
            &mut held.lock().unwrap(),
            &alpha(),
            &located.world.bytes,
            1,
            "a",
        );
        let directory = located.safe_directory();
        let moved = directory.parent().unwrap().join("moved");
        fs::rename(&directory, &moved).unwrap();
        symlink(&located.elsewhere, &directory).unwrap();

        let again = registry
            .open(&located.request(&link, LedgerEntry::Resume))
            .unwrap();
        assert!(Arc::ptr_eq(&held, &again));
        assert_eq!(
            again
                .lock()
                .unwrap()
                .attempt_counts(&alpha())
                .unwrap()
                .run
                .used,
            1
        );
        assert!(fs::read_dir(&located.elsewhere).unwrap().next().is_none());

        fs::remove_file(moved.join(LEDGER_FILE)).unwrap();
        assert_eq!(
            registry
                .open(&located.request(&link, LedgerEntry::Resume))
                .unwrap_err(),
            LedgerRefusal::Missing
        );
        let mut ledger = held.lock().unwrap();
        assert_eq!(
            ledger.begin(
                &alpha(),
                request_for(
                    &located.world.contract,
                    &alpha(),
                    "initial",
                    &located.world.bytes,
                    2,
                    NOW,
                    "b",
                    &ObservedBytes::Absent,
                ),
            ),
            Err(LedgerRefusal::Missing)
        );
        assert_eq!(ledger.failed, Some(LedgerRefusal::Missing));
        assert!(fs::read_dir(&located.elsewhere).unwrap().next().is_none());
    }

    #[test]
    fn a_held_ledger_write_failure_stays_a_failure_after_a_path_swap() {
        let located = Located::new(false);
        let link = located.root.join("state-link");
        symlink(&located.safe, &link).unwrap();
        let registry = LedgerRegistry::default();
        let held = registry
            .open(&located.request(&link, LedgerEntry::Fresh))
            .unwrap();
        let ticket = start(
            &mut held.lock().unwrap(),
            &alpha(),
            &located.world.bytes,
            1,
            "a",
        );
        let directory = located.safe_directory();
        let moved = directory.parent().unwrap().join("moved");
        fs::rename(&directory, &moved).unwrap();
        symlink(&located.elsewhere, &directory).unwrap();
        fs::create_dir(moved.join(LEDGER_TEMPORARY)).unwrap();
        let before = fs::read(moved.join(LEDGER_FILE)).unwrap();
        let mut ledger = held.lock().unwrap();
        assert_eq!(
            ledger
                .record_failure(
                    &ticket,
                    crate::planner::structured_stages::state::AttemptFailure::Check(
                        crate::planner::structured_stages::state::CheckFailureKind::Failed,
                    ),
                )
                .unwrap_err(),
            LedgerRefusal::Unavailable
        );
        assert_eq!(ledger.failed, Some(LedgerRefusal::Unavailable));
        assert_eq!(fs::read(moved.join(LEDGER_FILE)).unwrap(), before);
        assert!(fs::read_dir(&located.elsewhere).unwrap().next().is_none());
    }

    #[test]
    fn an_external_link_keeps_the_mark_and_only_explicit_fresh_session_starts_over() {
        let located = Located::new(true);
        let outside = located.root.join("outside-link");
        symlink(&located.safe, &outside).unwrap();

        assert_eq!(
            located
                .open(&outside, LedgerEntry::Fresh)
                .map(|_| ())
                .unwrap_err(),
            LedgerRefusal::EndedBySecretValue
        );
        located.assert_mark_kept();

        let resumed = located.open(&outside, LedgerEntry::Resume).unwrap();
        {
            let mut ledger = resumed.lock().unwrap();
            let contract = ledger.contract().clone();
            let output = located.world.bytes.observe("out/alpha.json");
            assert_eq!(
                ledger
                    .begin(
                        &alpha(),
                        request_for(
                            &contract,
                            &alpha(),
                            "initial",
                            &located.world.bytes,
                            1,
                            NOW,
                            "a",
                            &output,
                        ),
                    )
                    .unwrap(),
                BeginDecision::EndedBySecretValue
            );
        }
        let resumed_bytes = fs::read(located.safe_file()).unwrap();
        let saved = decode(&resumed_bytes).unwrap();
        assert!(saved.ended_by_secret_value);
        drop(resumed);

        let registry = LedgerRegistry::default();
        let before = fs::read(located.safe_file()).unwrap();
        let marked_run = decode(&before).unwrap().run_nonce;
        let session = registry
            .open(&located.request(&outside, LedgerEntry::FreshSession))
            .unwrap();
        assert_eq!(fs::read(located.safe_file()).unwrap(), before);
        let fresh_run = session
            .lock()
            .unwrap()
            .snapshot_for_test()
            .run_nonce
            .clone();
        assert_ne!(fresh_run, marked_run);
        let again = registry
            .open(&located.request(&outside, LedgerEntry::FreshSession))
            .unwrap();
        assert!(Arc::ptr_eq(&session, &again));
        assert_eq!(fs::read(located.safe_file()).unwrap(), before);
        let mut ledger = session.lock().unwrap();
        let contract = ledger.contract().clone();
        let output = located.world.bytes.observe("out/alpha.json");
        let decision = ledger
            .begin(
                &alpha(),
                request_for(
                    &contract,
                    &alpha(),
                    "initial",
                    &located.world.bytes,
                    1,
                    NOW,
                    "fresh",
                    &output,
                ),
            )
            .unwrap();
        assert!(matches!(decision, BeginDecision::Proceed(_)));
        let saved = decode(&fs::read(located.safe_file()).unwrap()).unwrap();
        assert!(!saved.ended_by_secret_value);
        assert_eq!(saved.run_nonce, fresh_run);
        assert_eq!(saved.attempts_used, 1);
    }

    #[test]
    fn a_mark_free_ledger_on_an_external_link_works_for_fresh_and_resume() {
        let located = Located::new(false);
        let outside = located.root.join("outside-link");
        symlink(&located.safe, &outside).unwrap();
        let fresh = located.open(&outside, LedgerEntry::Fresh).unwrap();
        start(
            &mut fresh.lock().unwrap(),
            &alpha(),
            &located.world.bytes,
            1,
            "a",
        );
        drop(fresh);
        let resumed = located.open(&outside, LedgerEntry::Resume).unwrap();
        assert_eq!(
            resumed
                .lock()
                .unwrap()
                .attempt_counts(&alpha())
                .unwrap()
                .run
                .used,
            1
        );
    }
}

fn run_for(workspace: &Path, profile: &str) -> StageRun {
    let declaration = StageSetDeclaration {
        stages: vec![one_target("alpha", "t")],
        limits: NarrowedStageLimits::default(),
    };
    let tools = [facts("t", "out/a.json", &[])];
    let draft = StageContractDraft::new(&declaration, &tools).unwrap();
    StageRun::new(
        draft,
        BTreeMap::new(),
        workspace.to_path_buf(),
        profile.to_string(),
        Arc::new(LedgerRegistry::default()),
    )
}

#[test]
fn a_directory_swapped_during_the_walk_keeps_its_pinned_fd() {
    let base = Base::new();
    let directory = base.path().join("ledger");
    fs::create_dir_all(&directory).unwrap();
    let moved = base.path().join("ledger-moved");
    let hook_directory = directory.clone();
    let hook_moved = moved.clone();
    let _hook = test_hook::install(move |boundary| {
        if boundary == Boundary::DuringWalk {
            fs::rename(&hook_directory, &hook_moved).unwrap();
            fs::create_dir(&hook_directory).unwrap();
        }
    });
    let pin = PinnedDirectory::open_checked(&directory, &base.workspace, OpenMode::Create)
        .unwrap()
        .unwrap();
    drop(_hook);
    let mut file = pin
        .open_child(
            "probe",
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            0o600,
        )
        .unwrap();
    use std::io::Write as _;
    file.write_all(b"pinned").unwrap();
    assert_eq!(fs::read(moved.join("probe")).unwrap(), b"pinned");
    assert!(fs::read_dir(&directory).unwrap().next().is_none());

    let bytes = b"{\"mode\":\"good\"}";
    let digest = sha256_hex(bytes);
    argument_archive::write(
        &pin,
        &CommittedArguments {
            sha256: &digest,
            bytes,
            withheld: false,
        },
    )
    .unwrap();
    assert!(
        moved
            .join(argument_archive::ARGUMENTS_LEAF)
            .join(format!("{digest}.json"))
            .exists()
    );
    assert!(!directory.join(argument_archive::ARGUMENTS_LEAF).exists());
}

#[test]
fn an_execute_only_ancestor_can_be_walked_and_pinned() {
    let base = Base::new();
    let ancestor = base.path().join("no-read");
    // Owner write+execute, no read: traversal works, O_RDONLY of the ancestor does not.
    std::fs::DirBuilder::new()
        .mode(0o311)
        .create(&ancestor)
        .unwrap();
    let state = ancestor.join("state");
    std::fs::create_dir(&state).unwrap();
    let pin = PinnedDirectory::open_checked(&state, &base.workspace, OpenMode::Create)
        .unwrap()
        .unwrap();
    let mut file = pin
        .open_child(
            "probe",
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            0o600,
        )
        .unwrap();
    use std::io::Write as _;
    file.write_all(b"ok").unwrap();
    assert_eq!(fs::read(state.join("probe")).unwrap(), b"ok");
}

#[test]
fn a_link_swapped_to_a_cache_during_the_walk_is_refused() {
    let base = Base::new();
    let home = base.path().join("home");
    let cache_root = home.join(".npm");
    fs::create_dir_all(&cache_root).unwrap();
    let cache_target = cache_root.join("below");
    fs::create_dir_all(&cache_target).unwrap();
    let safe = base.path().join("safe");
    fs::create_dir_all(&safe).unwrap();
    let link = base.path().join("state-link");
    symlink(&safe, &link).unwrap();
    let tmp = base.path().join("tmp").join("run");
    fs::create_dir_all(&tmp).unwrap();
    let policy = SandboxPolicy::with_home(&base.workspace, &tmp, home);
    assert!(policy.caches.npm.is_some(), "{:?}", policy.caches);
    let hook_link = link.clone();
    let hook_target = cache_target.clone();
    let swapped = Cell::new(false);
    let _hook = test_hook::install(move |boundary| {
        if boundary == Boundary::BeforeLinkFollow && !swapped.replace(true) {
            fs::remove_file(&hook_link).unwrap();
            symlink(&hook_target, &hook_link).unwrap();
        }
    });
    let result = PinnedDirectory::open_checked_with_policy(
        &link,
        &base.workspace,
        OpenMode::Create,
        &policy,
    );
    assert!(
        matches!(result, Err(LedgerRefusal::StateDirWritableByCommands)),
        "{result:?}"
    );
}

#[test]
fn judge_run_refuses_links_below_state_dir_before_a_provider_call() {
    let base = Base::new();
    let run = run_for(&base.workspace, "profile");
    let state_dir = base.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let safe = base.path().join("safe");
    fs::create_dir_all(&safe).unwrap();
    let inner = base.workspace.join("m");
    symlink(&safe, &inner).unwrap();
    let outer = base.path().join("outer");
    symlink(base.workspace.join("m").join("."), &outer).unwrap();

    symlink(&outer, &state_dir.join("structured-stages")).unwrap();
    let refused = run
        .judge_run(StageRunFacts::for_test(true, false), &state_dir)
        .unwrap_err();
    assert!(
        format!("{refused}").contains("state_dir_inside_workspace"),
        "{refused}"
    );

    fs::remove_file(state_dir.join("structured-stages")).unwrap();
    fs::create_dir(state_dir.join("structured-stages")).unwrap();
    let canonical_workspace = fs::canonicalize(&base.workspace).unwrap();
    let identity = ledger_directory(&state_dir, &canonical_workspace, "profile");
    symlink(&outer, &identity).unwrap();
    let refused = run
        .judge_run(StageRunFacts::for_test(true, false), &state_dir)
        .unwrap_err();
    assert!(
        format!("{refused}").contains("state_dir_inside_workspace"),
        "{refused}"
    );
}

#[test]
fn saved_stage_boundary_copy_does_not_read_through_a_workspace_link() {
    let base = Base::new();
    let state_dir = base.path().join("state");
    let declaration = StageSetDeclaration {
        stages: vec![one_target("alpha", "t")],
        limits: NarrowedStageLimits::default(),
    };
    let tools = [facts("t", "out/a.json", &[])];
    let draft = StageContractDraft::new(&declaration, &tools).unwrap();
    let contract = draft.for_run(StageRunFacts::for_test(true, false)).unwrap();
    let run = StageRun::new(
        draft,
        BTreeMap::new(),
        base.workspace.clone(),
        "profile".to_string(),
        Arc::new(LedgerRegistry::default()),
    );
    let machine = StageMachine::new(
        Arc::new(contract.clone()),
        "run".to_string(),
        "process".to_string(),
        0,
    );
    let bytes = encode(machine.snapshot()).unwrap();
    let canonical_workspace = fs::canonicalize(&base.workspace).unwrap();
    let identity = ledger_directory(&state_dir, &canonical_workspace, "profile");
    fs::create_dir_all(&identity).unwrap();
    fs::write(identity.join(LEDGER_FILE), &bytes).unwrap();
    assert!(
        saved_stage_boundary_copy(&contract, &run, &state_dir, &base.workspace, "profile")
            .is_some()
    );

    let linked = base.workspace.join("linked");
    fs::rename(&identity, &linked).unwrap();
    symlink(&linked, &identity).unwrap();
    assert!(
        saved_stage_boundary_copy(&contract, &run, &state_dir, &base.workspace, "profile")
            .is_none()
    );
}
