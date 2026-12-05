#!/usr/bin/env python3
"""Samples the CPU time, wakeups and network traffic of the test instance's Syncative process (HOME=/tmp/syncative-test/home) every 0.1 s, writes one CSV row per sample and prints a summary per thread on Ctrl-C or after --duration.

- CPU: the scheduler's run time of each thread in nanoseconds (/proc/<pid>/task/<tid>/schedstat), so short bursts show even at this rate.
- Wakeups: context switches per thread (voluntary: the thread waited and woke again; involuntary: the scheduler preempted it).
- Network: received and sent bytes of all interfaces but loopback in the process's network namespace (/proc/<pid>/net/dev). Only with SYNCATIVE_TEST_NETNS=1 scripts/test-instance.sh does that namespace hold Syncative alone; otherwise the numbers are the whole machine's and the script says so.
- Stopped: 1 while scripts/test-sleep.sh holds the process frozen.

Usage: scripts/test-monitor.py [--interval 0.1] [--duration SECONDS] [--csv FILE]
"""

import argparse
import csv
import os
import signal
import sys
import time
from dataclasses import dataclass, field

TEST_DIR = os.environ.get("SYNCATIVE_TEST_DIR", "/tmp/syncative-test")


@dataclass
class ThreadSample:
    name: str
    cpu_ns: int
    switches: int


@dataclass
class Sample:
    at: float
    stopped: bool
    threads: dict[int, ThreadSample]
    rx_bytes: int
    tx_bytes: int


@dataclass
class ThreadTotal:
    name: str
    cpu_ns: int = 0
    switches: int = 0


@dataclass
class Totals:
    cpu_ns: int = 0
    switches: int = 0
    rx_bytes: int = 0
    tx_bytes: int = 0
    threads: dict[int, ThreadTotal] = field(default_factory=dict)


def test_instance_pid() -> int | None:
    """The Syncative process whose HOME is the test home; never the real instance."""
    home = f"HOME={TEST_DIR}/home".encode()
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        try:
            with open(f"/proc/{entry}/comm") as f:
                if f.read().strip() != "syncative":
                    continue
            with open(f"/proc/{entry}/environ", "rb") as f:
                if home in f.read().split(b"\0"):
                    return int(entry)
        except OSError:
            continue
    return None


def read_text(path: str) -> str:
    with open(path) as f:
        return f.read()


def thread_sample(pid: int, tid: int) -> ThreadSample | None:
    base = f"/proc/{pid}/task/{tid}"
    try:
        name = read_text(f"{base}/comm").strip()
        cpu_ns = int(read_text(f"{base}/schedstat").split()[0])
        switches = 0
        for line in read_text(f"{base}/status").splitlines():
            if line.startswith(("voluntary_ctxt_switches", "nonvoluntary_ctxt_switches")):
                switches += int(line.split()[1])
    except (OSError, ValueError, IndexError):
        return None
    return ThreadSample(name, cpu_ns, switches)


def network_bytes(pid: int) -> tuple[int, int]:
    """Received and sent bytes of all interfaces but loopback in the process's network namespace."""
    rx = tx = 0
    for line in read_text(f"/proc/{pid}/net/dev").splitlines()[2:]:
        interface, counters = line.split(":", 1)
        if interface.strip() == "lo":
            continue
        values = counters.split()
        rx += int(values[0])
        tx += int(values[8])
    return rx, tx


def sample(pid: int) -> Sample:
    state = read_text(f"/proc/{pid}/stat").rsplit(")", 1)[1].split()[0]
    threads = {}
    for entry in os.listdir(f"/proc/{pid}/task"):
        thread = thread_sample(pid, int(entry))
        if thread:
            threads[int(entry)] = thread
    rx, tx = network_bytes(pid)
    return Sample(time.monotonic(), state == "T", threads, rx, tx)


def own_network_namespace(pid: int) -> bool:
    return os.readlink(f"/proc/{pid}/ns/net") != os.readlink("/proc/self/ns/net")


def print_summary(totals: Totals, seconds: float) -> None:
    print(f"\n{seconds:.1f} s: CPU {totals.cpu_ns / 1e9:.3f} s ({100 * totals.cpu_ns / 1e9 / max(seconds, 1e-9):.2f} %), {totals.switches} wakeups ({totals.switches / max(seconds, 1e-9):.1f}/s), received {totals.rx_bytes} B, sent {totals.tx_bytes} B", file=sys.stderr)
    busy = sorted(totals.threads.items(), key=lambda item: item[1].cpu_ns, reverse=True)
    print(f"{'thread':<24} {'tid':>8} {'CPU ms':>10} {'wakeups':>8}", file=sys.stderr)
    for tid, thread in busy:
        if thread.cpu_ns or thread.switches:
            print(f"{thread.name:<24} {tid:>8} {thread.cpu_ns / 1e6:>10.1f} {thread.switches:>8}", file=sys.stderr)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--interval", type=float, default=0.1, help="seconds between samples")
    parser.add_argument("--duration", type=float, help="stop after this many seconds")
    parser.add_argument("--csv", help="write the samples here instead of to stdout")
    args = parser.parse_args()

    pid = test_instance_pid()
    if pid is None:
        sys.exit("no test instance running")
    if not own_network_namespace(pid):
        print("the test instance shares the machine's network: the traffic columns count every process (start it with SYNCATIVE_TEST_NETNS=1)", file=sys.stderr)

    out = open(args.csv, "w", newline="") if args.csv else sys.stdout
    writer = csv.writer(out)
    writer.writerow(["seconds", "stopped", "cpu_ms", "cpu_percent", "wakeups", "rx_bytes", "tx_bytes", "busiest_thread"])
    stop = False

    def request_stop(*_):
        nonlocal stop
        stop = True

    signal.signal(signal.SIGINT, request_stop)
    signal.signal(signal.SIGTERM, request_stop)

    totals = Totals()
    first = previous = sample(pid)
    while not stop:
        time.sleep(args.interval)
        try:
            current = sample(pid)
        except OSError:
            print("the test instance exited", file=sys.stderr)
            break
        span = current.at - previous.at
        cpu_ns = switches = 0
        busiest, busiest_ns = "", 0
        for tid, thread in current.threads.items():
            before = previous.threads.get(tid)
            thread_cpu = thread.cpu_ns - (before.cpu_ns if before else 0)
            thread_switches = thread.switches - (before.switches if before else 0)
            cpu_ns += thread_cpu
            switches += thread_switches
            total = totals.threads.setdefault(tid, ThreadTotal(thread.name))
            total.name = thread.name
            total.cpu_ns += thread_cpu
            total.switches += thread_switches
            if thread_cpu > busiest_ns:
                busiest, busiest_ns = thread.name, thread_cpu
        rx = current.rx_bytes - previous.rx_bytes
        tx = current.tx_bytes - previous.tx_bytes
        totals.cpu_ns += cpu_ns
        totals.switches += switches
        totals.rx_bytes += rx
        totals.tx_bytes += tx
        writer.writerow([f"{current.at - first.at:.3f}", int(current.stopped), f"{cpu_ns / 1e6:.2f}", f"{100 * cpu_ns / 1e9 / span:.1f}", switches, rx, tx, busiest])
        out.flush()
        previous = current
        if args.duration and current.at - first.at >= args.duration:
            break

    print_summary(totals, previous.at - first.at)


if __name__ == "__main__":
    main()
