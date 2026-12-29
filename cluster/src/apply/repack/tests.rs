#![allow(deprecated, reason = "tests build and read agreed states whole")]
use super::super::*;
use prost::Message;
use proto::stored_layer_name::Name;

const PLACE: u64 = 1 << 26;

fn change(change: Change) -> proto::Change {
    proto::Change {
        change: Some(change),
    }
}

fn ask(state: &mut State, asked: Change) -> Outcome {
    apply_to(state, change(asked))
}

#[track_caller]
fn done<M: Message + Default>(outcome: Outcome) -> M {
    match outcome {
        Outcome::Done(answer) => answer.decode().unwrap(),
        Outcome::Refused(refusal) => panic!("refused: {refusal:?}"),
    }
}

#[track_caller]
fn ok(outcome: Outcome) {
    if let Outcome::Refused(refusal) = outcome {
        panic!("refused: {refusal:?}");
    }
}

#[track_caller]
fn refused(outcome: Outcome) {
    assert!(matches!(outcome, Outcome::Refused(_)));
}

thread_local! {
    static TOLD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn report(state: &mut State, reported: Reported) -> Outcome {
    TOLD.set(TOLD.get() + 1);
    ask(
        state,
        Change::Reported(proto::Reported {
            reported: Some(reported),
            by: "w1".into(),
            incarnation: 1,
            sequence: TOLD.get(),
            ..Default::default()
        }),
    )
}

#[track_caller]
fn transition(state: &mut State, machine: &str, to: Phase) {
    ok(report(
        state,
        Reported::Transition(proto::Transition {
            machine: machine.into(),
            to: to as i32,
            on: "w1".into(),
        }),
    ));
}

#[track_caller]
fn lets_go(state: &mut State, disk: &str) {
    ok(report(
        state,
        Reported::Dropped(proto::reported::Dropped {
            node: "w1".into(),
            volumes: vec![disk.into()],
        }),
    ));
}

#[track_caller]
fn grant(state: &mut State, at: u64, name: Name) {
    ok(report(
        state,
        Reported::Granted(proto::reported::Granted {
            granted: Some(proto::Segment {
                on: "pool-a".into(),
                at: at * PLACE,
                r#use: None,
            }),
            to: Some(proto::StoredLayerName { name: Some(name) }),
            by: "w1".into(),
            ..Default::default()
        }),
    ));
}

#[track_caller]
fn whole(state: &mut State, layer: &str) {
    ok(report(state, Reported::Whole(disk_layer(layer))));
}

#[track_caller]
fn frozen_into(state: &mut State, disk: &str, live: &str) {
    ok(report(
        state,
        Reported::Frozen(proto::reported::Frozen {
            frozen: disk.into(),
            live: live.into(),
        }),
    ));
}

fn at(rules: u32) -> State {
    let mut state = State::from(proto::State {
        rules,
        ..Default::default()
    });
    ok(ask(
        &mut state,
        Change::Join(proto::JoinNode {
            name: "w1".into(),
            at: "10.0.0.1".into(),
            kind: proto::NodeKind::Worker as i32,
            applies: Some(proto::Applies { from: 5, to: 14 }),
            has: Some(virtax_machine::proto::Has {
                architecture: virtax_machine::proto::Architecture::X8664 as i32,
                interrupt_controllers: Vec::new(),
            }),
        }),
    ));
    ok(ask(
        &mut state,
        Change::Health(proto::FoundHealth {
            node: "w1".into(),
            found: proto::Found::Alive as i32,
        }),
    ));
    state
}

#[track_caller]
fn disk(state: &mut State, id: &str) {
    ok(ask(
        state,
        Change::CreateDisk(proto::CreateDisk {
            id: id.into(),
            size: 1 << 30,
            live: format!("{id}-live"),
            base: format!("{id}-base"),
            ..Default::default()
        }),
    ));
    ok(report(
        state,
        Reported::Ready(proto::ReadyDisk {
            disk: id.into(),
            ..Default::default()
        }),
    ));
}

fn machine(state: &mut State, id: &str, boot: &str) {
    ok(ask(
        state,
        Change::CreateMachine(proto::CreateMachine {
            id: id.into(),
            start: Some(model::Start {
                from: Some(model::start::From::Efi(model::FromEfi {
                    disk: boot.into(),
                    size: Some(model::Size {
                        cpus: 1,
                        memory: 1 << 28,
                        most: None,
                    }),
                    ..Default::default()
                })),
            }),
            on: "w1".into(),
            ..Default::default()
        }),
    ));
    transition(state, id, Phase::Running);
}

fn point(state: &mut State, point: &str, top: &str) {
    ok(ask(
        state,
        Change::CaptureMachine(proto::CaptureMachine {
            machine: "m1".into(),
            point: point.into(),
            disks: vec![proto::CapturedDisk {
                name: BOOT_BLOCK.into(),
                disk: format!("{point}-disk"),
                live: format!("{point}-unused"),
            }],
            ..Default::default()
        }),
    ));
    ok(report(
        state,
        Reported::Taken(proto::TakenHere {
            point: point.into(),
            of: Some(proto::Taken {
                memory: Vec::new(),
                disks: vec![proto::TakenDisk {
                    name: BOOT_BLOCK.into(),
                    volume: "d1".into(),
                    top: top.into(),
                }],
            }),
            machine: "m1".into(),
        }),
    ));
}

fn hibernated(state: &mut State, hidden: &str, at: u64) {
    ok(ask(
        state,
        Change::HibernateMachine(proto::HibernateMachine {
            machine: "m1".into(),
        }),
    ));
    ok(report(
        state,
        Reported::Taken(proto::TakenHere {
            point: hidden.into(),
            of: Some(proto::Taken {
                memory: Vec::new(),
                disks: vec![proto::TakenDisk {
                    name: BOOT_BLOCK.into(),
                    volume: "d1".into(),
                    top: String::new(),
                }],
            }),
            machine: "m1".into(),
        }),
    ));
    grant(state, at, Name::State(hidden.into()));
    ok(report(state, Reported::Kept(hidden.into())));
    transition(state, "m1", Phase::Hibernated);
}

fn chain(state: &State, of: &str) -> Vec<String> {
    volume(state, of)
        .unwrap()
        .chain
        .iter()
        .map(|layer| layer.layer.clone())
        .collect()
}

fn frozen(state: &State, of: &str) -> Vec<String> {
    volume(state, of)
        .unwrap()
        .chain
        .iter()
        .filter(|layer| layer.is() == Is::Frozen)
        .map(|layer| layer.layer.clone())
        .collect()
}

fn used(state: &State) -> usize {
    state
        .segments()
        .iter()
        .filter(|segment| {
            matches!(
                segment.r#use,
                Some(proto::segment::Use::Held(_) | proto::segment::Use::Sealed(_))
            )
        })
        .count()
}

fn copy(state: &mut State, id: &str, of: &str) -> Outcome {
    ask(
        state,
        Change::CopyDisk(proto::CopyDisk {
            id: id.into(),
            disk: of.into(),
            live: format!("{id}-live"),
            source_live: format!("{of}-renamed-by-{id}"),
            ..Default::default()
        }),
    )
}

const DEEP: u64 = 80;

fn deep(rules: u32) -> State {
    let mut state = at(rules);
    disk(&mut state, "d1");
    machine(&mut state, "m1", "d1");
    grant(&mut state, 0, Name::Disk("d1-base".into()));
    whole(&mut state, "d1-base");
    grant(&mut state, 1, Name::Disk("d1-live".into()));
    frozen_into(&mut state, "d1", "g1");
    whole(&mut state, "d1-live");
    point(&mut state, "early", "d1-live");
    for n in 1..=DEEP {
        grant(&mut state, 1 + n, Name::Disk(format!("g{n}")));
        frozen_into(&mut state, "d1", &format!("g{}", n + 1));
        whole(&mut state, &format!("g{n}"));
    }
    hibernated(&mut state, "m1.h1", 500);
    state
}

fn staged(state: &mut State) {
    done::<model::Disk>(copy(state, "stage", "early-disk"));
    disk(state, "helper");
    grant(state, 900, Name::Disk("helper-base".into()));
    whole(state, "helper-base");
    ok(ask(
        state,
        Change::CreateMachine(proto::CreateMachine {
            id: "m2".into(),
            start: Some(model::Start {
                from: Some(model::start::From::Efi(model::FromEfi {
                    disk: "helper".into(),
                    size: Some(model::Size {
                        cpus: 1,
                        memory: 1 << 28,
                        most: None,
                    }),
                    ..Default::default()
                })),
            }),
            devices: ["src", "stage"]
                .map(|name| proto::NewDevice {
                    kind: Some(proto::new_device::Kind::Block(model::BlockDevice {
                        name: name.into(),
                        disk: name.into(),
                        mount_at: None,
                    })),
                })
                .into(),
            on: "w1".into(),
            ..Default::default()
        }),
    ));
    transition(state, "m2", Phase::Running);
    grant(state, 901, Name::Disk("stage-live".into()));
}

fn helper_ends(state: &mut State) {
    ok(ask(
        state,
        Change::StopMachine(proto::StopMachine {
            machine: "m2".into(),
            force: true,
            grace: 0,
        }),
    ));
    frozen_into(state, "stage", "stage-next");
    transition(state, "m2", Phase::Stopped);
}

fn swap(state: &State) -> Change {
    Change::ReplaceFrozen(proto::ReplaceFrozen {
        disk: "d1".into(),
        staged: "stage".into(),
        machine: "m1".into(),
        size: 1 << 30,
        was: frozen(state, "d1"),
        put: frozen(state, "stage"),
    })
}

#[track_caller]
fn removed(state: &mut State, disk: &str) {
    ok(ask(
        state,
        Change::RemoveDisk(proto::RemoveDisk { disk: disk.into() }),
    ));
}

#[test]
fn the_whole_repack() {
    let mut state = deep(14);

    refused(copy(&mut state, "src", "d1"));
    lets_go(&mut state, "d1");

    let (frozen_before, live_before) = (frozen(&state, "d1"), chain(&state, "d1").pop());
    done::<model::Disk>(copy(&mut state, "src", "d1"));
    assert_eq!(frozen(&state, "d1"), frozen_before);
    assert_ne!(chain(&state, "d1").last(), live_before.as_ref());

    staged(&mut state);
    let helper = machine_at(&state, "m2").unwrap();
    assert!(
        blocks(helper.shape.as_ref())
            .skip(1)
            .all(|block| block.mount_at.is_none())
    );
    assert_eq!(nets(helper.shape.as_ref()).count(), 0);

    let early = swap(&state);
    refused(ask(&mut state, early));
    helper_ends(&mut state);
    let early = swap(&state);
    refused(ask(&mut state, early));
    whole(&mut state, "stage-live");
    lets_go(&mut state, "stage");
    lets_go(&mut state, "src");
    lets_go(&mut state, "helper");
    ok(ask(
        &mut state,
        Change::RemoveMachine(proto::RemoveMachine {
            machine: "m2".into(),
        }),
    ));
    removed(&mut state, "src");

    let the_swap = swap(&state);
    let (live, taken, used_before) = (
        chain(&state, "d1").pop(),
        state.table::<Taken>().len(),
        used(&state),
    );
    ok(ask(&mut state, the_swap.clone()));
    assert_eq!(
        chain(&state, "d1"),
        ["d1-base", "d1-live", "stage-live", &live.clone().unwrap()]
    );
    assert_eq!(
        used_before - used(&state),
        DEEP as usize,
        "the old tail is given back in the same change"
    );
    assert_eq!(
        state.table::<Taken>().len(),
        taken,
        "the hibernation is kept"
    );
    assert_eq!(
        frozen(&state, "early-disk"),
        ["d1-base", "d1-live"],
        "the old point is as it was"
    );

    refused(ask(&mut state, the_swap));

    removed(&mut state, "stage");
    assert_eq!(
        state.segments().held_for(&disk_layer("stage-live")).count(),
        0
    );
    assert!(pool::has_segments(&state, &disk_layer("stage-live")));
    assert!(whole_layer(&state, &disk_layer("stage-live")));

    let mut state = restarted(&state);
    assert_eq!(chain(&state, "d1").len(), 4);

    ok(ask(
        &mut state,
        Change::WakeMachine(proto::WakeMachine {
            machine: "m1".into(),
            on: String::new(),
        }),
    ));
    transition(&mut state, "m1", Phase::Running);
    let live = live.unwrap();
    grant(&mut state, 902, Name::Disk(live.clone()));
    frozen_into(&mut state, "d1", "after");
    whole(&mut state, &live);
    point(&mut state, "late", &live);
    assert_eq!(
        frozen(&state, "late-disk"),
        ["d1-base", "d1-live", "stage-live", &live]
    );

    done::<model::Disk>(copy(&mut state, "fork", "early-disk"));
    assert_eq!(point_disks_refused(&state, "early", "fork", []), None);
}

fn restarted(state: &State) -> State {
    let place = tempfile::tempdir().expect("a place");
    let place = place.path().join("store");
    let at = crate::state::KeptAt::default();
    drop(crate::state::Keeper::fill(&place, &at, state).expect("kept"));
    let (_, read) = crate::state::Keeper::open(&place)
        .expect("opens")
        .read()
        .expect("reads")
        .expect("a position");
    assert!(read == *state, "the state read back is the state kept");
    read
}

fn ready() -> State {
    let mut state = deep(14);
    lets_go(&mut state, "d1");
    done::<model::Disk>(copy(&mut state, "src", "d1"));
    staged(&mut state);
    helper_ends(&mut state);
    whole(&mut state, "stage-live");
    for disk in ["stage", "src", "helper"] {
        lets_go(&mut state, disk);
    }
    ok(ask(
        &mut state,
        Change::RemoveMachine(proto::RemoveMachine {
            machine: "m2".into(),
        }),
    ));
    state
}

#[test]
fn wake_before_the_swap_disallows_replacement() {
    let mut state = ready();
    let late = swap(&state);
    ok(ask(
        &mut state,
        Change::WakeMachine(proto::WakeMachine {
            machine: "m1".into(),
            on: String::new(),
        }),
    ));
    let before = chain(&state, "d1");
    refused(ask(&mut state, late));
    assert_eq!(chain(&state, "d1"), before);
}

#[test]
fn the_staging_disk_removed_first_loses_the_replacement() {
    let mut state = ready();
    assert!(pool::has_segments(&state, &disk_layer("stage-live")));
    removed(&mut state, "stage");
    assert!(
        !pool::has_segments(&state, &disk_layer("stage-live")),
        "given back at once"
    );
}

#[test]
fn an_old_point_with_the_owners_own_disk() {
    let mut state = ready();
    let refused_before = point_disks_refused(&state, "early", "d1", []);
    let the_swap = swap(&state);
    ok(ask(&mut state, the_swap));
    let refused_after = point_disks_refused(&state, "early", "d1", []);
    assert!(refused_before.is_some() && refused_after.is_some());
}

#[test]
fn a_point_captured_asleep_keeps_the_tail() {
    let mut state = ready();
    ok(ask(
        &mut state,
        Change::CaptureMachine(proto::CaptureMachine {
            machine: "m1".into(),
            point: "asleep".into(),
            disks: vec![proto::CapturedDisk {
                name: BOOT_BLOCK.into(),
                disk: "asleep-disk".into(),
                live: "asleep-unused".into(),
            }],
            ..Default::default()
        }),
    ));
    let before = used(&state);
    let the_swap = swap(&state);
    ok(ask(&mut state, the_swap));
    assert_eq!(before, used(&state));
}

#[test]
fn the_boundary_between_written_and_persisted() {
    let mut state = deep(14);
    lets_go(&mut state, "d1");
    done::<model::Disk>(copy(&mut state, "src", "d1"));
    staged(&mut state);
    helper_ends(&mut state);
    ok(ask(
        &mut state,
        Change::RemoveMachine(proto::RemoveMachine {
            machine: "m2".into(),
        }),
    ));
    let now = swap(&state);
    refused(ask(&mut state, now));
    whole(&mut state, "stage-live");
    let now = swap(&state);
    refused(ask(&mut state, now));
    lets_go(&mut state, "stage");
    let stale = swap(&state);
    done::<model::Disk>(copy(&mut state, "another", "d1"));
    ok(ask(&mut state, stale));
    let kept = used(&state);
    for copy in ["another", "src"] {
        lets_go(&mut state, copy);
        removed(&mut state, copy);
    }
    assert_eq!(kept - used(&state), DEEP as usize);
}

#[test]
fn a_disk_written_since_it_was_compared() {
    let mut state = ready();
    let stale = swap(&state);
    ok(ask(
        &mut state,
        Change::WakeMachine(proto::WakeMachine {
            machine: "m1".into(),
            on: String::new(),
        }),
    ));
    transition(&mut state, "m1", Phase::Running);
    let live = chain(&state, "d1").pop().unwrap();
    grant(&mut state, 950, Name::Disk(live.clone()));
    frozen_into(&mut state, "d1", "newer");
    whole(&mut state, &live);
    hibernated(&mut state, "m1.h2", 951);
    lets_go(&mut state, "d1");
    refused(ask(&mut state, stale));
    assert!(
        frozen(&state, "d1").contains(&live),
        "the newer write is kept"
    );
}

#[test]
fn growing_both_disks_does_not_extend_the_comparison() {
    let mut state = ready();
    let stale = swap(&state);
    for id in ["stage", "d1"] {
        ok(ask(
            &mut state,
            Change::GrowDisk(proto::GrowDisk {
                disk: id.into(),
                size: 2 << 30,
            }),
        ));
    }
    let before = chain(&state, "d1");
    refused(ask(&mut state, stale));
    assert_eq!(chain(&state, "d1"), before);
}

#[test]
fn either_disk_open_or_held_blocks_the_swap_even_with_an_empty_top() {
    for disk in ["stage", "d1"] {
        for open in [true, false] {
            let mut state = ready();
            let proposal = swap(&state);
            // WHY: CopyDisk renames an empty live layer. Keep its current name.
            state.update::<Volumes, _>(&disk.to_owned(), |v| {
                if open {
                    v.open = Some("w1".into());
                } else {
                    v.held = Some("w1".into());
                }
            });
            let before = chain(&state, "d1");
            refused(ask(&mut state, proposal));
            assert_eq!(chain(&state, "d1"), before);
        }
    }
}

#[test]
fn live_segments_or_a_changed_staging_chain_refuse_the_swap() {
    let mut state = ready();
    let stale = swap(&state);
    let live = chain(&state, "stage").pop().unwrap();
    grant(&mut state, 951, Name::Disk(live.clone()));
    let before = chain(&state, "d1");
    refused(ask(&mut state, stale.clone()));
    frozen_into(&mut state, "stage", "changed");
    let current = swap(&state);
    refused(ask(&mut state, current));
    whole(&mut state, &live);
    refused(ask(&mut state, stale));
    assert_eq!(chain(&state, "d1"), before);
}

#[test]
fn incomplete_frozen_layer_without_segments_refuses_the_swap() {
    for disk in ["stage", "d1"] {
        let mut state = ready();
        frozen_into(&mut state, disk, "gap-next");
        assert!(copy_refused(&state, disk).is_none());
        let before = chain(&state, "d1");
        let proposal = swap(&state);
        refused(ask(&mut state, proposal));
        assert_eq!(chain(&state, "d1"), before);
    }
}

#[test]
fn sealed_live_segments_refuse_the_swap() {
    for disk in ["stage", "d1"] {
        let mut state = ready();
        let live = chain(&state, disk).pop().expect("live layer");
        grant(&mut state, 960, Name::Disk(live.clone()));
        whole(&mut state, &live);
        assert!(copy_refused(&state, disk).is_none());
        let before = chain(&state, "d1");
        let proposal = swap(&state);
        refused(ask(&mut state, proposal));
        assert_eq!(chain(&state, "d1"), before);
    }
}
