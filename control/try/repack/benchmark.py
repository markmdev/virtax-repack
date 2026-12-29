import argparse
import json
import os
import random
import subprocess
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
CONTROL = ["virtax-control", "--config", "/etc/virtax/control.toml"]
START = time.monotonic()


def emit(event, **details):
    print(
        json.dumps(dict(event=event, seconds=round(time.monotonic() - START, 3), **details)),
        flush=True,
    )


def run(*args, timeout=300, **kwargs):
    result = subprocess.run(
        args, check=False, text=True, capture_output=True, timeout=timeout, **kwargs
    )
    if result.returncode:
        raise RuntimeError(f"{args[0]} exited {result.returncode}: {result.stderr.strip()}")
    return result.stdout.strip()


def vx(*args):
    return json.loads(run("vx", "--json", *args))


def disk(*args):
    name = vx("disk", *args)["id"]
    emit("disk", id=name, label=args[-1])
    run("vx", "disk", "wait", name)
    return name


def inside(machine, code, *args):
    return run(
        "vx",
        "machine",
        "exec",
        "--no-terminal",
        machine,
        "--",
        "python3",
        "-I",
        "-S",
        "-c",
        code,
        *args,
        timeout=900,
    )


def ledger(machine, expected, pattern, marker=None, write=False):
    request = expected[-1] + [pattern] if write else []
    state = json.loads(inside(machine, (HERE / "query.py").read_text(), json.dumps(request)))
    if marker is None:
        marker = state["marker"]
    if not marker or state != {
        "marker": marker,
        "pid": 1,
        "pattern": pattern,
        "exact": True,
        "rows": expected,
        "integrity": "ok",
    }:
        raise RuntimeError(f"ledger mismatch on {machine}: {state}")
    emit(
        "ledger",
        machine=machine,
        marker=marker,
        pid=state["pid"],
        rows=len(expected),
        pattern=pattern,
        integrity=state["integrity"],
        transaction=request,
    )
    return marker


def capture(machine, label):
    point = vx("machine", "capture", machine, "--name", label)["id"]
    run("vx", "point", "wait", point)
    return point


def disks(point):
    return {entry["name"]: entry["disk"] for entry in vx("point", "get", point)["disks"]}


def fork(point, label):
    saved = disks(point)
    boot = disk("copy", saved["boot"], "--name", label + "-boot")
    data = disk("copy", saved["data"], "--name", label + "-data")
    guest = vx(
        "machine",
        "create",
        boot,
        "--point",
        point,
        "--name",
        label,
        "--block",
        "data=" + data + ":/data",
        "--wait",
    )["id"]
    emit("fork", point=point, machine=guest, label=label)
    return guest


def tidy(machine):
    if vx("machine", "get", machine)["phase"] == "running":
        run("vx", "machine", "stop", machine, "--force", "--wait")
    run("vx", "machine", "remove", machine, "--disks", "all")


def pool():
    return sum(v["used"] for v in vx("cluster", "pool")["volumes"])


def chain(data, released=True):
    end = time.monotonic() + 180
    while True:
        lines = run(*CONTROL, "layers", data).splitlines()
        layers = [line.split("\t") for line in lines[4:]]
        if not released or (
            lines[1:3] == ["OPEN\t-", "HELD\t-"]
            and all(
                (kind == "live" and count == "0") or (kind == "frozen" and whole == "yes")
                for _, kind, whole, count in layers
            )
        ):
            return layers
        if time.monotonic() > end:
            raise TimeoutError(f"disk still in use: {lines}")
        time.sleep(0.25)


def places(label, data):
    layers = chain(data)
    offsets = set(run(*CONTROL, "layers", "--places", data).splitlines()[1:])
    if len(offsets) != sum(int(layer[3]) for layer in layers):
        raise RuntimeError("pool addresses and segment counts disagree")
    emit(label, disk=data, layers=layers, addresses=sorted(offsets), used=pool())
    return offsets


