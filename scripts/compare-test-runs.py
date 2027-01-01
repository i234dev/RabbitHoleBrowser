#!/usr/bin/env python3
"""Compare libtest outcomes after both Cargo commands have succeeded.

The caller must preserve each Cargo exit status: matching failed builds or empty
logs are not evidence of interpreter/JIT parity. Keep duplicate test names; they
can occur in distinct test binaries or documentation test groups.
"""
from collections import Counter
from pathlib import Path
import re
import sys

# The interpreter runs with the feature `gc-detector` of rabbithole-js, which adds these.
INTERPRETER_ONLY = "heap::quarantine::tests::"


def same_tests(off, on):
    """Split `off` into what the JIT run should have too and the feature's own passed tests."""
    extra = Counter({test: count for test, count in off.items() if test[0].startswith(INTERPRETER_ONLY) and test[1] == "ok" and not on[test]})
    return off - extra, extra


def outcomes(path):
    result = Counter()
    pending = Counter()
    summaries = []
    for line in Path(path).read_text(encoding="utf-8", errors="replace").splitlines():
        match = re.fullmatch(r"test (.+) \.\.\. (ok|FAILED|ignored)(?:, .*)?", line)
        if match:
            result[(match[1], match[2])] += 1
            pending[match[2]] += 1
        summary = re.fullmatch(
            r"test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored;.*", line
        )
        if summary:
            summaries.append(summary.groups())
            status, passed, failed, ignored = summary.groups()
            if status != "ok" or int(failed):
                raise ValueError(f"{path}: missing or failed test summaries")
            expected = Counter({kind: count for kind, count in (("ok", int(passed)), ("ignored", int(ignored))) if count})
            if pending != expected:
                raise ValueError(f"{path}: test outcomes do not match summary totals: {dict(pending)} != {dict(expected)}")
            pending.clear()
    if not result:
        raise ValueError(f"{path}: no test outcomes recorded")
    if any(status == "FAILED" for _, status in result):
        raise ValueError(f"{path}: contains failed tests")
    if not summaries:
        raise ValueError(f"{path}: missing or failed test summaries")
    if pending:
        raise ValueError(f"{path}: missing final test summary")
    return result


def main():
    args = sys.argv[1:]
    expect_extra = "--expect-interpreter-only" in args
    if expect_extra:
        args.remove("--expect-interpreter-only")
    if len(args) != 2:
        raise ValueError("usage: compare-test-runs.py [--expect-interpreter-only] INTERPRETER_LOG JIT_LOG")
    off, on = (outcomes(path) for path in args)
    if expect_extra and not any(name.startswith(INTERPRETER_ONLY) and status == "ok" for name, status in off):
        raise ValueError(f"no test of {INTERPRETER_ONLY} passed in the interpreter run: was it built with its feature?")
    off, extra = same_tests(off, on)
    if off != on:
        for label, difference in (("interpreter only", off - on), ("JIT only", on - off)):
            for (name, status), count in sorted(difference.items()):
                print(f"{label}: {count} x {name} ... {status}", file=sys.stderr)
        raise ValueError("executed test outcomes differ")
    passed = sum(count for (_, status), count in off.items() if status == "ok")
    ignored = sum(count for (_, status), count in off.items() if status == "ignored")
    print(f"Identical outcomes: {passed} passed, {ignored} ignored in each mode")
    if extra:
        print(f"Interpreter only, by its feature: {sum(extra.values())} passed")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError) as error:
        sys.exit(str(error))
