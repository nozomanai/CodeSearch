"""End-to-end stdio measurements on the original UE+Lyra sample.
The historical manifest is used ONLY to reproduce the 300 terms. The
server discovers its own files and never receives the old index path.
Usage: python -B research/mcp_bench.py [--shared] [--exe ... --game ... --engine ...]
"""
import argparse
import contextlib
import json
import math
import os
import subprocess
import sys
import time
from pathlib import Path

from sqlite_probe import samples

ROOT = Path(__file__).resolve().parent.parent


def clean_args():
    p = argparse.ArgumentParser()
    p.add_argument("--exe", type=Path, default=ROOT / "target/release/codesearch.exe")
    p.add_argument("--engine", type=Path, default=Path("D:/PROJECT/ue_index"))
    p.add_argument("--game", type=Path, default=Path("D:/PROJECT/UE/LyraStarterGame"))
    p.add_argument("--shared", action="store_true", help="Measure the Windows host and stdio bridge")
    return p.parse_args()


def memory(pid):
    if sys.platform != "win32":
        return None
    ps = f"Get-Process -Id {pid} | Select-Object WorkingSet64,PeakWorkingSet64,PrivateMemorySize64 | ConvertTo-Json"
    return json.loads(subprocess.check_output(["powershell.exe", "-NoProfile", "-Command", ps]))


def summarize(rows):
    vals = sorted(ms for ms, size in rows)
    percentile = lambda p: round(vals[math.ceil(len(vals)*p)-1], 4)
    return dict(count=len(vals), totalMs=round(sum(vals), 4), p50Ms=percentile(.5),
                p95Ms=percentile(.95), maxMs=percentile(1),
                maxBytes=max(size for ms, size in rows))


def wait_ready(proc, report, started):
    for log in proc.stderr:
        if log.startswith(b"codesearch: ready in "):
            report["readyMs"] = round(1000*(time.perf_counter()-started), 3)
            report["index"] = json.loads(log[log.index(b"{"):])
            report["memoryBytes"] = memory(proc.pid)
            return
    raise RuntimeError(f"index owner exited before ready (status {proc.poll()})")


@contextlib.contextmanager
def command(args, report):
    roots = ["--project-root", args.game, "--engine-root", args.engine]
    if not args.shared:
        report["mode"] = "direct"
        yield [args.exe, *roots]
        return
    if sys.platform != "win32":
        raise RuntimeError("--shared requires Windows")
    report["mode"] = "shared"
    name = f"bench-{os.getpid()}"
    started = time.perf_counter()
    owner = subprocess.Popen([args.exe, "host", name, *roots], stdin=subprocess.DEVNULL,
                             stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    try:
        wait_ready(owner, report, started)
        yield [args.exe, "connect", name]
    finally:
        if owner.poll() is None:
            owner.terminate()
        owner.wait(timeout=10)


def run():
    args = clean_args()
    raw = subprocess.check_output([sys.executable, "-B", ROOT / "research/baseline.py",
                                   "list", "--root", args.engine, "--extra", args.game])
    terms = list(samples([Path(path) for path in raw.decode().splitlines()]))
    assert len(terms) == 300
    del raw
    report = {}
    with command(args, report) as cmd:
        measure(cmd, terms, report)
    print(json.dumps(report, indent=2))


def measure(cmd, terms, report):
    started = time.perf_counter()
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        request_id = 0

        def rpc(method, params, notify=False):
            nonlocal request_id
            body = dict(jsonrpc="2.0", method=method, params=params)
            if not notify:
                request_id += 1
                body["id"] = request_id
            data = json.dumps(body).encode()+b"\n"
            t = time.perf_counter()
            proc.stdin.write(data)
            proc.stdin.flush()
            if notify:
                return
            line = proc.stdout.readline()
            dt = 1000*(time.perf_counter()-t)
            assert line and line.endswith(b"\n")
            parsed = json.loads(line)
            assert parsed["id"] == request_id and "error" not in parsed
            return parsed["result"], dt, len(line)

        def search(q, **kwargs):
            params = dict(name="search_source", arguments=dict(query=q, **kwargs))
            result, elapsed, size = rpc("tools/call", params)
            assert size <= 4096
            page = json.loads(result["content"][0]["text"])
            if result["isError"]:
                raise RuntimeError(page["error"])
            assert sum(len(f["matches"]) for f in page["files"]) == page["returnedMatches"]
            return page, (elapsed, size)

        init = {"protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "stdio-latency", "version": "1"}}
        handshake, _, _ = rpc("initialize", init)
        report["handshakeMs"] = round((time.perf_counter()-started)*1000, 3)
        report["version"] = handshake["serverInfo"]["version"]
        rpc("notifications/initialized", {}, True)
        tools = rpc("tools/list", {})[0]["tools"]
        assert [t["name"] for t in tools] == ["search_source"]
        if report["mode"] == "direct":
            wait_ready(proc, report, started)
        else:
            report["bridgeMemoryBytes"] = memory(proc.pid)
        rows = {"all": [], "miss": [], "hit": [], "qualified": [], "partial": [], "guess": []}
        for kind, _, q in terms:
            page, timing = search(q)
            assert page["returnedMatches"] <= 10
            rows["all"].append(timing)
            rows[kind].append(timing)
            status = "hit" if page["returnedMatches"] else "miss"
            assert status == "hit" or kind == "guess"
            rows[status].append(timing)
        report["latency"] = {name: summarize(data) for name, data in rows.items() if data}
        report["fixed"] = {}
        for q in ["AActor::BeginPlay(", "ALyraCharacter::BeginPlay(", "Tick", "AActor::BeginPlayNow(",
                  "AActor::BeginPlay__NoSuchMethod9182(", "~@", "::"]:
            results = [search(q) for _ in range(9)]
            assert all(p == results[0][0] for p, _ in results)
            page = results[0][0]
            report["fixed"][q] = {**summarize([r for _, r in results]),
                                  "returned": page["returnedMatches"], "more": page["hasMore"]}
    finally:
        proc.stdin.close()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
            raise
        assert proc.returncode == 0


if __name__ == "__main__":
    run()
