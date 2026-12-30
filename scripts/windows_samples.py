"""Count sampled CPU time for the two PeerDrop processes in a private Windows trace.

Run in the offline test VM. Read the trace there, never on a shared host.
See docs/benchmarks/processor.md for the capture and required image/PDB pairs.
"""

import argparse
import collections
import json
from pathlib import Path
import re
import subprocess

import profile_transfer as profile


APP = "peerdrop.exe"
PEER = re.compile(rb"peerdrop\.exe\s+\((\d+)\)", re.I)
UNMAPPED = ("unknown", 0)
KERNEL = ("kernel_unknown", 0)
LIMIT = 0xFFFF800000000000


def read_stacks(lines, pids, images):
    # Xperf emits one sample (leaf first) followed immediately by stack rows.
    starts, symbols, stacks = {}, {}, collections.defaultdict(collections.Counter)
    missing = collections.Counter()
    starts_by_pid = collections.Counter()
    pid = None
    stamp = thread = b""
    pc = weight = 0
    stack = []
    wanted = {(i["pdb"].lower(), i["guid"].lower(), i["age"]): name for name, i in images.items()}

    def finish():
        if pid is not None:
            if not stack:
                missing["no_stack"] += weight
                stack.append(pc)
            elif stack[0] != pc:
                missing["pc_not_first"] += weight
                stack.insert(0, pc)
            stacks[pid][tuple(stack)] += weight

    for row in lines:
        if not row.startswith(b" "):
            continue
        data = row.lstrip()
        if data.startswith((b"P-Start,", b"P-DCStart,")):
            who = PEER.fullmatch(data.split(b",", 3)[2].strip())
            if who and int(who[1]) in pids:
                starts_by_pid[int(who[1])] += 1
            continue
        if data.startswith(b"Stack,"):
            if pid is None:
                continue
            cols = data.split(b",", 5)
            if len(cols) != 6 or cols[1].strip() != stamp or cols[2].strip() != thread:
                missing["unmatched_stack_frames"] += 1
                continue
            stack.append(int(cols[4], 16))
            continue
        if data.startswith(b"SampledProfile,"):
            finish()
            pid = None
            cols = data.split(b",", 9)
            who = PEER.fullmatch(cols[2].strip())
            if who is None or int(who[1]) not in pids:
                continue
            pid = int(who[1])
            stamp, thread = cols[1].strip(), cols[3].strip()
            pc, weight = int(cols[4], 16), int(cols[8])
            if weight != 1:
                raise ValueError("unexpected sampling interval")
            stack = []
        elif data.startswith((b"DbgId/RSDS,", b"I-Start,", b"I-DCStart,")):
            cols = data.split(b",", 7)
            who = PEER.fullmatch(cols[2].strip())
            if who and int(who[1]) in pids:
                owner = int(who[1])
            elif b"System " in cols[2] or b"Idle " in cols[2] or b"(0)" in cols[2]:
                owner = 0
            else:
                continue
            base = int(cols[3], 16)
            if data.startswith(b"Dbg"):
                pdb = re.split(rb"[\\/]", cols[6].strip().strip(b'"'))[-1].decode("ascii", "replace").lower()
                guid = cols[4].strip().strip(b"{}").decode("ascii").lower()
                age = cols[5].strip().lower()
                key = (pdb, guid, int(age, 16 if age.startswith(b"0x") else 10))
                if key in wanted:
                    symbols[owner, base] = wanted[key]
            else:
                end = int(cols[4], 16)
                if end > base:
                    starts[owner, base] = end
    finish()
    if any(starts_by_pid[pid] != 1 for pid in pids):
        raise ValueError("fixture process identity")
    if set(stacks) != set(pids):
        raise ValueError("missing fixture samples")
    unmatched = images.keys() - {symbols[key] for key in starts if key in symbols}
    if unmatched:
        missing["unmatched_images"] = len(unmatched)
    relative = {}
    offsets = collections.defaultdict(set)
    for proc, counter in stacks.items():
        spans = sorted(
            (base, end, symbols[owner, base])
            for (owner, base), end in starts.items()
            if owner in (0, proc) and (owner, base) in symbols
        )
        if not any(name == APP for _, _, name in spans):
            raise ValueError("unverified application")
        # Resolve each unique instruction address exactly once.
        slots = {}
        for frames in counter:
            for address in frames:
                if address not in slots:
                    for base, end, image in spans:
                        if base <= address < end:
                            slots[address] = image, address - base
                            offsets[image].add(address - base)
                            break
                    else:
                        slots[address] = KERNEL if address >= LIMIT else UNMAPPED
        relative[proc] = collections.Counter()
        for frames, count in counter.items():
            relative[proc][tuple(slots[address] for address in frames)] += count
    return relative, offsets, missing


