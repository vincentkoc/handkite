use super::*;
use crate::selection_intent::macos::{recovery, transition};
use crate::selection_intent::{SelectionPhase, SelectionStage, UpdateOperation};
use prep::commit::{self, retirement};

fn pin(fixture: &Fixture) -> [u8; 32] {
    ring::digest::digest(
        &ring::digest::SHA256,
        &fs::read(fixture.layout().releases_directory().join(PENDING_JOURNAL)).unwrap(),
    )
    .as_ref()
    .try_into()
    .unwrap()
}

#[tokio::test]
async fn recovery_reuses_original_journal_and_candidate_then_commits_once() {
    for operation in [Operation::Upgrade, Operation::Rollback] {
        let (fixture, bytes) = readonly_interruption(operation).await;
        let parent = fixture.layout().releases_directory();
        let journal_before = fs::metadata(parent.join(PENDING_JOURNAL)).unwrap();
        let candidate_before = fs::symlink_metadata(parent.join(CANDIDATE)).unwrap();
        let expected = pin(&fixture);
        let agreement = device::observe(&fixture.owner).await;
        let mut previous = open(&fixture.owner, &fixture.bytes);
        let mut destination = open(&fixture.owner, &bytes);
        let mut first = check;
        let mut second = check;
        let mut third = check;
        let mut final_check = check;
        let mut hooks = transition::Hooks {
            preparation: Hooks {
                check: Some(&mut first),
                ..Hooks::production()
            },
            commit: commit::Hooks {
                check: Some(&mut second),
                device: Some(device::Fake::good()),
                ..commit::Hooks::production()
            },
            retirement: retirement::Hooks {
                check: Some(&mut third),
                device: Some(device::Fake::good()),
                ..retirement::Hooks::production()
            },
            final_check: Some(&mut final_check),
        };
        recovery::resume(
            &fixture.owner,
            agreement,
            operation,
            &expected,
            &mut previous,
            &mut destination,
            &mut hooks,
        )
        .await
        .unwrap();
        assert_eq!((hooks.commit.renames, hooks.retirement.renames), (1, 1));
        assert_eq!(
            fs::read_link(fixture.layout().current_release_selection()).unwrap(),
            Path::new(&digest(&bytes))
        );
        let current = fs::symlink_metadata(fixture.layout().current_release_selection()).unwrap();
        assert_eq!(
            (current.dev(), current.ino()),
            (candidate_before.dev(), candidate_before.ino())
        );
        let completed = parent.join(".selection-completed-31313131313131313131313131313131.json");
        let journal_after = fs::metadata(&completed).unwrap();
        assert_eq!(
            (journal_after.dev(), journal_after.ino()),
            (journal_before.dev(), journal_before.ino())
        );
        assert_eq!(
            ring::digest::digest(&ring::digest::SHA256, &fs::read(completed).unwrap()).as_ref(),
            expected
        );
        assert!(!parent.join(PENDING_JOURNAL).exists());
        fixture.owner.require_jobs_absent().unwrap();
    }
}

async fn readonly_interruption(operation: Operation) -> (Fixture, Vec<u8>) {
    let (fixture, bytes) = setup(operation);
    {
        let agreement = device::observe(&fixture.owner).await;
        let mut previous = open(&fixture.owner, &fixture.bytes);
        let mut destination = open(&fixture.owner, &bytes);
        let error = prepare(
            &fixture.owner,
            agreement,
            operation,
            Some(&mut previous),
            &mut destination,
            &mut |point| {
                if point == Point::JournalReadonly {
                    Err("fixture before journal sync")
                } else {
                    Ok(())
                }
            },
        )
        .await
        .err()
        .unwrap();
        assert_eq!(error.reason(), "fixture before journal sync");
        assert_eq!(error.residue_candidates().len(), 2);
    }
    (fixture, bytes)
}

#[tokio::test]
async fn recovery_sync_failure_preserves_original_entries_without_selection() {
    for point in [prep::RecoverySync::Journal, prep::RecoverySync::Parent] {
        let (fixture, bytes) = readonly_interruption(Operation::Upgrade).await;
        let expected = pin(&fixture);
        let agreement = device::observe(&fixture.owner).await;
        let mut previous = open(&fixture.owner, &fixture.bytes);
        let mut destination = open(&fixture.owner, &bytes);
        let before = pending::inventory(&fixture);
        let mut check = check;
        let mut hooks = transition::Hooks::production();
        hooks.preparation.check = Some(&mut check);
        hooks.preparation.recovery_sync_error = Some(point);
        let error = recovery::resume(
            &fixture.owner,
            agreement,
            Operation::Upgrade,
            &expected,
            &mut previous,
            &mut destination,
            &mut hooks,
        )
        .await
        .unwrap_err();
        assert_eq!(error.stage(), SelectionStage::Recovery);
        assert_eq!(
            error.reason(),
            if point == prep::RecoverySync::Journal {
                "selection journal sync failed"
            } else {
                "selection parent sync failed"
            }
        );
        assert_eq!((hooks.commit.renames, hooks.retirement.renames), (0, 0));
        assert_eq!(pending::inventory(&fixture), before);
    }
}

