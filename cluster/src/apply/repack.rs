use super::*;

fn compared(state: &State, id: &str, size: u64, frozen: &[String]) -> Result<(), Refusal> {
    let disk = disk_at(state, id)?;
    if !disk.ready || disk.frozen || disk.pinned.is_some() {
        return Err(malformed("a ready, writable, unpinned disk"));
    }
    if let Some(refusal) = copy_refused(state, id) {
        return Err(refusal);
    }
    lost::refused(state, [id])?;
    let volume = volume(state, id).ok_or_else(|| no_such_disk(id))?;
    if written_by_a_worker(volume) || !volume.captures.is_empty() {
        return Err(malformed(
            "a disk no worker has open or holds and no capture waits for",
        ));
    }
    let Some((live, layers)) = volume.chain.split_last() else {
        return Err(malformed("a writable disk"));
    };
    if size != disk.size
        || size != volume.size
        || !layers.iter().map(|layer| &layer.layer).eq(frozen)
    {
        return Err(malformed("the disk size and frozen layers as compared"));
    }
    if live.is() != Is::Live || pool::has_segments(state, &disk_layer(&live.layer)) {
        return Err(malformed("an empty live layer"));
    }
    if !layers
        .iter()
        .all(|layer| layer.is() == Is::Frozen && whole_layer(state, &disk_layer(&layer.layer)))
    {
        return Err(malformed("frozen layers whole in the pool"));
    }
    Ok(())
}

pub(super) fn replace_frozen(state: &mut State, change: proto::ReplaceFrozen) -> Applied {
    let machine = machine_at(state, &change.machine)?;
    if machine.phase() != Phase::Hibernated
        || machine.wanted() != Phase::Hibernated
        || machine.moving.is_some()
        || machine.arriving.is_some()
    {
        return Err(on_its_way(machine));
    }
    if using(state, &change.disk).as_deref() != Some(&change.machine) {
        return Err(malformed("a disk of the hibernated machine"));
    }
    if let Some(user) = using(state, &change.staged) {
        return Err(model::DiskInUse {
            disk: change.staged,
            machine: user,
        }
        .into());
    }
    compared(state, &change.disk, change.size, &change.was)?;
    compared(state, &change.staged, change.size, &change.put)?;
    // WHY: CopyDisk renames an empty live layer. Keep its current name.
    state.update::<Volumes, _>(&change.disk, |volume| {
        volume.chain.splice(
            ..change.was.len(),
            change.put.iter().map(|id| chain_layer(id, Is::Frozen)),
        );
    });
    Ok(Answer::of(disk_at(state, &change.disk)?))
}

#[cfg(test)]
mod tests;
