"""Host process counters for the PTY benchmarks.

Linux uses /proc exactly as the existing benchmarks did (same fields, same
units). Darwin uses libproc via ctypes, because `ps` may be unavailable and
because it exposes the counters that /proc fakes: current resident size,
physical footprint, lifetime peak physical footprint and the real wakeup
counters. It also returns context switches separately, from
PROC_PIDTASKINFO.pti_csw, so a context switch is never reported as a wakeup.

Units: *_kib are KiB (matching the old JSON keys), cpu is seconds.
"""

import ctypes
import errno
import os
import sys
from pathlib import Path

TICK = os.sysconf("SC_CLK_TCK")

if sys.platform == "darwin":
    _libproc = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)

    # rusage_info time fields are Mach absolute-time ticks, not nanoseconds:
    # on Apple Silicon the timebase is 125/3 (41.67 ns/tick), on Intel 1/1.
    # Converting with nanoseconds directly under-reports CPU by ~41x here.
    class _MachTimebaseInfo(ctypes.Structure):
        _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]

    _libc = ctypes.CDLL(None, use_errno=True)
    _libc.mach_timebase_info.argtypes = [ctypes.POINTER(_MachTimebaseInfo)]
    _libc.mach_timebase_info.restype = ctypes.c_int
    _timebase = _MachTimebaseInfo()
    if _libc.mach_timebase_info(ctypes.byref(_timebase)) != 0 or not _timebase.denom:
        raise RuntimeError("mach_timebase_info failed")
    _NS_PER_TICK = _timebase.numer / _timebase.denom

    # struct rusage_info_v4, sys/resource.h. uuid[16] + 35 uint64_t.
    _RUSAGE_V4 = (
        "ri_user_time",
        "ri_system_time",
        "ri_pkg_idle_wkups",
        "ri_interrupt_wkups",
        "ri_pageins",
        "ri_wired_size",
        "ri_resident_size",
        "ri_phys_footprint",
        "ri_proc_start_abstime",
        "ri_proc_exit_abstime",
        "ri_child_user_time",
        "ri_child_system_time",
        "ri_child_pkg_idle_wkups",
        "ri_child_interrupt_wkups",
        "ri_child_pageins",
        "ri_child_elapsed_abstime",
        "ri_diskio_bytesread",
        "ri_diskio_byteswritten",
        "ri_cpu_time_qos_default",
        "ri_cpu_time_qos_maintenance",
        "ri_cpu_time_qos_background",
        "ri_cpu_time_qos_utility",
        "ri_cpu_time_qos_legacy",
        "ri_cpu_time_qos_user_initiated",
        "ri_cpu_time_qos_user_interactive",
        "ri_billed_system_time",
        "ri_serviced_system_time",
        "ri_logical_writes",
        "ri_lifetime_max_phys_footprint",
        "ri_instructions",
        "ri_cycles",
        "ri_billed_energy",
        "ri_serviced_energy",
        "ri_interval_max_phys_footprint",
        "ri_runnable_time",
    )
    assert len(_RUSAGE_V4) == 35

    class _RusageInfoV4(ctypes.Structure):
        _fields_ = [("ri_uuid", ctypes.c_uint8 * 16)] + [
            (name, ctypes.c_uint64) for name in _RUSAGE_V4
        ]

    # struct proc_taskinfo, sys/proc_info.h: six uint64_t then twelve int32_t.
    class _ProcTaskInfo(ctypes.Structure):
        _fields_ = [
            ("pti_virtual_size", ctypes.c_uint64),
            ("pti_resident_size", ctypes.c_uint64),
            ("pti_total_user", ctypes.c_uint64),
            ("pti_total_system", ctypes.c_uint64),
            ("pti_threads_user", ctypes.c_uint64),
            ("pti_threads_system", ctypes.c_uint64),
            ("pti_policy", ctypes.c_int32),
            ("pti_faults", ctypes.c_int32),
            ("pti_pageins", ctypes.c_int32),
            ("pti_cow_faults", ctypes.c_int32),
            ("pti_messages_sent", ctypes.c_int32),
            ("pti_messages_received", ctypes.c_int32),
            ("pti_syscalls_mach", ctypes.c_int32),
            ("pti_syscalls_unix", ctypes.c_int32),
            ("pti_csw", ctypes.c_int32),
            ("pti_threadnum", ctypes.c_int32),
            ("pti_numrunning", ctypes.c_int32),
            ("pti_priority", ctypes.c_int32),
        ]

    _libproc.proc_pid_rusage.argtypes = [ctypes.c_int, ctypes.c_int,
                                         ctypes.POINTER(_RusageInfoV4)]
    _libproc.proc_pid_rusage.restype = ctypes.c_int
    _libproc.proc_pidinfo.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_uint64,
                                      ctypes.c_void_p, ctypes.c_int]
    _libproc.proc_pidinfo.restype = ctypes.c_int
    _libproc.proc_name.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_uint32]
    _libproc.proc_name.restype = ctypes.c_int
    _libproc.proc_listallpids.argtypes = [ctypes.c_void_p, ctypes.c_int]
    _libproc.proc_listallpids.restype = ctypes.c_int

    RUSAGE_INFO_V4 = 4
    PROC_PIDTASKINFO = 4

    def _rusage(pid):
        info = _RusageInfoV4()
        if _libproc.proc_pid_rusage(int(pid), RUSAGE_INFO_V4, ctypes.byref(info)) != 0:
            code = ctypes.get_errno() or errno.ESRCH
            error = ProcessLookupError if code == errno.ESRCH else OSError
            raise error(code, os.strerror(code), pid)
        return info

    def _taskinfo(pid):
        info = _ProcTaskInfo()
        size = ctypes.sizeof(info)
        if _libproc.proc_pidinfo(int(pid), PROC_PIDTASKINFO, 0,
                                 ctypes.byref(info), size) != size:
            code = ctypes.get_errno() or errno.ESRCH
            error = ProcessLookupError if code == errno.ESRCH else OSError
            raise error(code, os.strerror(code), pid)
        return info

    def cpu_seconds(pid):
        info = _rusage(pid)
        return (info.ri_user_time + info.ri_system_time) * _NS_PER_TICK / 1e9

    def rss_kib(pid):
        return _rusage(pid).ri_resident_size // 1024

    def phys_footprint_kib(pid):
        return _rusage(pid).ri_phys_footprint // 1024

    def peak_phys_footprint_kib(pid):
        return _rusage(pid).ri_lifetime_max_phys_footprint // 1024

    def peak_rss_kib(pid):
        """Darwin has no lifetime peak RSS counter; return None rather than
        relabel physical footprint."""
        return None

    def context_switches(pid):
        return _taskinfo(pid).pti_csw

    def wakeup_counters(pid):
        """Package-idle and interrupt wakeups are distinct counters; return them
        separately and never present their sum as a single wakeup metric."""
        info = _rusage(pid)
        return info.ri_pkg_idle_wkups, info.ri_interrupt_wkups

    def memory_fields(pid):
        info = _rusage(pid)
        return {
            "rss_kib": info.ri_resident_size // 1024,
            "phys_footprint_kib": info.ri_phys_footprint // 1024,
            "peak_phys_footprint_kib": info.ri_lifetime_max_phys_footprint // 1024,
        }

    def all_pids():
        count = _libproc.proc_listallpids(None, 0)
        if count <= 0:
            return []
        buf = (ctypes.c_int * (count + 64))()
        used = _libproc.proc_listallpids(buf, ctypes.sizeof(buf))
        if used <= 0:
            return []
        return [pid for pid in buf[:used] if pid > 0]

    def process_name(pid):
        buf = ctypes.create_string_buffer(64)
        if _libproc.proc_name(int(pid), buf, len(buf)) <= 0:
            return None
        return buf.value.decode("utf-8", "replace")

