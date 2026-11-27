use super::*;

pub(crate) fn resume<'held, 'lock>(
    owner: &'lock InstallerLock,
    mut agreement: DeviceAgreement<'lock>,
    operation: Operation,
    journal_digest: &ManifestDigest,
    previous: &'held mut PublishedRelease<'lock>,
    destination: &'held mut PublishedRelease<'lock>,
    #[cfg(test)] hooks: &mut Hooks<'_>,
) -> Result<PreparedSelection<'held, 'lock>, &'static str> {
    if !matches!(operation, Operation::Upgrade | Operation::Rollback) {
        return Err(MISMATCH);
    }
    agreement.revalidate_for_owner(owner)?;
    owner.require_jobs_absent()?;
    let (pending, observation) = pending::inspect_pending(
        owner,
        Some(previous),
        destination,
        #[cfg(test)]
        hooks.check.as_mut().map(|check| &mut **check as Check<'_>),
    )?;
    pending.inner.require_pin(operation, journal_digest)?;
    if observation != Observation::PreviousSelection {
        return Err("pending selection is not previous selection");
    }
    let retained = pending.inner.inspection.inner;
    let previous_link = retained.snapshot.retain_current()?.ok_or(MISMATCH)?;
    let name = CString::new(format!(
        ".selection-{}",
        retained
            .intent
            .transaction
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
    .map_err(|_| UNSAFE)?;
    let claim = retained.intent.destination;
    let link = RetainedLink::open(
        retained.destination.selection_parent(),
        name,
        claim.manifest,
    )?;
    if link.identity() != (claim.device, claim.inode) {
        return Err("pending candidate identity mismatch");
    }
    let mut inner = Prepared {
        agreement,
        retained,
        link,
        previous_link: Some(previous_link),
        journal: pending.inner.journal,
    };
    inner.agreement.revalidate_for_owner(owner)?;
    inner.custody()?;
    // A protected journal may have been interrupted immediately after chmod.
    // Restore the original preparation durability boundary on these held FDs.
    #[cfg(test)]
    if hooks.recovery_sync_error == Some(RecoverySync::Journal) {
        return Err("selection journal sync failed");
    }
    inner
        .journal
        .sync(inner.retained.destination.selection_parent())?;
    #[cfg(test)]
    if hooks.recovery_sync_error == Some(RecoverySync::Parent) {
        return Err("selection parent sync failed");
    }
    inner
        .retained
        .destination
        .selection_parent()
        .sync_all()
        .map_err(|_| "selection parent sync failed")?;
    inner.custody()?;
    inner.retained.snapshot.reobserve_unchanged()?;
    owner.require_jobs_absent()?;
    // The normal commit revalidates this full retained capability around its
    // fresh device await, then captures the ordinary BeforeRename inventory.
    Ok(PreparedSelection { inner })
}
