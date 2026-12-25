#!/usr/bin/env python3
"""Compares JS engines on the programs in this directory.

usage: benches/run.py [--runs N] [--only TEXT] NAME=COMMAND...

    benches/run.py old=/tmp/pwjs-old new=target/release/pwjs
    benches/run.py pwjs=target/release/pwjs 'jsc-nojit=env JSC_useJIT=0 jsc'

Shows the least processor time of N runs in milliseconds, which other programs on the
machine disturb less than the average or the time on the clock. Runs take turns, so that a
busy moment does not hit only one engine. With several engines, the last columns compare
each with the first one: 2.00x is twice as fast.
"""

import argparse
import pathlib
import resource
import shlex
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).parent
PRELUDE = "globalThis.result = v => (typeof print === 'function' ? print : console.log)(String(v));\n"


def run(command, script):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    output = subprocess.run(command + [script], capture_output=True, text=True)
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if output.returncode != 0:
        sys.exit(f"{shlex.join(command)} failed: {output.stderr or output.stdout}")
    time = after.ru_utime - before.ru_utime + after.ru_stime - before.ru_stime
    return time * 1000, output.stdout


def main():
    parser = argparse.ArgumentParser(usage=__doc__, add_help=False)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--only", default="")
    parser.add_argument("engines", nargs="+")
    args = parser.parse_args()
    engines = [engine.split("=", 1) for engine in args.engines]
    engines = [(name, shlex.split(command)) for name, command in engines]

    names = [name for name, _ in engines]
    print("| Program | " + " | ".join(names + [f"{name} speed" for name in names[1:]]) + " |")
    print("|---" * (len(names) * 2) + "|")
    products = [1.0] * len(engines)
    count = 0
    for program in sorted(HERE.glob("*.js")):
        if args.only not in program.stem:
            continue
        with tempfile.NamedTemporaryFile("w", suffix=".js") as script:
            script.write(PRELUDE + program.read_text())
            script.flush()
            best = [float("inf")] * len(engines)
            results = set()
            for _ in range(args.runs):
                for index, (_, command) in enumerate(engines):
                    time, output = run(command, script.name)
                    best[index] = min(best[index], time)
                    results.add(output)
        if len(results) > 1:
            sys.exit(f"{program.stem}: the engines disagree: {results}")
        ratios = [best[0] / time for time in best]
        products = [a * b for a, b in zip(products, ratios)]
        count += 1
        cells = [f"{time:.0f}" for time in best] + [f"{ratio:.2f}x" for ratio in ratios[1:]]
        print(f"| {program.stem} | " + " | ".join(cells) + " |", flush=True)
    if len(engines) > 1 and count:
        means = [f"{product ** (1 / count):.2f}x" for product in products[1:]]
        print("| geometric mean |" + "  |" * len(engines) + " " + " | ".join(means) + " |")


main()
