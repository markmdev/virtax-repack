use super::{HashSet, Is, State, VolumeByLayer, Volumes, disk_layer, proto, whole_layer};
use proto::volumes_request::Of;

pub(crate) fn answer(state: &State, of: Option<&Of>) -> proto::VolumesAnswer {
    let volumes = volumes_looked(state, of);
    let mut places = Vec::new();
    if let Some(Of::Places(_)) = of {
        for layer in volumes.iter().flat_map(|v| &v.chain) {
            places.extend(
                state
                    .segments()
                    .on_layer(&disk_layer(&layer.layer))
                    .map(|(_, p)| proto::SegmentAt {
                        on: p.on.clone(),
                        at: p.at,
                    }),
            );
        }
    }
    proto::VolumesAnswer { volumes, places }
}

pub fn volumes_looked(
    state: &State,
    of: Option<&proto::volumes_request::Of>,
) -> Vec<proto::VolumeLook> {
    let volumes = state.table::<Volumes>();
    let matched: Vec<&proto::Volume> = match of {
        Some(Of::Disk(disk) | Of::Places(disk)) => volumes.get(disk).into_iter().collect(),
        Some(Of::Layer(layer)) => volumes
            .by_in_order::<VolumeByLayer>(layer.clone()..=layer.clone())
            .collect(),
        None => volumes.in_order().collect(),
    };
    let named: HashSet<proto::StoredLayerName> = matched
        .iter()
        .flat_map(|volume| volume.chain.iter().map(|known| disk_layer(&known.layer)))
        .collect();
    let whole: HashSet<&proto::StoredLayerName> = named
        .iter()
        .filter(|layer| whole_layer(state, layer))
        .collect();
    let segments = state.segments().count_each(&named);
    matched
        .into_iter()
        .map(|volume| proto::VolumeLook {
            size: volume.size,
            name: volume.name.clone(),
            open: volume.open.clone(),
            held: volume.held.clone(),
            chain: volume
                .chain
                .iter()
                .map(|known| {
                    let name = disk_layer(&known.layer);
                    proto::LayerLook {
                        layer: known.layer.clone(),
                        live: known.is() == Is::Live,
                        whole: whole.contains(&name),
                        segments: segments.get(&name).copied().unwrap_or(0),
                    }
                })
                .collect(),
        })
        .collect()
}