def restart():
    if any(m["phase"] not in ("stopped", "hibernated") for m in vx("machine", "list")["machines"]):
        raise RuntimeError("stop or hibernate all guests before restarting this dedicated node")
    roles = ["virtax-worker", "virtax-storage", "virtax-ingress", "virtax-control"]
    before = run("systemctl", "show", "-p", "MainPID", "--value", *roles)
    run("systemctl", "stop", *roles)
    run("systemctl", "start", *reversed(roles))
    after = run("systemctl", "show", "-p", "MainPID", "--value", *roles)
    if (
        len(after.split()) != len(roles)
        or "0" in after.split()
        or set(before.split()) & set(after.split())
    ):
        raise RuntimeError("not all services restarted")
    end = time.monotonic() + 120
    while True:
        try:
            nodes = vx("node", "list")
            if len(nodes["members"]) == 2 and all(m["health"] == "alive" for m in nodes["members"]):
                emit(
                    "restart",
                    previous=before.split(),
                    current=after.split(),
                    version=vx("cluster", "version"),
                )
                return
        except RuntimeError as err:
            if time.monotonic() > end:
                raise TimeoutError("control did not recover") from err
        if time.monotonic() > end:
            raise TimeoutError("worker and ingress did not recover")
        time.sleep(1)


def repack(machine, data, base, template):
    command = CONTROL + ["repack", machine, data, "--base", base, "--helper", template]
    prior = chain(data)
    emit("preview", output=run(*command))
    if prior != chain(data):
        raise RuntimeError("preview changed the disk")
    samples = []
    done = threading.Event()

    def sample():
        while not done.is_set():
            samples.append(pool())
            done.wait(0.25)

    with ThreadPoolExecutor(max_workers=1) as monitor:
        observer = monitor.submit(sample)
        start = time.monotonic()
        try:
            output = run(*command, "--apply", timeout=1800)
            elapsed = time.monotonic() - start
        finally:
            done.set()
        observer.result()
    emit("apply", duration=round(elapsed, 3), samples=samples, output=output)


FILL = """
import hashlib, os, random, sys
if os.stat('/load').st_dev == os.stat('/').st_dev:
    raise SystemExit('missing reuse disk')
rng = random.Random(427)
digest = hashlib.sha256()
with open('/load/blob','wb') as stream:
    for _ in range(int(sys.argv[1])):
        buf = rng.randbytes(1024*1024)
        stream.write(buf)
        digest.update(buf)
    stream.flush()
    os.fsync(stream.fileno())
print(digest.hexdigest())
"""
READ = """
import hashlib
with open('/load/blob','rb') as stream:
    print(hashlib.file_digest(stream,'sha256').hexdigest())
"""


def reuse(template, mib, freed):
    data = disk("create", f"{mib + 1024}M", "--name", "reuse-data")
    boot = disk("copy", template, "--name", "reuse-boot")
    empty = places("reuse-empty", data)
    guest = vx(
        "machine",
        "create",
        boot,
        "--name",
        "reuse",
        "--memory",
        "256M",
        "--block",
        "load=" + data + ":/load",
        "--command",
        "sleep",
        "--wait",
        "--",
        "3600",
    )["id"]
    digest = inside(guest, FILL, str(mib))
    run("vx", "machine", "stop", guest, "--force", "--wait")
    written = places("reuse-written", data) - empty
    reused = written & freed
    emit(
        "reuse",
        machine=guest,
        mib=mib,
        sha256=digest,
        addresses=sorted(reused),
        reused=len(reused),
        new_segments=len(written),
    )
    if not reused:
        raise RuntimeError("no newly written segment reused an old address")
    return guest, digest


def check_reuse(guest, digest):
    run("vx", "machine", "start", guest, "--wait")
    actual = inside(guest, READ)
    if actual != digest:
        raise RuntimeError("reuse readback failed")
    emit("readback", sha256=actual)
    tidy(guest)


