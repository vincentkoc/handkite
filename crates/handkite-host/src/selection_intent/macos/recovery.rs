use super::*;

pub(crate) async fn resume<'held, 'lock>(
    owner: &'lock InstallerLock,
    agreement: DeviceAgreement<'lock>,
    operation: Operation,
    journal_digest: &ManifestDigest,
    previous: &'held mut PublishedRelease<'lock>,
    destination: &'held mut PublishedRelease<'lock>,
    #[cfg(test)] hooks: &mut transition::Hooks<'_>,
) -> Result<(), SelectionFailure> {
    let prepared = preparation::resume(
        owner,
        agreement,
        operation,
        journal_digest,
        previous,
        destination,
        #[cfg(test)]
        &mut hooks.preparation,
    )
    .map_err(super::super::recovery::refusal)?;
    transition::finish(
        owner,
        prepared,
        #[cfg(test)]
        hooks,
    )
    .await
}
