"""Read-only query timing. Run with python -B. Writes no source text to results."""
import argparse
import csv
import json
import statistics
import subprocess
import sys
import time
from pathlib import Path

RARE = "AActor::BeginPlay("
MISS = "AActor::BeginPlay__NoSuchMethod9182("


def run(label, n, query):
    samples = []
    result = None
    for _ in range(n):
        t = time.perf_counter()
        current = query()
        samples.append(round(1000 * (time.perf_counter() - t), 3))
        if result is not None:
            assert result == current, (result, current)
        result = current
    print(json.dumps(dict(test=label, ms=samples, median_ms=statistics.median(samples),
                          result=result)), flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("mode", choices=["ref", "rg", "list", "check"])
    parser.add_argument("--root", type=Path, default=Path("D:/PROJECT/ue_index"))
    parser.add_argument("--ref", type=Path, default=Path("D:/PROJECT/mcp-cpp-project-indexer"))
    parser.add_argument("--extra", type=Path, help="Optional game root for list mode only")
    args = parser.parse_args()
    root = args.root.resolve()
    index = root / ".mcp-cpp-project-indexer"
    if args.mode == "ref":
        sys.path.insert(0, str(args.ref / "src/indexer"))
        from cpp_project_index import LoadedProjectIndex
        project = LoadedProjectIndex(index)

        def search(q, cs=True):
            reply = project.search_source(project_root=root, query=q, case_sensitive=cs, limit=20)
            return [reply["searchedFiles"], reply["returnedMatches"]]

        try:
            run("first/rare", 1, lambda: search(RARE))
            run("select_files", 5, lambda: len(project.iter_search_files()))
            run("rare", 3, lambda: search(RARE))
            run("miss", 3, lambda: search(MISS))
            run("common/limit20", 5, lambda: search("UObject"))
            run("rare/ignore_case", 3, lambda: search(RARE, False))
        finally:
            project.close()
        return

    manifest = json.loads((index / "manifest.json").read_text(encoding="utf-8"))
    paths = [entry["relativePath"] for entry in manifest["files"]]
    extensions = sorted({Path(p).suffix for p in paths})
    globs = [arg for ext in extensions for arg in ("-g", "*" + ext)]
    if args.mode == "list":
        # One absolute UTF-8 path per line. Keep private local paths out of the report.
        for p in paths:
            sys.stdout.buffer.write((str(root / p) + "\n").encode())
        if args.extra:
            for dirname in ["Source", "Plugins"]:
                for p in sorted((args.extra / dirname).rglob("*")):
                    if (p.suffix in extensions and "Source" in p.parts
                            and not {"Intermediate", "Binaries", "Saved"}.intersection(p.parts)
                            and p.is_file()):
                        sys.stdout.buffer.write((str(p.resolve()) + "\n").encode())
        return
    opts = ["rg", "--no-config", "--no-ignore", "--path-separator", "/", *globs,
            "--iglob", "!{build,out,bin,obj,x64,x86,arm64,debug,release,relwithdebinfo,minsizerel,node_modules,__pycache__}",
            "-g", "!.*"]
    def files():
        return set(subprocess.check_output([*opts, "--files", "Plugins", "Source"],
                                           cwd=root).decode().splitlines())

    extra = files() - set(paths)
    if len(extra) > 50:
        raise ValueError("Update the directory excludes to match the manifest")
    for p in sorted(extra):
        opts.extend(["-g", "!" + p])
    actual = files()
    assert actual == set(paths), "rg scope differs from the manifest"
    print(json.dumps(dict(manifest=len(paths), rg=len(actual), extra=len(actual-set(paths)),
                          missing=len(set(paths)-actual))), flush=True)
    def rg_count(q, cs=True):
        proc = subprocess.run([*opts, "--text", "--encoding", "none", "-F", "-s" if cs else "-i",
                               "-c", "--no-heading", "--no-filename", "--", q, "Plugins", "Source"],
                              cwd=root, stdout=subprocess.PIPE)
        if proc.returncode not in [0, 1]:
            raise RuntimeError(proc.returncode)
        return sum(map(int, proc.stdout.splitlines()))
    if args.mode == "check":
        with Path(__file__).with_name("ue.csv").open(encoding="utf8") as f:
            rows = list(csv.DictReader(f))
        assert rows
        for row in rows:
            n = rg_count(row["query"], row["ascii_icase"] == "false")
            assert n == int(row["hit_lines"]), (row["query"], n, row["hit_lines"])
        print(json.dumps(dict(queries=len(rows), matched_line_counts=len(rows))))
        return
    run("rg/list", 3, lambda: len(files()))
    for label, q, cs in [("rare", RARE, True), ("miss", MISS, True), ("rare/ignore_case", RARE, False)]:
        run("rg/" + label, 3, lambda: rg_count(q, cs))


if __name__ == "__main__":
    main()
