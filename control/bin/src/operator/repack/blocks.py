import hashlib
import mmap
import os
from pathlib import Path
import stat
import sys

mode, size = sys.argv[1], int(sys.argv[2])
block = 4096
chunk = 1024 * 1024


def device(serial, flags):
    matches = [p for p in Path('/sys/block').glob('vd*')
               if (p / 'serial').read_text().strip() == serial]
    if len(matches) != 1:
        raise RuntimeError(f'expected one {serial} disk')
    disk, = matches
    if list(disk.glob('*/partition')) or list((disk / 'holders').iterdir()):
        raise RuntimeError(f'{serial} has partitions or holders')
    number = (disk / 'dev').read_text().strip()
    if any(line.split()[2] == number for line in Path('/proc/self/mountinfo').read_text().splitlines()):
        raise RuntimeError(f'{serial} is mounted')
    fd = os.open('/dev/' + disk.name, flags | os.O_EXCL | os.O_NOFOLLOW)
    st = os.fstat(fd)
    if not stat.S_ISBLK(st.st_mode) or f'{os.major(st.st_rdev)}:{os.minor(st.st_rdev)}' != number:
        raise RuntimeError(f'wrong device for {serial}')
    if os.lseek(fd, 0, os.SEEK_END) != size:
        raise RuntimeError(f'wrong size for {serial}')
    return fd


def copy(source, stage):
    written = zeros = 0
    with mmap.mmap(-1, chunk) as new, mmap.mmap(-1, chunk) as old:
        for start in range(0, size, chunk):
            n = min(chunk, size - start)
            for fd, buf in ((source, new), (stage, old)):
                if os.preadv(fd, [memoryview(buf)[:n]], start) != n:
                    raise RuntimeError(f'short read at {start}')
            if new[:n] == old[:n]:
                continue
            for pos in range(0, n, block):
                data = new[pos:pos + block]
                if data == old[pos:pos + block]:
                    continue
                if os.pwrite(stage, memoryview(new)[pos:pos + block], start + pos) != block:
                    raise RuntimeError(f'short write at {start + pos}')
                written += block
                if not any(data):
                    zeros += block
    os.fsync(stage)
    return f'wrote {written} bytes, including {zeros} explicit zero bytes'


def compare(source, stage):
    digest = hashlib.sha256()
    for start in range(0, size, chunk):
        n = min(chunk, size - start)
        expected = os.pread(source, n, start)
        actual = os.pread(stage, n, start)
        if len(expected) != n or expected != actual:
            raise RuntimeError(f'reopened disks differ in range [{start}, {start + n})')
        digest.update(actual)
    return f'SHA-256 {digest.hexdigest()}'


if mode not in ('copy', 'verify') or size <= 0 or size % block:
    raise ValueError('expected copy or verify and a positive, 4 KiB aligned size')
direct = os.O_DIRECT if mode == 'copy' else 0
source = device('source', os.O_RDONLY | direct)
stage = device('stage', os.O_RDWR | direct if mode == 'copy' else os.O_RDONLY)
result = (copy if mode == 'copy' else compare)(source, stage)
os.close(stage)
os.close(source)
print(mode, size, result)
