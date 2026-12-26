"""A small alternative to custom postings. In-memory SQLite, original files for verification."""
import csv
import json
import re
import sqlite3
import sys
import time
from pathlib import Path

from baseline import RARE, MISS, run


def samples(paths):
    # Repeat probe.rs's deterministic sampling. Only aggregate counts and times leave the process.
    ids = [i for i, p in enumerate(paths) if p.suffix == ".cpp"]
    state = 7183
    for i in range(len(ids)-1, 0, -1):
        state = (state*6364136223846793005+1) % (1 << 64)
        j = (state >> 32) % (i+1)
        ids[i], ids[j] = ids[j], ids[i]
    pairs = []
    for i in ids:
        for match in re.finditer(rb'(\w{3,})::(\w{8,})\(', paths[i].read_bytes()):
            long, short = match[0].decode(), match[2][1:7].decode()
            if all(a != long and b != short for a, b in pairs):
                pairs.append((long, short))
                break
        if len(pairs) == 100:
            break
    assert len(pairs) == 100
    for i, (long, short) in enumerate(pairs):
        guess = long.partition("::")[0] + "::" + pairs[(i+1) % 100][0].partition("::")[2]
        for kind, q in [("qualified", long), ("partial", short), ("guess", guess)]:
            yield kind, i, q


def main():
    paths = [Path(line) for line in sys.stdin.buffer.read().decode("utf8").splitlines()]
    assert paths
    sample = "--sample" in sys.argv
    if sample:
        terms = list(samples(paths))
        with Path(__file__).with_name("sample.csv").open(encoding="utf8") as f:
            reference = list(csv.DictReader(f))
        for (kind, i, q), row in zip(terms, reference, strict=True):
            assert (kind, i, len(q)) == (row["kind"], int(row["id"]), int(row["bytes"]))
    db = sqlite3.connect(":memory:")
    db.execute("PRAGMA temp_store=MEMORY")
    db.execute("CREATE VIRTUAL TABLE tri USING fts5(body, tokenize='trigram', content='', "
               "detail=none, columnsize=0)")
    started = time.perf_counter()
    db.executemany("INSERT INTO tri(rowid,body) VALUES(?,?)",
                   ((i, path.read_bytes().decode("utf8", "replace")) for i, path in enumerate(paths, 1)))
    db.commit()
    inserted = time.perf_counter()
    db.execute("INSERT INTO tri(tri) VALUES ('optimize')")
    db.commit()
    finished = time.perf_counter()

    def pragma(name):
        return db.execute("PRAGMA " + name).fetchone()[0]

    print(json.dumps(dict(version=sqlite3.sqlite_version, files=len(paths),
                          insert_seconds=round(inserted-started, 3),
                          optimize_seconds=round(finished-inserted, 3),
                          active_page_bytes=(pragma("page_count")-pragma("freelist_count"))*pragma("page_size"))),
          flush=True, file=sys.stderr if sample else sys.stdout)

    def search(q, cache=None):
        # FTS5 detail=none accepts each individual trigram, not a longer phrase.
        triples = dict.fromkeys(q[i:i+3] for i in range(len(q)-2))
        assert triples
        expr = " AND ".join('"' + tri.replace('"', '""') + '"' for tri in triples)
        rows = db.execute("SELECT rowid FROM tri WHERE tri MATCH ? ORDER BY rowid", (expr,))
        hits = []
        checked = 0
        needle = q.encode("utf8")
        for (rowid,) in rows:
            checked += 1
            data = paths[rowid-1].read_bytes() if cache is None else cache[rowid-1]
            if needle not in data:
                continue
            for n, line in enumerate(data.split(b"\n"), 1):
                at = line.find(needle)
                if at >= 0:
                    hits.append((rowid, n, at+1, line.removesuffix(b"\r")))
                    if len(hits) == 21:
                        return checked, hits
        return checked, hits

    if sample:
        cache = [p.read_bytes() for p in paths]
        print("kind,id,bytes,returned_up_to_21,checked_to_21,fts_ram_us,fts_disk_us")
        for j, ((kind, i, q), row) in enumerate(zip(terms, reference, strict=True)):
            results = []
            times = [0, 0]
            for k in [j % 2, 1-j % 2]:
                start = time.perf_counter()
                checked, hits = search(q, cache if k == 0 else None)
                times[k] = (time.perf_counter() - start) * 1e6
                results.append(hits)
            assert results[0] == results[1]
            assert int(row["returned_up_to_21"]) == len(hits)
            print(f"{kind},{i},{len(q)},{len(hits)},{checked},{times[0]:.2f},{times[1]:.2f}")
    else:
        def counts(q):
            checked, hits = search(q)
            return checked, len(hits)
        for q in [RARE, MISS, "AActor::BeginPlayNow(", "BeginPlay", "eginPla", "UObject", "UE_LOG("]:
            search(q)
            run(q, 9, lambda: counts(q))
    db.close()


if __name__ == "__main__":
    main()
