#!/usr/bin/env python3
"""Runs a command and says what it cost: ci-measured.py COMMAND [ARGUMENT...]

One line on stdout after the command, whether it passed or not, and the command's own exit status:
the largest program's memory, the most the whole job has held so far, and what the job read and
wrote while the command ran. A number this machine does not give is `unknown`, never zero.
"""
import os
import resource
import subprocess
import sys

MIB = 1 << 20


def cgroup():
    """This job's cgroup v2 folder: the root inside a container, else the one the kernel names."""
    if os.path.exists("/sys/fs/cgroup/memory.peak"):
        return "/sys/fs/cgroup"
    try:
        with open("/proc/self/cgroup") as file:
            for line in file:
                if line.startswith("0::"):
                    return "/sys/fs/cgroup" + line[3:].strip()
    except OSError:
        pass
    return None


def peak(folder):
    try:
        with open(f"{folder}/memory.peak") as file:
            return int(file.read())
    except (OSError, ValueError):
        return None


def disk(folder, root="/sys/dev/block"):
    """Bytes read and written on real disks. A partition or a mapped disk repeats its disk's bytes."""
    try:
        with open(f"{folder}/io.stat") as file:
            lines = file.read().split("\n")
    except OSError:
        return None
    read = written = 0
    for line in lines:
        fields = line.split()
        if len(fields) < 2 or not os.path.exists(f"{root}/{fields[0]}/device"):
            continue
        values = dict(field.split("=", 1) for field in fields[1:] if "=" in field)
        read += int(values.get("rbytes", 0))
        written += int(values.get("wbytes", 0))
    return read, written


def mib(value):
    return "unknown" if value is None else f"{value / MIB:.0f} MiB"


def main(command):
    folder = cgroup()
    before = disk(folder)
    status = subprocess.run(command, check=False).returncode
    after = disk(folder)
    both = before is not None and after is not None
    # Linux counts ru_maxrss in KiB. It is the largest one program, of those that have ended.
    largest = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss * 1024
    print(
        f"measured: largest program {mib(largest)}, job peak {mib(peak(folder))} (with the file cache), "
        f"read {mib(after[0] - before[0] if both else None)}, "
        f"written {mib(after[1] - before[1] if both else None)} on all disks",
        flush=True,
    )
    return status if status >= 0 else 128 - status


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1:]))