def resolve(offsets, symbols):
    result = {UNMAPPED: "??", KERNEL: "??"}
    for image, positions in sorted(offsets.items()):
        path = symbols / image
        keys = sorted(positions)
        cmd = [
            "llvm-symbolizer",
            "--no-inlines",
            "--no-debuginfod",
            "--relative-address",
            "--obj=" + str(path),
        ]
        data = subprocess.run(
            cmd,
            input="".join(f"0x{x:x}\n" for x in keys),
            capture_output=True,
            text=True,
            encoding="utf8",
            errors="replace",
            check=True,
            timeout=145,
        )
        lines = data.stdout.splitlines()
        if len(lines) != len(keys) * 3 or not all(line == "" for line in lines[2::3]):
            raise ValueError("symbolizer output")
        for rva, func in zip(keys, lines[0::3], strict=True):
            result[image, rva] = func
    if not any(k[0] == APP and v != "??" for k, v in result.items()):
        raise ValueError("unresolved application")
    return result


def label(stack):
    for image, raw in stack:
        name = raw.lower()
        if image in ("afd.sys", "tcpip.sys"):
            if "udp" in name:
                return "udp"
        if image in ("mswsock.dll", "ws2_32.dll") and re.search("send|recv|receive", name):
            return "udp"
        if image in ("ntfs.sys", "fltmgr.sys") and re.search("read|write|flush", name):
            return "file_io"
        if image in ("ntdll.dll", "kernelbase.dll", "kernel32.dll") or (
            image == "ntoskrnl.exe" and name.startswith(("nt", "zw"))
        ):
            if re.search(r"(nt|zw|io|^)(readfile|writefile|flushbuffersfile|flushfilebuffers)", name):
                return "file_io"
            if image != "ntoskrnl.exe" and re.search(r"heap|memcpy|memmove|memset|rtlcopy|rtlmove|rtlzero", name):
                return "copy_alloc"
            if re.search("iocp|completionport|queuedcompletion|removeiocompletion|setiocompletion", name):
                return "runtime"
            if re.search("queryperformancecounter|querysystemtime|getsystemtime", name):
                return "clock"
        if (
            image in ("ucrtbase.dll", "msvcrt.dll", "vcruntime140.dll", "vcruntime140_1.dll", "bcryptprimitives.dll")
            and name != "??"
        ):
            group = profile.cost([name])
            if group != "other":
                return group
        if image == APP and name != "??":
            return profile.cost([name])
    return "unattributed"


def is_kernel(module):
    return module in ("kernel_unknown", "ntoskrnl.exe", "hal.dll") or module.endswith(".sys")


