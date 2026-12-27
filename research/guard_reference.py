"""Optional Clang reference for guardlines.py. No UE build or include paths required."""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import re
import subprocess


TOKEN = re.compile(rb"(\w+) '(.*?)'\t(.*?)\tLoc=<<stdin>:(\d+):\d+>\r?\n", re.S)
NAMES = set(b"if ifdef ifndef elif elifdef elifndef else endif".split())
MARKER = b"CODESEARCH_SEPARATE_UNIT_9147803"
SEPARATOR = b"\n\n" + MARKER + b"\n"


def batches(engine, paths):
    group = []
    size = 0
    for path in paths:
        group.append(path)
        size += (engine / path).stat().st_size
        if size >= 384 * 1024:
            yield group
            size, group = 0, []
    if group:
        yield group


def lex_batch(clang, engine, paths):
    # Batch small files to amortize process startup. Verify every separator
    # is its own token on the expected physical line before using the result.
    data = bytearray()
    boundaries = []
    for path in paths:
        text = (engine / path).read_bytes()
        if text.startswith((b"\xff\xfe", b"\xfe\xff")):
            text = text.decode("utf16").encode()
        text = text.removeprefix(b"\xef\xbb\xbf")
        if b"#" not in text and b"%:" not in text:
            continue
        assert MARKER not in text
        boundaries.append((path, text.count(b"\n") + 3))
        data.extend(text)
        data.extend(SEPARATOR)
    if not data:
        return {}
    run = subprocess.run([clang, "-cc1", "-std=c++23", "-x", "c++", "-dump-raw-tokens", "-"],
                         input=data, capture_output=True, check=True)
    result, directives = {}, {}
    end = offset = index = 0
    start, marker = True, None
    for m in TOKEN.finditer(run.stderr):
        assert m.start() == end, "unexpected Clang token format"
        end = m.end()
        kind, value, flags, number = m.groups()
        if b"[StartOfLine]" in flags or (kind == b"unknown" and b"\n" in value):
            start, marker = True, None
        if kind in (b"comment", b"unknown"):
            continue
        if kind == b"raw_identifier" and value == MARKER:
            path, expected = boundaries[index]
            assert int(number) - offset == expected, path
            if directives:
                result[path] = directives
            directives = {}
            index += 1
            offset = int(number)
        if marker and kind == b"raw_identifier" and value in NAMES:
            directives[marker] = value.decode()
        marker = int(number) - offset if start and kind == b"hash" else None
        start = False
    assert end == len(run.stderr) and index == len(boundaries)
    return result


def lex(clang, engine, paths):
    with ThreadPoolExecutor(max_workers=3) as pool:
        for group in pool.map(lambda batch: lex_batch(clang, engine, batch), batches(engine, paths)):
            yield from group.items()


def check_all(call, paths, refs, search):
    """Each #endif must expose the entire branch chain up to that point."""
    totals = Counter()
    for file in paths:
        dirs = refs.get(file, {})
        hits, times = search(call, file=file, queries=["#", "%:"], limit=50)
        totals["pages"] += len(times)
        totals["maxBytes"] = max(totals["maxBytes"], max(n for _, n in times))
        totals["hits"] += len(hits)
        totals["files"] += 1
        totals["filesWithDirectives"] += bool(dirs)
        stack = []
        seen = set()
        for _, line, _, _, hints in hits:
            assert hints == [x for level in stack for x in level], (file, line, hints, stack)
            totals["guarded"] += bool(hints)
            seen.update(hints)
            totals["maxChain"] = max(totals["maxChain"], len(hints))
            totals["overEight"] += len(hints) > 8
            if line not in dirs:
                continue
            op = dirs[line]
            totals[op] += 1
            if op == "endif":
                stack.pop()
            elif op.startswith("if"):
                stack.append([line])
            else:
                stack[-1].append(line)
        # Some tracked headers are generation templates that leave the closing
        # #endif to the generator. Still compare every hit in the input text.
        totals["openAtEofFiles"] += bool(stack)
        assert seen == {n for n, op in dirs.items() if op != "endif"}, file
        totals["locations"] += len(seen)
    return totals


