"""Cross-check scope and summarize measured query percentiles (nearest rank)."""
import csv
import json
import math
from pathlib import Path

HERE = Path(__file__).parent


def read_csv(name):
    with (HERE / name).open(encoding="utf8") as f:
        return list(csv.DictReader(f))


def pctl(group, field, fraction):
    values = sorted(float(r[field]) for r in group)
    return values[math.ceil(len(group)*fraction)-1] / 1000


def main():
    checks = [json.loads(s) for s in (HERE / "checks.jsonl").read_text(encoding="utf8").splitlines()]
    fixed = read_csv("ue.csv")
    assert checks[0]["extra"] == checks[0]["missing"] == 0
    assert len(fixed) == checks[1]["matched_line_counts"]
    by_query = {r["query"]: r for r in fixed if r["ascii_icase"] == "false"}
    for line in (HERE / "sqlite.jsonl").read_text(encoding="utf8").splitlines()[1:]:
        d = json.loads(line)
        r = by_query[d["test"]]
        assert d["result"] == [int(r["checked_to_21"]), min(21, int(r["hit_lines"]))]

    data = read_csv("sample.csv")
    other = read_csv("sample_fts.csv")
    assert len(data) == len(other) == 300
    for row, fts in zip(data, other, strict=True):
        for key in ["kind", "id", "bytes", "returned_up_to_21", "checked_to_21"]:
            assert row[key] == fts[key]
        row.update({k: v for k, v in fts.items() if k.startswith("fts_")})
    print("Resident text + trigram index, milliseconds")
    misses = [r for r in data if int(r["returned_up_to_21"]) == 0]
    hits = [r for r in data if int(r["returned_up_to_21"]) > 0]
    print("Misses with no candidate files:", sum(int(r["checked_to_21"]) == 0 for r in misses))
    for label, rows in [("miss", misses), ("hit", hits), ("all", data)]:
        if not rows:
            continue
        field = "index_ram_us"
        slowest = max(rows, key=lambda r: float(r[field]))
        total = math.fsum(float(r[field]) for r in rows) / 1000
        print(f"{label} n={len(rows)} p95={pctl(rows, field, .95):.4f} "
              f"max={pctl(rows, field, 1):.4f} sum={total:.4f} "
              f"files_checked_by_slowest={slowest['checked_to_21']}")
    for kind in ["qualified", "partial", "guess", "all"]:
        group = [r for r in data if r["kind"] == kind or kind == "all"]
        print(kind, len(group), "queries,", sum(int(r["returned_up_to_21"]) > 0 for r in group), "nonempty")
        print("method                   p50       p95       max (ms)")
        for name in ["ram_scan_us", "index_ram_us", "index_lz4_us", "index_disk_us", "fts_ram_us", "fts_disk_us"]:
            print(f"{name[:-3]:18s}", *(f"{pctl(group, name, p):9.4f}" for p in (.5, .95, 1)))


if __name__ == "__main__":
    main()
