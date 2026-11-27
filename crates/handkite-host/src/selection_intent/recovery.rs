use super::*;

fn failure(reason: &'static str) -> SelectionFailure {
    SelectionFailure {
        stage: SelectionStage::Recovery,
        phase: SelectionPhase::Uncertain,
        // Recovery was explicitly requested for an existing journal. A refusal
        // cannot establish its absence or authorize its removal.
        has_residue: true,
        reason,
    }
}

/// Read-only reconciliation of one exactly pinned pending update.
/// This observation grants no authority to resume, activate, or remove anything.
pub fn inspect_update_pending<'held, 'lock>(
    owner: &'lock InstallerLock,
    operation: UpdateOperation,
    journal_digest: &ManifestDigest,
    previous: &'held mut PublishedRelease<'lock>,
    destination: &'held mut PublishedRelease<'lock>,
) -> Result<Observation, SelectionFailure> {
    #[cfg(target_os = "macos")]
    {
        let (pending, observation) = macos::pending::inspect_pending(
            owner,
            Some(previous),
            destination,
            #[cfg(test)]
            None,
        )
        .map_err(failure)?;
        pending
            .inner
            .require_pin(operation.operation(), journal_digest)
            .map_err(failure)?;
        Ok(observation)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (owner, operation, journal_digest, previous, destination);
        Err(failure("selection recovery requires macOS"))
    }
}

/// Resume only the original, unapplied pending update, once, leaving jobs absent.
/// Reopens the protected journal and retained candidate; never prepares new
/// entries, accepts an applied transaction, retries a rename, or starts a service.
pub async fn resume_update<'held, 'lock>(
    owner: &'lock InstallerLock,
    agreement: DeviceAgreement<'lock>,
    operation: UpdateOperation,
    journal_digest: &ManifestDigest,
    previous: &'held mut PublishedRelease<'lock>,
    destination: &'held mut PublishedRelease<'lock>,
) -> Result<(), SelectionFailure> {
    #[cfg(target_os = "macos")]
    {
        macos::recovery::resume(
            owner,
            agreement,
            operation.operation(),
            journal_digest,
            previous,
            destination,
            #[cfg(test)]
            &mut macos::transition::Hooks::production(),
        )
        .await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (
            owner,
            agreement,
            operation,
            journal_digest,
            previous,
            destination,
        );
        Err(failure("selection recovery requires macOS"))
    }
}

#[cfg(target_os = "macos")]
pub(super) fn refusal(reason: &'static str) -> SelectionFailure {
    failure(reason)
}