def preprocess(clang, engine, call, paths, search):
    """Preprocess actual branches and wrapper calls without including the engine."""
    def excerpt(path, first, last):
        lines = (engine / "Engine" / path).read_bytes().split(b"\n")
        return b"\n".join(lines[first - 1:last]) + b"\n"

    def expand(text, **flags):
        options = [f"-D{name}={value}" for name, value in flags.items()]
        cmd = [clang, "-E", "-P", "-x", "c++", "-std=c++23", *options, "-"]
        return subprocess.run(cmd, input=text, capture_output=True, check=True).stdout

    # The second logging site requires the earlier WITH_EDITOR test to fail.
    actor = excerpt("Source/Runtime/Engine/Private/Actor.cpp", 2354, 2373)
    for editor in (0, 1):
        for shipping, test in [(0, 0), (1, 0), (0, 1)]:
            out = expand(actor, WITH_EDITOR=editor, UE_BUILD_SHIPPING=shipping, UE_BUILD_TEST=test)
            assert (b"bIgnoreRegistration = true" in out) == bool(editor)
            assert out.count(b"WARNING AActor::GetComponentsBoundingCylinder") == int(
                editor or not (shipping or test))

    file = "WorldPartition/WorldPartitionLevelStreamingDynamic"
    cpp = "Source/Runtime/Engine/Private/" + file + ".cpp"
    header = "Source/Runtime/Engine/Public/" + file + ".h"
    source = b"".join(excerpt(cpp, a, b) for a, b in [(64, 72), (88, 629), (666, 667), (775, 783)])
    source += excerpt(header, 54, 94)
    source += excerpt("Plugins/2D/Paper2D/Source/Paper2D/Private/PaperRenderSceneProxy.h", 25, 31)
    source += excerpt("Source/Runtime/CoreUObject/Public/UObject/UObjectGlobals.h", 4116, 4127)
    source += excerpt("Source/Runtime/Core/Public/Serialization/MemoryLayout.h", 485, 493)

    # Deliberately selected real call sites, not a general C++ parser. These
    # calls occupy one line except for the four-line Niagara expressions.
    tracked = set(paths)
    wrappers = ["UE_EXPAND_IF_WITH_EDITOR", "IF_WITH_EDITORONLY_DATA",
                "LAYOUT_FIELD_EDITORONLY", "LAYOUT_ARRAY_EDITORONLY"]
    cases, chunks = [], [source]
    for name in wrappers:
        hits, _ = search(call, query=name, wholeWord=True, caseSensitive=True, limit=50, perFile=50)
        for path, line, _, _, hints in hits:
            if path not in tracked:
                continue
            last = line + (3 if name == "IF_WITH_EDITORONLY_DATA" else 0)
            text = excerpt(path.removeprefix("Engine/"), line, last)
            if text.lstrip().startswith(b"#define"):
                assert hints, (path, line)
                continue
            if text.lstrip().startswith(b"//"):
                continue
            assert name.encode() + b"(" in text and text.count(b"(") == text.count(b")"), (path, line)
            cases.append((name, path, line, hints))
            chunks.append(text)
    assert set(wrappers) == {name for name, *_ in cases}
    source = SEPARATOR.join(chunks)
    outputs = {}
    for editor in (0, 1):
        for data in (0, 1):
            result = expand(source, WITH_EDITOR=editor, WITH_EDITORONLY_DATA=data)
            out, *calls = result.split(MARKER)
            assert len(calls) == len(cases)
            outputs[editor, data] = [text.strip() for text in calls]
            cls = b"UWorldPartitionLevelStreamingDynamic::"
            assert out.count(cls + b"RequestLevel") == 2 * editor
            assert (b"virtual bool RequestLevel" in out) == bool(editor)
            assert cls + b"Activate" in out
            assert (cls + b"PostLoad" in out) != bool(editor)
            assert (b"OuterWorldPartition = CellOuterWorld->GetWorldPartition()" in out) != bool(editor)
    counts = Counter()
    for i, (name, path, line, hints) in enumerate(cases):
        flag = int(name != "UE_EXPAND_IF_WITH_EDITOR")
        for bits, texts in outputs.items():
            assert (texts[i] != outputs[0, 0][i]) == bool(bits[flag]), (path, line, bits)
        counts[name] += 1
        counts["withoutHints"] += not hints
    counts["changed"] = len(cases)
    counts["files"] = len({path for _, path, *_ in cases})
    return counts
