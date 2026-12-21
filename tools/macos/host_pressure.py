"""Optional one-second macOS host samples, independent of the game thread."""
from contextlib import contextmanager
import ctypes as C
import datetime as dt
import json
import os
import subprocess
import sys
import threading


class VM(C.Structure):
    # Public vm_statistics64 layout through HOST_VM_INFO64_REV1. Provide
    # room for later revisions and request words, not bytes.
    _fields_ = [
        ("counts", C.c_uint32 * 4), ("events", C.c_uint64 * 9),
        ("extra", C.c_uint32 * 2), ("decompressions", C.c_uint64),
        ("compressions", C.c_uint64), ("swapins", C.c_uint64),
        ("swapouts", C.c_uint64), ("compressor", C.c_uint32),
        ("tail", C.c_uint32 * 96),
    ]


class Host:
    def __init__(self):
        self.lib = C.CDLL("/usr/lib/libSystem.B.dylib")
        self.port = self.lib.mach_host_self()
        self.page = os.sysconf("SC_PAGE_SIZE")
        self.token = C.c_int()
        self.thermal = self.lib.notify_register_check(
            b"com.apple.system.thermalpressurelevel", C.byref(self.token)) == 0

    def close(self):
        if self.thermal:
            self.lib.notify_cancel(self.token)
        task = C.c_uint.in_dll(self.lib, "mach_task_self_")
        self.lib.mach_port_deallocate(task, self.port)

    def sample(self):
        # Missing readings stay null. These counters include all processes.
        level, pressure = C.c_uint64(), C.c_int()
        size = C.c_size_t(C.sizeof(pressure))
        heat = None
        if self.thermal and self.lib.notify_get_state(self.token, C.byref(level)) == 0:
            heat = level.value
        status = self.lib.sysctlbyname(b"kern.memorystatus_vm_pressure_level",
                                       C.byref(pressure), C.byref(size), None, 0)
        vm = VM()
        count = C.c_uint32(C.sizeof(vm) // 4)
        ok = self.lib.host_statistics64(self.port, 4, C.byref(vm), C.byref(count)) == 0
        ok = ok and count.value * 4 >= VM.compressor.offset + 4
        return dict(utc=dt.datetime.now(dt.timezone.utc).isoformat(), heat=heat,
                    pressure=pressure.value if status == 0 else None,
                    swap_in=vm.swapins * self.page if ok else None,
                    swap_out=vm.swapouts * self.page if ok else None,
                    compressed=vm.compressor * self.page if ok else None)


# Observe compiler and graphics contention without keeping unrelated process
# names or arguments. The game thread never polls or waits on this sampler.
def competing():
    try:
        snapshot = subprocess.check_output(["/bin/ps", "-Aco", "comm="], timeout=0.4,
                                           stderr=subprocess.DEVNULL).decode(errors="replace")
    except (OSError, subprocess.SubprocessError):
        return None
    names = {name.strip().lower() for name in snapshot.splitlines()}
    return sorted(name for name in names if name in {
        "rustc", "cargo", "clang", "clang++", "swiftc", "swift-frontend", "dotnet",
        "testhost", "pengvin", "pengvin.exe", "winmac", "winmac.exe",
    })


def collect(path, stop, benchmark=False):
    try:
        with path.open("x") as out:
            host = Host()
            try:
                while True:
                    sample = host.sample()
                    if benchmark:
                        sample["competing"] = competing()
                    print(json.dumps(sample), file=out, flush=True)
                    if stop.wait(.5 if benchmark else 1):
                        break
            finally:
                host.close()
    except (AttributeError, OSError, ValueError) as exc:
        print(f"Host measurements unavailable ({exc})", file=sys.stderr)


@contextmanager
def monitor(log, enabled, benchmark=False):
    if not enabled:
        yield
        return
    path = log.with_suffix(".host.jsonl")
    stop = threading.Event()
    sampler = threading.Thread(target=collect, args=(path, stop, benchmark), daemon=True)
    sampler.start()
    try:
        yield
    finally:
        stop.set()
        sampler.join(timeout=2)


def correlate(path, report, *, benchmark=False):
    """Join hitches to bracketing host samples. Never bridge a sampling gap."""
    start = dt.datetime.fromisoformat(report["start"])
    end = dt.datetime.fromisoformat(report["end"])
    hitches = [(dt.datetime.fromisoformat(h["when"]), h) for h in report["worst_logged"]]
    previous = None
    peak = {}
    count = 0
    checked = 0
    processes = set()
    with path.open() as stream:
        for line in stream:
            if not line.endswith("\n"):  # An in-flight append may be incomplete.
                break
            row = json.loads(line)
            when = dt.datetime.fromisoformat(row["utc"])
            if when > end + dt.timedelta(seconds=2):
                break
            if start <= when <= end and (not benchmark or when < end):
                count += 1
                if benchmark and isinstance(row.get("competing"), list):
                    processes.update(row["competing"])
                    checked += 1
                for key in ("heat", "pressure", "compressed"):
                    if row[key] is not None:
                        peak[key] = max(peak.get(key, 0), row[key])
            if previous:
                before, old = previous
                seconds = (when - before).total_seconds()
                if 0 < seconds <= 2:
                    for stamp, hitch in hitches:
                        if before < stamp <= when:
                            info = dict(heat=row["heat"], pressure=row["pressure"],
                                        interval_s=round(seconds, 3))
                            for key in ("swap_in", "swap_out"):
                                a, b = old[key], row[key]
                                valid = a is not None and b is not None and a <= b
                                info[key + "_mib"] = round((b - a) / 2**20, 2) if valid else None
                            hitch["host"] = info
            previous = when, row
    report["host"] = dict(samples=count, peaks=peak)
    if benchmark:
        report["host"].update(process_samples=checked, competing=sorted(processes))
