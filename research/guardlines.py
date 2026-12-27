"""Compare two CodeSearch builds on one UE checkout. See research/README.md.

Only the optional reference check uses Clang. The servers see the original
files, and no engine text or generated index is written to the report.
"""
import argparse
from collections import Counter
from contextlib import contextmanager
import json
from pathlib import Path
import re
import subprocess
import tempfile
import time

from mcp_bench import ROOT, summarize
from sqlite_probe import samples


@contextmanager
def server(exe, root):
    proc = subprocess.Popen([exe, "--no-watch", "--engine-root", root],
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    request_id = 0

    def call(args, name="search_source"):
        nonlocal request_id
        request_id += 1
        req = dict(jsonrpc="2.0", id=request_id, method="tools/call",
                   params=dict(name=name, arguments=args))
        data = json.dumps(req).encode() + b"\n"
        start = time.perf_counter()
        proc.stdin.write(data)
        proc.stdin.flush()
        wire = proc.stdout.readline()
        elapsed = (time.perf_counter() - start) * 1000
        assert wire.endswith(b"\n") and len(wire) <= 4096
        reply = json.loads(wire)
        assert reply["id"] == request_id
        result = reply["result"]
        page = json.loads(result["content"][0]["text"])
        assert not result["isError"], page.get("error")
        return page, (elapsed, len(wire))

    try:
        for msg in proc.stderr:
            if msg.startswith(b"codesearch: ready in "):
                yield call, json.loads(msg[msg.index(b"{"):])
                return
        raise RuntimeError("CodeSearch exited before indexing completed")
    finally:
        proc.stdin.close()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
            raise
        assert proc.returncode == 0


def search(call, **args):
    """Concatenate pages in hit order, independent of file grouping."""
    hits, timings = [], []
    while True:
        page, timing = call(args)
        if "file" in args:
            assert page["scopeStatus"] == "indexed", (args["file"], page["scopeStatus"])
        timings.append(timing)
        ordered = {}
        for f in page["files"]:
            rows = f.get("matches", []) or [h for b in f["blocks"] for h in b["hits"]]
            for h in rows:
                item = (f["path"], h["line"], h["column"], h.get("queryIds"), h.get("guardLines", []))
                ordered[h.get("order", len(ordered) + 1)] = item
        assert len(ordered) == page["returnedMatches"]
        hits.extend(ordered[i + 1] for i in range(len(ordered)))
        if not page["hasMore"]:
            return hits, timings
        assert ordered and args.get("cursor") != page["nextCursor"]
        args["cursor"] = page["nextCursor"]


def tracked(engine):
    paths = subprocess.check_output(["git", "-C", engine, "ls-files", "-z", "--",
                                     "Engine/Source", "Engine/Plugins"]).decode().split("\0")
    skip = set("content thirdparty binaries intermediate deriveddatacache saved node_modules "
               "target build out dist __pycache__".split())
    suffixes = set("cc cpp cppm cxx h hh hpp hxx inc inl ipp ixx tpp".split())
    return [f for f in paths if f.rpartition(".")[2].lower() in suffixes
            and not f.lower().endswith((".generated.h", "/generated.h"))
            and not any(p.startswith(".") or p.lower() in skip for p in f.split("/"))]


def world_partition(call, root, enabled):
    prefix = "Engine/Source/Runtime/Engine/"
    file = "WorldPartition/WorldPartitionLevelStreamingDynamic"
    cpp, header = prefix + "Private/" + file + ".cpp", prefix + "Public/" + file + ".h"
    method = "UWorldPartitionLevelStreamingDynamic::"
    for fmt in ["matches", "blocks"]:
        hits, _ = search(call, file=cpp, format=fmt, limit=50, contextLines=3, wholeWord=True,
                         queries=[method + "RequestLevel", method + "Activate",
                                  "OuterWorldPartition = CellOuterWorld", method + "PostLoad"])
        decl, _ = search(call, file=header, format=fmt, query="RequestLevel", wholeWord=True)
        expected = {71: [64, 70], 206: [88], 333: [88], 666: [], 776: [775], 56: [54]}
        assert [h[1] for h in hits + decl] == list(expected)
        for _, line, _, _, guards in hits + decl:
            assert guards == (expected[line] if enabled else [])
    # Same investigation, with and without the extra search for directives.
    page, first = call(dict(root=root, file=cpp, query=method + "RequestLevel",
                            wholeWord=True, contextLines=3, limit=50))
    assert page["returnedMatches"] == 2 and not page["hasMore"]
    timings = [first]
    definition, log = page["files"][0]["matches"]
    assert (definition["column"], log["column"]) == (6, 39)
    if enabled:
        assert definition["guardLines"] == log["guardLines"] == [88]
        anchor, = definition["guardLines"]
    else:
        rows, ts = search(call, root=root, file=cpp, limit=50, queries=["#if", "#endif", "#else", "#elif"])
        assert len(rows) == 15
        # This file has a single enclosing pair and no intervening branches.
        assert [row[1] for row in rows if 72 < row[1] < 775] == [88, 629]
        anchor = max(row[1] for row in rows if row[1] < definition["line"])
        timings.extend(ts)
    ranges = [dict(file=f, startLine=a, endLine=b) for f, a, b in
              [(cpp, anchor - 2, anchor + 4), (cpp, definition["line"], definition["line"] + 4),
               (header, 54, 57)]]
    read, timing = call(dict(root=root, expectedGeneration=page["generation"], ranges=ranges), "read_ranges")
    assert not read["hasMore"] and read["generation"] == page["generation"]
    assert all("#if WITH_EDITOR" in read["parts"][i]["text"] for i in (0, 2))
    assert method + "RequestLevel" in read["parts"][1]["text"]
    timings.append(timing)
    if enabled:
        # A definition can have its own conditional branches further down.
        hits, _ = search(call, file=prefix + "Private/LevelStreaming.cpp", limit=50,
                         queries=["ULevelStreaming::RequestLevel", "return false;",
                                  "FLinkerInstancingContext InstancingContext;"])
        guards = {h[1]: h[-1] for h in hits}
        assert (guards[1589], guards[1724], guards[1775]) == ([], [1716], [1774])
        hits, _ = search(call, file=prefix + "Private/Actor.cpp",
                         query="WARNING AActor::GetComponentsBoundingCylinder")
        assert [(h[1], h[-1]) for h in hits] == [(2365, [2354]), (2371, [2354, 2368])]
        hits, _ = search(call, file=header, query="TObjectPtr<ULevel> RuntimeLevel;")
        assert hits[0][1] == 87 and hits[0][-1] == [54, 85]
        # A long history can be read in a few adjacent ranges, even though
        # read_ranges accepts at most eight separate ranges per call.
        wire = "Engine/Plugins/Enterprise/DatasmithCADImporter/Source/WireInterface/Private/WireInterfaceImpl.cpp"
        page, _ = call(dict(file=wire, query="LibAliasVersionMin = LibAlias2026_0_0_Version"))
        hit = page["files"][0]["matches"][0]
        assert hit["line"] == 148 and hit["guardLines"] == [8, *range(111, 148, 4)]
        ranges = [dict(file=wire, startLine=a, endLine=b) for a, b in [(8, 8), (111, 148)]]
        read, _ = call(dict(root=root, expectedGeneration=page["generation"], ranges=ranges), "read_ranges")
        assert not read["hasMore"] and read["parts"][1]["text"].count("#elif") == 9
        # Call sites remain unmarked even when the macro expands differently.
        for file, term, line in [
            ("Engine/Plugins/2D/Paper2D/Source/Paper2D/Private/PaperRenderSceneProxy.cpp",
             "UE_EXPAND_IF_WITH_EDITOR", 46),
            ("Engine/Plugins/FX/Niagara/Source/Niagara/Private/NiagaraDataInterfaceRigidMeshCollisionQuery.cpp",
             "RigidBodyOverlapOriginDescription", 120),
        ]:
            hits, _ = search(call, file=file, query=term)
            assert {h[1]: h[-1] for h in hits}[line] == []
    return dict(calls=len(timings), totalBytes=sum(x[1] for x in timings))


def stress(exe, root, repeats, controls):
    result = {}
    with server(exe, root) as (call, _):
        for query, count, path in [("EndMarker", 1, "Tail.cpp"), ("DenseHit", 81, "Dense.cpp"),
                                   ("CommonHit", 192, None)]:
            for fmt in ["matches", "blocks"]:
                args = dict(query=query, format=fmt, limit=50)
                if path:
                    args["file"] = path
                hits, timings = search(call, **args)
                signature = [h[:-1] for h in hits]
                assert len(hits) == count and signature == controls.setdefault(query, signature)
                totals = []
                for _ in range(repeats):
                    current, ts = search(call, **args)
                    assert hits == current and len(ts) == len(timings)
                    totals.append((sum(ms for ms, _ in ts), max(n for _, n in ts)))
                result[query + "/" + fmt] = dict(pages=len(timings), hits=count,
                                                 guarded=sum(bool(h[-1]) for h in hits),
                                                 **summarize(totals))
    return result


def fixture(root):
    line = b"    Value = ComputeValue(someData, runtime_flags, local_argument, 12234);\n"
    body = line * ((4 << 20) // len(line))
    (root / "Tail.cpp").write_bytes(body + b"EndMarker();\n")
    (root / "Dense.cpp").write_bytes(b"#if OUTER\n" + body + b"DenseHit();\n" * 80 +
                                     b"#else\nDenseHit();\n#endif\n")
    for i in range(64):
        (root / f"File{i:02}.cpp").write_bytes(b"#if PLATFORM_TEST\n" + body[:16384] +
            b"\nCommonHit();\nCommonHit();\n#else\nCommonHit();\n#endif\n")


def audit(call, engine, files, fmt, refs, controls):
    """Check hits against independent directive intervals, not just the nearest #if."""
    counts = Counter()
    flags = Counter()
    times = []
    for file in files:
        hits, ts = search(call, file=file, limit=50, format=fmt,
                          queries=["::", "(", ")", ";", "{", "}", "#", "//"])
        times.extend(ts)
        signature = [h[1:-1] for h in hits]
        assert signature == controls.setdefault(file, signature)
        counts["hits"] += len(hits)
        if refs is None:
            continue
        dirs = refs.get(file, {})
        counts["filesWithDirectives"] += bool(dirs)
        counts["directiveLines"] += len(dirs)
        # Descriptive counts only. Count each uppercase word at most once
        # per hit, regardless of polarity or preceding branches in the chain.
        rows = (engine / file).read_bytes().split(b"\n")
        words = {n: set(re.findall(rb"\b[A-Z][A-Z0-9_]*\b", rows[n-1].split(b"//")[0]))
                 for n in dirs}
        ends, intervals = [], []
        for line, name in reversed(dirs.items()):
            if name == "endif":
                ends.append(line)
            else:
                intervals.append((line, ends[-1]))
                if name.startswith("if"):
                    ends.pop()
        assert not ends
        counts["locations"] += len(intervals)
        checked = set()
        for _, line, _, _, guards in hits:
            expected = [a for a, b in reversed(intervals) if a < line <= b]
            assert expected == guards, (file, line, expected, guards)
            checked.update(guards)
            if line in dirs:
                continue
            counts["nonDirective"] += 1
            if guards:
                flags.update(set.union(*(words[n] for n in guards)))
                counts["guarded"] += 1
                counts["allOutsideContext"] += line - guards[-1] > 3
                counts["anyOutsideContext"] += line - guards[0] > 3
                counts["hasEarlierBranch"] += any(dirs[g].startswith("el") for g in guards)
        assert checked == {a for a, _ in intervals}, file
    result = {**counts, **summarize(times)}
    if flags:
        result["commonFlags"] = {name.decode(): count for name, count in flags.most_common(8)}
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", required=True, type=Path)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/release/codesearch.exe")
    parser.add_argument("--before", type=Path, help="Optional baseline without cpp-guards")
    parser.add_argument("--clang", type=Path, help="Check directive locations with Clang raw tokens")
    parser.add_argument("--full", action="store_true", help="Also check tracked UE C++ directives (slow)")
    args = parser.parse_args()
    if args.full and not args.clang:
        parser.error("--full requires --clang")
    paths = tracked(args.engine)
    terms = list(samples([args.engine / f for f in paths]))
    report = (ROOT / "plan/UE-WorldPartition-CodeSearch-MCP.md").read_text(encoding="utf8")
    files = sorted(set(re.findall(r"UnrealEngine-Angelscript/([^#)\n ]+\.(?:cpp|h|inl))#", report)))
    assert len(files) == 40 and len(terms) == 300
    refs = None
    if args.clang:
        from guard_reference import check_all, lex, preprocess
        refs = dict(lex(args.clang, args.engine, paths if args.full else files))
    controls = {}
    (ROOT / "target").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="guardlines-", dir=ROOT / "target") as temp:
        root = Path(temp) / "fixture"
        root.mkdir()
        fixture(root)
        for label, exe in [("before", args.before), ("after", args.exe)]:
            if not exe:
                continue
            with server(exe, args.engine) as (call, stats):
                result = {"index": stats}
                result["workflow"] = world_partition(call, args.engine.name, label == "after")
                sample = [call(dict(query=q))[1] for _, _, q in terms]
                result["firstPages"] = summarize(sample)
                result["warmFirstPages"] = summarize(
                    [call(dict(query=q))[1] for _ in range(5) for _, _, q in terms])
                for fmt in ["matches", "blocks"]:
                    result[fmt] = audit(call, args.engine, files, fmt,
                                        refs if label == "after" else None, controls)
                if label == "after" and args.clang:
                    result["wrappers"] = preprocess(args.clang, args.engine, call, paths, search)
                if label == "after" and args.full:
                    result["directives"] = check_all(call, paths, refs, search)
            result["stress"] = stress(exe, root, 31, controls)
            print(json.dumps({label: result}), flush=True)


if __name__ == "__main__":
    main()