def exercise(args):
    emit("begin", version=vx("cluster", "version"), cycles=args.cycles, used=pool())
    boot = disk("copy", args.helper, "--name", "ledger-boot")
    data = disk("create", "256M", "--name", "ledger-data")
    name = "repack-races" if args.races else "repack-ledger"
    owner = vx(
        "machine",
        "create",
        boot,
        "--name",
        name,
        "--memory",
        "384M",
        "--block",
        "data=" + data + ":/data",
        "--wait",
        "--command",
        "python3",
        "--",
        "-I",
        "-S",
        "-c",
        (HERE / "ledger.py").read_text(),
    )["id"]
    rng = random.Random(2026)
    rows = [[1, rng.randrange(1, 10000)]]
    marker = ledger(owner, rows, 65, write=True)
    early = capture(owner, "early")
    base = disks(early)["data"]
    emit("early", owner=owner, point=early, base=base, disk=data)
    origin = chain(data, False)
    for _ in range(3):
        run("vx", "point", "remove", capture(owner, "idle"))
    emit("idle-control", initial=len(origin), after=len(chain(data, False)))
    sibling = fork(early, "sibling")
    sibling_rows = rows + [[1000000, 150]]
    ledger(sibling, sibling_rows, 83, marker, True)
    run("vx", "machine", "hibernate", sibling, "--wait")
    for index in range(1, args.cycles + 1):
        rows.append([index + 1, rng.randrange(1, 10000)])
        ledger(owner, rows, 0 if index == args.cycles else index % 250 + 1, marker, True)
        transient = capture(owner, "rotating")
        run("vx", "point", "remove", transient)
        emit("delete", cycle=index, point=transient, used=pool())
    start = time.monotonic()
    run("vx", "machine", "hibernate", owner, "--wait")
    shared = places("base", base)
    before = places("before", data)
    if args.races:
        environment = dict(
            os.environ,
            REPACK_MACHINE=owner,
            REPACK_DISK=data,
            REPACK_HELPER=args.helper,
            REPACK_BASE=base,
        )
        emit(
            "races",
            output=run(
                args.races,
                "--ignored",
                "--exact",
                "operator::repack::live::races",
                "--nocapture",
                env=environment,
                timeout=900,
            ),
        )
        ledger(owner, rows, 0, marker)
        tidy(sibling)
        tidy(owner)
        run("vx", "point", "remove", early)
        return
    initial = pool()
    repack(owner, data, base, args.helper)
    after = places("after", data)
    final = pool()
    if not shared <= before & after or not before - shared:
        raise RuntimeError("could not establish retained base")
    gain = (len(before) - len(after)) / len(before - shared)
    if initial - final != (len(before) - len(after)) * 2**26:
        raise RuntimeError("whole-pool delta differs from disk on this node")
    run("vx", "machine", "wake", owner, "--wait")
    ledger(owner, rows, 0, marker)
    emit(
        "result",
        before=len(before),
        after=len(after),
        base=len(shared),
        reclaimed_bytes=initial - final,
        fraction=gain,
        outage=round(time.monotonic() - start, 3),
    )
    rows.append([len(rows) + 1, 2027])
    ledger(owner, rows, 77, marker, True)
    late = capture(owner, "after-repack")
    run("vx", "machine", "hibernate", owner, "--wait")
    second, digest = reuse(args.helper, args.reuse_mib, before - after)
    if args.restart:
        restart()
    for guest, expected, pattern in [(owner, rows, 77), (sibling, sibling_rows, 83)]:
        run("vx", "machine", "wake", guest, "--wait")
        ledger(guest, expected, pattern, marker)
    for point, expected, pattern in [(early, rows[:1], 65), (late, rows, 77)]:
        guest = fork(point, "restored")
        ledger(guest, expected, pattern, marker)
        tidy(guest)
    check_reuse(second, digest)
    tidy(owner)
    tidy(sibling)
    for point in (late, early):
        run("vx", "point", "remove", point)
    emit("complete", used=pool())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description="Test generated Repack guests on a dedicated single-node file pool"
    )
    parser.add_argument("--helper", required=True, help="trusted Python 3.13 OCI template disk ID")
    parser.add_argument("--cycles", type=int, default=64)
    parser.add_argument("--reuse-mib", type=int, default=8192)
    parser.add_argument(
        "--restart",
        action="store_true",
        help="restart the four local Virtax services before checking restores",
    )
    parser.add_argument(
        "--races", help="path to the control unit test binary to run the race cases instead"
    )
    options = parser.parse_args()
    if options.cycles < 3 or options.reuse_mib < 1:
        parser.error("need at least three cycles and a positive reuse size")
    exercise(options)