else:
    def _status(pid):
        return Path(f"/proc/{int(pid)}/status").read_text()

    def _value(pid, key):
        for line in _status(pid).splitlines():
            if line.startswith(key):
                return int(line.split()[1])
        raise KeyError(key)

    def cpu_seconds(pid):
        fields = Path(f"/proc/{int(pid)}/stat").read_text().rsplit(")", 1)[1].split()
        return (int(fields[11]) + int(fields[12])) / TICK  # utime + stime

    def rss_kib(pid):
        return _value(pid, "VmRSS:")

    def peak_rss_kib(pid):
        return _value(pid, "VmHWM:")

    def phys_footprint_kib(pid):
        return None

    def peak_phys_footprint_kib(pid):
        return None

    def memory_fields(pid):
        return {"rss_kib": rss_kib(pid), "peak_rss_kib": peak_rss_kib(pid)}

    def context_switches(pid):
        total = 0
        for task in Path(f"/proc/{int(pid)}/task").iterdir():
            for line in (task / "status").read_text().splitlines():
                if line.startswith(("voluntary_ctxt_switches", "nonvoluntary_ctxt_switches")):
                    total += int(line.split()[1])
        return total

    def wakeup_counters(pid):
        return None

    def all_pids():
        return [int(name) for name in os.listdir("/proc") if name.isdigit()]

    def process_name(pid):
        try:
            return Path(f"/proc/{int(pid)}/comm").read_text().strip()
        except OSError:
            return None


def idle_fields(pid, seconds, switches0, wakeups0):
    """Idle counters with context switches, package-idle wakeups and interrupt
    wakeups reported separately. Their sum is not a defined wakeup count."""
    fields = {
        "context_switches_per_s": round((context_switches(pid) - switches0) / seconds, 2),
    }
    now = wakeup_counters(pid)
    if now is not None and wakeups0 is not None:
        fields["pkg_idle_wakeups_per_s"] = round((now[0] - wakeups0[0]) / seconds, 2)
        fields["interrupt_wakeups_per_s"] = round((now[1] - wakeups0[1]) / seconds, 2)
    return fields