#[tokio::test]
async fn recovery_bad_custody_or_pins_never_rename_or_reprepare() {
    for mutation in 0..12 {
        let (fixture, bytes) = pending::fixture_pending(Operation::Upgrade, mutation == 9).await;
        let mut expected = pin(&fixture);
        let parent = fixture.layout().releases_directory();
        let journal = parent.join(PENDING_JOURNAL);
        match mutation {
            0 => {
                expected[0] ^= 1;
            }
            1 => chmod(&journal, 0o600),
            2 => {
                fs::hard_link(&journal, parent.join("journal-alias")).unwrap();
            }
            3 => {
                chmod(&journal, 0o600);
                let mut bytes = fs::read(&journal).unwrap();
                bytes.push(b'\n');
                fs::write(&journal, bytes).unwrap();
                chmod(&journal, 0o400);
            }
            4 => {
                fs::remove_file(&journal).unwrap();
            }
            5 | 6 => {
                let name = if mutation == 5 { "current" } else { CANDIDATE };
                let path = parent.join(name);
                let target = fs::read_link(&path).unwrap();
                fs::rename(&path, parent.join("original-link")).unwrap();
                symlink(target, path).unwrap();
            }
            10 => acl(&journal),
            _ => {}
        }
        let agreement = device::observe(&fixture.owner).await;
        if mutation == 11 {
            fixture
                .owner
                .set_user_job_for_test(crate::launchd_observation::Observation::Loaded);
        }
        let mut previous = open(
            &fixture.owner,
            if mutation == 8 {
                &bytes
            } else {
                &fixture.bytes
            },
        );
        let mut destination = open(&fixture.owner, &bytes);
        let before = pending::inventory(&fixture);
        let mut check = check;
        let mut hooks = transition::Hooks::production();
        hooks.preparation.check = Some(&mut check);
        let error = recovery::resume(
            &fixture.owner,
            agreement,
            if mutation == 7 {
                Operation::Rollback
            } else {
                Operation::Upgrade
            },
            &expected,
            &mut previous,
            &mut destination,
            &mut hooks,
        )
        .await
        .unwrap_err();
        assert_eq!(
            (
                error.stage(),
                error.phase(),
                error.selection_may_be_applied()
            ),
            (SelectionStage::Recovery, SelectionPhase::Uncertain, true),
            "mutation {mutation}"
        );
        assert_eq!((hooks.commit.renames, hooks.retirement.renames), (0, 0));
        assert_eq!(pending::inventory(&fixture), before, "mutation {mutation}");
    }
}

#[tokio::test]
async fn recovery_retains_custody_across_device_await_and_does_not_retry_rename() {
    for mutation in 0..8 {
        let (fixture, bytes) = pending::fixture_pending(Operation::Upgrade, false).await;
        let expected = pin(&fixture);
        let agreement = device::observe(&fixture.owner).await;
        let mut previous = open(&fixture.owner, &fixture.bytes);
        let mut destination = open(&fixture.owner, &bytes);
        let parent = fixture.layout().releases_directory();
        let config = fixture.layout().config_file();
        let mut first = check;
        let mut second = check;
        let transport = device::Fake::good().during_reply(move || match mutation {
            0 => {
                let path = parent.join(PENDING_JOURNAL);
                chmod(&path, 0o600);
                fs::write(&path, b"changed").unwrap();
                chmod(&path, 0o400);
            }
            1 | 2 => {
                let name = if mutation == 1 { "current" } else { CANDIDATE };
                let path = parent.join(name);
                let target = fs::read_link(&path).unwrap();
                fs::rename(&path, parent.join("original-link")).unwrap();
                symlink(target, path).unwrap();
            }
            3 => {
                fs::write(&config, b"changed").unwrap();
            }
            _ => {}
        });
        let mut fault = |point| {
            if mutation == 4 && point == commit::Point::BeforePreflight {
                fixture
                    .owner
                    .set_user_job_for_test(crate::launchd_observation::Observation::Loaded);
            }
            if mutation == 5 && point == commit::Point::BeforeRename {
                return Err("fixture known refusal");
            }
            Ok(())
        };
        let mut hooks = transition::Hooks {
            preparation: Hooks {
                check: Some(&mut first),
                ..Hooks::production()
            },
            commit: commit::Hooks {
                check: Some(&mut second),
                device: Some(transport),
                fault: Some(&mut fault),
                rename_error: (mutation >= 6).then_some((libc::EIO, mutation == 7)),
                ..commit::Hooks::production()
            },
            ..transition::Hooks::production()
        };
        let error = recovery::resume(
            &fixture.owner,
            agreement,
            Operation::Upgrade,
            &expected,
            &mut previous,
            &mut destination,
            &mut hooks,
        )
        .await
        .unwrap_err();
        assert_eq!(error.stage(), SelectionStage::Commit);
        assert_eq!(
            error.phase(),
            if mutation >= 6 {
                SelectionPhase::Uncertain
            } else {
                SelectionPhase::Before
            }
        );
        assert_eq!(hooks.commit.renames, usize::from(mutation >= 6));
        assert_eq!(hooks.retirement.renames, 0);
        assert!(
            fixture
                .layout()
                .releases_directory()
                .join(PENDING_JOURNAL)
                .exists()
        );
    }
}

#[tokio::test]
async fn recovery_public_entries_keep_real_signature_admission() {
    let (fixture, bytes) = pending::fixture_pending(Operation::Upgrade, false).await;
    let expected = pin(&fixture);
    let agreement = device::observe(&fixture.owner).await;
    let mut previous = open(&fixture.owner, &fixture.bytes);
    let mut destination = open(&fixture.owner, &bytes);
    let before = pending::inventory(&fixture);
    let error = intent::resume_update(
        &fixture.owner,
        agreement,
        UpdateOperation::Upgrade,
        &expected,
        &mut previous,
        &mut destination,
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.reason(),
        "artifact signature does not satisfy signer policy"
    );
    let error = intent::inspect_update_pending(
        &fixture.owner,
        UpdateOperation::Upgrade,
        &expected,
        &mut previous,
        &mut destination,
    )
    .unwrap_err();
    assert_eq!(
        error.reason(),
        "artifact signature does not satisfy signer policy"
    );
    assert_eq!(pending::inventory(&fixture), before);
}