def image_id(image):
    """Match the PE debug directory to a local PDB before resolving a single address."""

    def output(*cmd):
        return subprocess.check_output(cmd, text=True, timeout=30, stderr=subprocess.DEVNULL)

    data = output("llvm-readobj", "--coff-debug-directory", image)
    guid = re.search(r"PDBGUID: \{([0-9a-f-]{36})\}", data, re.I)
    file = re.search(r"PDBFileName: (.+)", data)
    age = re.search(r"PDBAge: (\d+)", data)
    if not guid or not file or not age:
        raise ValueError("missing image debug information")
    # Ignore the build machine's directory, even if that path exists.
    leaf = re.split(r"[\\/]", file[1].strip())[-1]
    if not re.fullmatch(r"[\w.-]+\.pdb", leaf, re.I):
        raise ValueError("unknown symbol file name")
    pdb = image.with_name(leaf)
    summary = output("llvm-pdbutil", "dump", "-summary", pdb)
    build_age = int(age[1])
    saved = re.search(r"Age: (\d+)", summary)
    # Updating a PDB can raise its header age. The debug stream records the image's age.
    dbi = output("llvm-pdbutil", "bytes", "--stream-data=3:8@4", pdb)
    expected = build_age.to_bytes(4, "little").hex()
    if (
        f"guid: {{{guid[1]}}}".lower() not in summary.lower()
        or not saved
        or int(saved[1]) < build_age
        or not re.search(r": " + expected + r"\s", dbi, re.I)
    ):
        raise ValueError("image and PDB do not match")
    return dict(pdb=leaf, guid=guid[1], age=build_age)


def calculate(stacks, names, labels):
    totals = {}
    for pid, samples in stacks.items():
        row, role = labels[pid]
        groups, kernel = collections.Counter(), collections.Counter()
        for frames, count in samples.items():
            stack = [(image, names[image, offset]) for image, offset in frames]
            group = label(stack)
            groups[group] += count
            if is_kernel(stack[0][0]):
                kernel[group] += count
        cpu = row["cpu_ms"][role]
        if samples.total() != groups.total() or not samples.total():
            raise ValueError("sample accounting")
        if not 0.90 * sum(cpu.values()) <= samples.total() <= 1.10 * sum(cpu.values()):
            raise ValueError("expected approximately one CPU sample per millisecond")
        totals.setdefault(row["workload"], {})[role] = dict(
            samples=samples.total(),
            cpu_ms=cpu,
            elapsed_ms=row["elapsed_ms"],
            files=row["files"],
            groups=groups,
            kernel_by_group=kernel,
        )
    return totals


def process_map(profiles):
    labels = {}
    for path in profiles.glob("*/processes.json"):
        run = json.loads(path.read_bytes())
        if run["workload"] not in ("smoke", "large", "folder") or run["workload"] != path.parent.name:
            raise ValueError("unknown workload")
        if set(run["pids"]) != {"sender", "receiver"}:
            raise ValueError("expected one sender and one receiver")
        for role, pid in run["pids"].items():
            if pid in labels or type(pid) is not int or pid <= 0:
                raise ValueError("ambiguous process identity")
            labels[pid] = run, role
    if not labels:
        raise ValueError("no Windows profiles")
    return labels


def read_images(symbols):
    return {p.name.lower(): image_id(p) for p in symbols.iterdir() if p.suffix.lower() in (".exe", ".dll", ".sys")}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profiles", type=Path, required=True)
    parser.add_argument("--trace", type=Path, required=True)
    parser.add_argument("--symbols", type=Path, required=True)
    args = parser.parse_args()
    labels = process_map(args.profiles)
    symbols = args.symbols.resolve(strict=True)
    images = read_images(symbols)
    trace = args.trace.resolve(strict=True)
    command = ["xperf", "-i", str(trace), "-a"]
    stats = subprocess.check_output([*command, "tracestats"], timeout=120)
    if re.findall(rb"Total # Lost (?:Events|Buffers)\s*:\s*(\d+)", stats) != [b"0", b"0"]:
        raise ValueError("missing trace statistics or lost events")
    with subprocess.Popen([*command, "dumper", "-stacktimeshifting"], stdout=subprocess.PIPE) as proc:
        assert proc.stdout is not None
        try:
            stacks, offsets, missing = read_stacks(proc.stdout, labels, images)
            if proc.wait(timeout=30):
                raise ValueError("trace decoding failed")
        finally:
            if proc.poll() is None:
                proc.kill()
    names = resolve(offsets, symbols)
    results = calculate(stacks, names, labels)
    print(
        json.dumps(
            dict(lost_events=0, lost_buffers=0, missing=missing, matched_images=len(offsets), results=results), indent=2
        )
    )


if __name__ == "__main__":
    main()
