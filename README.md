# Repack for Virtax

Reclaim space from written snapshot layers while a VM sleeps. Repack builds a shorter chain on a separate disk, reopens it and compares every byte before switching the original disk over. The VM keeps its disk ID and saved memory.

In a [live KVM run](#measured-on-kvm), a 256 MiB SQLite disk accumulated **8 GiB** of pool allocations above a retained point. Repack reduced that to **128 MiB**. The same process resumed with all 65 transactions, and a second VM reused 119 of the released storage locations.

```text
Before   [ retained base × 2 ][ 64 written layers ][ writable top ]
After    [ retained base × 2 ][ verified overlay ][ writable top ]
```

[Use Repack](#use-repack) · [Run the benchmark](#run-the-benchmark) · [Build and install](#build-and-install) · [Safety and recovery](#safety-and-recovery)

## Why deletion leaves a long chain

A Virtax point saves a machine at an instant. After the next write, its current disk can still read older blocks from the frozen layers below it. Removing a point drops that point's references. The running disk can keep the whole history alive, even when it repeatedly overwrites the same small region. Virtax [already removes empty layers](cluster/src/apply/holds_nothing.rs). Repack handles layers containing data.

This is a fork of [Boxd's Virtax v0.1.26](https://github.com/boxd-sh/virtax/releases/tag/v0.1.26) for an isolated, single-node file pool. **Use a dedicated test cluster with the matching fork build on every service.** The agreed change is new. Stock nodes cannot replay it safely. [Install the fork](#build-and-install) before trying the commands below.

## Use Repack

Run on the control host with Bash, `jq`, an authenticated `vx` and access to the local control configuration. `VIRTAX_API` and `VIRTAX_API_KEY` must point to the same cluster as that configuration. Use a clean, trusted Python 3 OCI disk for the helper. It gets raw access to both copies. Keep the helper template separate from all workload disks.

```bash
repack_control() {
  sudo --preserve-env=VIRTAX_API,VIRTAX_API_KEY virtax-control \
    --config /etc/virtax/control.toml "$@"
}
helper=$(vx --json disk from-image docker.io/library/python:3.13-alpine \
  --name repack-runtime | jq -er .id)
vx disk wait "$helper" >/dev/null

vx machine list
vx point list
```

Choose the machine, an earlier retained point and the block name, such as `data`. Supply IDs for the machine and point. The base must be that block's same-sized frozen predecessor.

```bash
read -r -p 'Machine ID: ' machine
read -r -p 'Retained point ID: ' point
block=data
disk=$(vx --json machine get "$machine" | jq -er --arg b "$block" \
  '.shape.devices[] | select(.kind=="block" and .name==$b) | .disk')
base=$(vx --json point get "$point" | jq -er --arg b "$block" \
  '.disks[] | select(.name==$b) | .disk')

if [[ $(vx --json machine get "$machine" | jq -r .phase) == running ]]; then
  vx machine hibernate "$machine" --wait
fi
repack_control layers "$disk"
repack_control repack "$machine" "$disk" --base "$base" --helper "$helper"
```

The default is a read-only preview. It reports the number of frozen layers, the base to keep, and how many segments the newer layers hold exclusively or share with other disks. Preview checks cluster metadata only; `--apply` refuses disks with visible partitions or holders and cleans up. If storage is still releasing the disk, wait for `OPEN` and `HELD` to clear and preview again. A new overlay also consumes space. Shared layers may yield no savings.

```bash
repack_control repack "$machine" "$disk" --base "$base" --helper "$helper" --apply
repack_control layers "$disk"
vx cluster pool
```

Repack leaves the owner hibernated. After checking the result, run `vx machine wake "$machine" --wait`. The reusable helper template remains on the cluster.

## Run the benchmark

On a quiet, disposable one-node cluster, run from the repository root with the helper above. The driver creates a SQLite ledger, a writable sibling, a second VM to reuse the space, and two test forks. It removes its own guests, points and disks on success. Set aside enough free pool capacity for the chain, scratch disks and the second workload above the reserve. The measured node had a 64 GiB pool with a 16 GiB reserve.

**`--restart` stops and starts control, worker, storage and ingress together on this host.** It checks that all guests are stopped or hibernated. Omit it for a run without a service restart. The script never shuts down the host.

```bash
set -o pipefail
sudo --preserve-env=VIRTAX_API,VIRTAX_API_KEY python3 control/try/repack/benchmark.py \
  --helper "$helper" --cycles 64 --reuse-mib 8192 --restart | tee run.jsonl
jq -c 'select(.event=="result" or .event=="reuse" or .event=="readback" or .event=="complete")' run.jsonl
```

For a short run use `--cycles 4 --reuse-mib 512`. The reuse check fails if the allocator picks no newly released addresses. Use the full workload for the measured case. On failure, inspect the printed IDs and the test objects left on the cluster before cleanup.

### Measured on KVM

[Raw run](control/try/repack/results/64-cycles.jsonl) · [Refusal run](control/try/repack/results/refusals.jsonl) · [Workload](control/try/repack/benchmark.py) · [Source tested](https://github.com/markmdev/virtax-repack/tree/db6851c5a9f70d7d4f0c69e0110c2551fceb8752)

29 December 2026, one nested KVM worker on an eight-vCPU N2, Ubuntu 26.04.1, Linux 7.0.0-1022-gcp. Control, ingress and the worker reported the same build, `dadddbacb7912842`. This is one run on a small disk with repeated overwrites.

| Measurement | Before | After cleanup |
| --- | ---: | ---: |
| Frozen layers on the ledger disk | 66 | 3 |
| Segments on that disk, including the base | 132 | 6 |
| Segments above the retained base | 128 | 2 |
| Whole pool in use | 16,704 MiB | 8,640 MiB |

Each segment is 64 MiB. The retained point and writable sibling shared four base segments. Repack returned **126 segments, or 7.875 GiB**. That is **98.44%** of the 128 above the base. These figures measure pool allocation. The file pool keeps its configured size, and the guest still sees a 256 MiB disk.

The [ledger](control/try/repack/ledger.py) used SQLite WAL with full synchronization. Three idle captures left its chain unchanged. Each of the next 64 transactions updated the database and overwrote a 64 KiB pattern, followed by a capture, wait and deletion. The driver checked every row against its own generated ledger, plus SQLite integrity, the pattern and a random marker held in the guest process.

- **14.81 s to repack**, with **15.51 s** from the hibernate request through the first correct ledger response. Peak sampled pool usage was 384 MiB above the starting allocation. The helper wrote 2,805,760 changed bytes, including 65,536 explicit zero bytes.
- **119 pool addresses reused.** A second VM wrote 8 GiB. Of 134 newly allocated segments, 119 had belonged to the old chain. The driver compares pool name and offset from `virtax-control layers --places`, excluding the second disk's initial allocations. After the service restart the entire file matched its original SHA-256.
- **Four histories checked after reuse and restart.** The owner and a fork of its post-repack capture each held 66 rows, including a write after wake. The sibling held its own two rows. A fresh fork of the early point held only the original row and the original nonzero pattern. All retained the process marker and passed integrity checks.

The Linux cluster suite passed 1,342 tests, with 18 ignored by default. See [the refusal matrix](#exercise-refusals) for the failure cases exercised on KVM.

## Safety and recovery

1. **Check the owner.** The [operator](control/bin/src/operator/repack.rs) checks the build, phase, attachment, size and ordered base prefix. The disk must be ready and unpinned. On apply, it copies the sleeping disk and the retained point's disk. Neither original is attached to the helper.
2. **Copy changes.** A disposable VM with no network identifies both unmounted devices by virtio serial, checks sizes and opens them exclusively. The [block copier](control/bin/src/operator/repack/blocks.py) uses direct I/O and writes differing 4 KiB blocks, including explicit zeroes. A hole could reveal old data from the base.
3. **Prove persistence.** The helper is stopped and removed. The operator waits for the cluster record to show no open or held worker, every frozen layer whole and zero live segments. Guest flush alone cannot establish that. A new helper opens fresh copies and compares every byte with ordinary reads. It also prints the verified disk’s SHA-256.
4. **Commit once.** [ReplaceFrozen](cluster/src/apply/repack.rs) rechecks the hibernated owner, both disks' size and ordered frozen IDs, release, persistence and outstanding captures. It replaces the full frozen list in one agreed change. Taking a copy can rename an empty live layer, so the owner keeps its current writable top. The [existing collector](cluster/src/apply/pool.rs) frees only unreferenced layers.
5. **Release scratch space.** Repack removes the verification helper before the agreed change and removes temporary disks afterwards. A lost reply triggers a read of the owner's chain. An exact replacement confirms success. If the result cannot be established, the operator reports the uncertainty and leaves the disks for inspection.

If interrupted, inspect `vx machine list`, `vx disk list` and `repack_control layers ID` against the IDs printed by this run. Remove a leftover helper before its disks. Confirm the owner still names either its original layers or the verified replacement before deleting scratch copies by ID. A leftover source copy can hold the entire old chain. Never edit pool files, mark populated layers empty or replay a proposal by hand.

**Limits.** Offline only. Both scans scale with logical disk size. Each guest command has a 45-minute timeout. The helper requires a logical size divisible by 4 KiB and refuses devices with visible partitions, mounts or holders. Keep room for both histories during maintenance. The operator, runtime image and control host must be trusted. Consensus validates identities and ownership. It cannot certify what a guest read. Other copies, points and pins can retain old segments. Fork a retained point from copies of its own saved disks. A byte-equivalent repacked disk need not have the same layer identities. One local file pool offers no second replica. Multi-node rollout, rolling upgrades, power loss during a swap and production durability have not been tested.

## Build and install

Start with a working [one-server Virtax installation](https://docs.virtax.dev/setup/install/one-server) pinned to v0.1.26 on Linux x86-64 with KVM and matching kernel headers. Use a separate cluster you can discard. Follow the [upstream build prerequisites](CONTRIBUTING.md#building-from-source) and the versions pinned in [setup](setup). The measured build used Rust 1.100.1, the pinned nightly with rust-src for eBPF, bpf-linker 0.13.0, Zig 0.17.1 and Go 1.27.5. Run the following in a Git checkout of this fork.

```bash
(cd worker/images && go mod download)
cargo test --locked -p virtax-cluster --config profile.test.package.virtax-cluster.debug=0
CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  cargo build --locked --release -p virtax-cli -p virtax-control -p virtax-worker -p virtax-ingress
```

Stop or hibernate all guests first. Install the three server binaries as a set. The storage service also uses the worker executable. The guest assets, VMM and host module remain from v0.1.26.

```bash
set -e
sudo systemctl stop virtax-worker virtax-storage virtax-ingress virtax-control
for bin in virtax-control virtax-ingress virtax-worker vx; do
  sudo install -m 755 "target/release/$bin" "/usr/local/bin/$bin"
done
sudo systemctl start virtax-control virtax-ingress virtax-storage virtax-worker
vx node list
vx cluster version
```

Wait for worker and ingress to be healthy. Confirm every build ID matches. Do not mix in stock binaries or downgrade a cluster that has recorded Repack changes.

### Exercise refusals

The [live race test](control/bin/src/operator/repack/live.rs) runs only when requested on disposable guests. Build the test client and give its executable to the same workload driver.

```bash
testbin=$(cargo test --locked -p virtax-control --bin virtax-control --no-run \
  --config profile.test.package.virtax-cluster.opt-level=0 \
  --config profile.test.package.virtax-cluster.debug=0 \
  --config profile.test.package.virtax-control.debug=0 \
  --message-format=json | jq -r 'select(.reason=="compiler-artifact" and .profile.test and .executable!=null) | .executable')
sudo --preserve-env=VIRTAX_API,VIRTAX_API_KEY python3 control/try/repack/benchmark.py \
  --helper "$helper" --cycles 4 --races "$testbin"
```

| Live case | Observed result |
| --- | --- |
| Running owner | Preview refused before staging |
| Verified stage attached to another helper | Cluster refused the swap while the disk was open |
| One byte changed on the staged copy | Fresh comparison failed in the first MiB |
| Wake agreed before the swap | Cluster refused the pending change |
| Write and rehibernate after verification | Stale chain refused, newer write preserved |
| Successful reply intentionally discarded by the test client | Agreed chain confirmed success without a retry |

The [cluster tests](cluster/src/apply/repack/tests.rs) separately cover open-only and held-only worker records, incomplete persistence, changed size, retained history, restart and retry.

## Credits and licensing

Built for the Virtax Holiday Hackathon. This fork adds the offline operator, conditional cluster change, allocation inspection, tests and reproducible workload. The hypervisor, guest runtime, storage engine, point and hibernation mechanisms, control API and `vx` are from [Virtax v0.1.26](https://github.com/boxd-sh/virtax/tree/v0.1.26).

Copyright (c) 2026 Azin Tech Operating Company B.V.

Virtax core is source-available under PolyForm Noncommercial 1.0.0 with the Virtax Small Company Exception. The edge and kernel components have separate terms. See [LICENSE](LICENSE), [LICENSES](LICENSES/), [NOTICE](NOTICE) and [REUSE.toml](REUSE.toml).
