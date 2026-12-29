use super::{Outcome, SEEDS, adapter, generator, kind, model, proto, steps};

pub(super) fn kinds() -> std::collections::BTreeSet<String> {
    SEEDS
        .into_iter()
        .flat_map(newest_changes)
        .map(|c| kind(&c))
        .collect()
}

fn newest_changes(seed: u64) -> Vec<proto::Change> {
    use prost::Message;
    use proto::change::Change;
    use virtax_cluster::state::{Machines, Volumes};
    let rules = virtax_cluster::APPLIES.to;
    let mut log = generator::generated(seed, steps(seed), rules);
    if steps(seed) != 0 {
        return log;
    }
    let mut state = adapter::hold_whole(&generator::start(rules, seed));
    for change in &log {
        adapter::apply(&mut state, change.clone());
    }
    let mut apply = |state: &mut adapter::Held, change| {
        let wire = proto::Change {
            change: Some(change),
        }
        .encode_to_vec();
        let change = proto::Change::decode(wire.as_slice()).expect("decode generated change");
        log.push(change.clone());
        adapter::apply(state, change)
    };
    let machines = state
        .table::<Machines>()
        .in_order()
        .filter(|m| m.phase() == model::Phase::Hibernated)
        .flat_map(|m| {
            m.shape
                .iter()
                .flat_map(|s| &s.devices)
                .filter_map(move |d| match &d.kind {
                    Some(model::device::Kind::Block(b)) => Some((m.id.clone(), b.disk.clone())),
                    _ => None,
                })
        })
        .collect::<Vec<_>>();
    for (machine, disk) in machines {
        let volume = state
            .table::<Volumes>()
            .get(&disk)
            .expect("attached disk volume");
        if let Some(worker) = &volume.held {
            let release = proto::reported::Dropped {
                node: worker.clone(),
                volumes: vec![disk.clone()],
            };
            apply(
                &mut state,
                Change::Reported(proto::Reported {
                    reported: Some(proto::reported::Reported::Dropped(release)),
                    ..Default::default()
                }),
            );
        }
        let volume = state
            .table::<Volumes>()
            .get(&disk)
            .expect("released disk volume");
        let size = volume.size;
        let was = volume
            .chain
            .iter()
            .filter(|l| l.is() == proto::chain_layer::Is::Frozen)
            .map(|l| l.layer.clone())
            .collect::<Vec<_>>();
        let staged = format!("repack-{disk}");
        let copy = Change::CopyDisk(proto::CopyDisk {
            id: staged.clone(),
            disk: disk.clone(),
            live: format!("{staged}-live"),
            source_live: format!("{staged}-owner"),
            ..Default::default()
        });
        if !matches!(apply(&mut state, copy), Outcome::Done(_)) {
            continue;
        }
        let replace = |size| {
            Change::ReplaceFrozen(proto::ReplaceFrozen {
                machine: machine.clone(),
                disk: disk.clone(),
                staged: staged.clone(),
                size,
                was: was.clone(),
                put: was.clone(),
            })
        };
        assert!(matches!(
            apply(&mut state, replace(size + 1)),
            Outcome::Refused(_)
        ));
        assert!(matches!(apply(&mut state, replace(size)), Outcome::Done(_)));
        return log;
    }
    panic!("expected a released hibernated disk in the generated log")
}
