#!/usr/bin/env python3
"""Runs random programs in the interpreter and the JIT, and compares what they print.

usage: fuzz/run.py [--seconds N] [--seed N] [--count N] [--node COMMAND] [--jobs N] PWJS

    fuzz/run.py target/release/pwjs
    fuzz/run.py --node node target/release/pwjs
    fuzz/run.py --seed 123 --count 1 target/release/pwjs

Starts at a random seed unless there is one. A program that does not print the same everywhere
gets smaller as long as that stays so, and then goes to `fuzz/found`. The seeds always lead to
the same programs, as long as `generate.py` does not change.
"""

import argparse
import concurrent.futures
import os
import pathlib
import random
import shlex
import subprocess
import sys
import tempfile
import time

import generate
import reduce

HERE = pathlib.Path(__file__).resolve().parent
# The first one is the reference.
MODES = {
    "interpreter": {"PWJS_JIT": "0"},
    "normal": {},
    "early": {"PWJS_JIT": "1", "PWJS_JIT_ROUNDS": "2"},
    "medium": {"PWJS_JIT": "5", "PWJS_JIT_ROUNDS": "30"},
    "give up": {"PWJS_JIT": "1", "PWJS_JIT_GIVE_UP": "1"},
    "GC stress": {"PWJS_JIT": "1", "PWJS_JIT_ROUNDS": "2", "PWJS_GC_STRESS": "1"},
}
TIMEOUT = 10
# The others get more time than the reference, as the machine can be busy with something else.
PATIENCE = 6
# A collection at each allocation makes programs much slower, so this one only gets some.
STRESS_EACH = 8
NODE_PRELUDE = "globalThis.print = v => console.log(v);\n"


def run(command, source, env, timeout=TIMEOUT * PATIENCE):
    """Returns what a program printed, or `None` if it took too long."""
    with tempfile.NamedTemporaryFile("w", suffix=".js") as file:
        file.write(source)
        file.flush()
        try:
            done = subprocess.run([*command, file.name], capture_output=True, timeout=timeout,
                                  env={**os.environ, **env})
        except subprocess.TimeoutExpired:
            return None
        output = done.stdout.decode(errors="replace")
        if done.returncode == 1 and b"Error" in done.stderr:
            # Engines describe errors in different ways.
            output += "[uncaught error]"
        elif done.returncode:
            error = done.stderr.decode(errors="replace").replace(file.name, "")
            output += f"[exit code {done.returncode}] {error[-600:]}"
        return output


def find_difference(options, source, modes):
    """Returns the mode with another result, and both results, or `None`."""
    expected = run(options.engine, source, MODES["interpreter"], TIMEOUT)
    if expected is None:
        return None
    if "node" in modes and options.node:
        output = run(options.node, NODE_PRELUDE + source, {})
        if output is not None and output != expected:
            return "node", output, expected
    for mode in modes:
        if mode in ("node", "interpreter"):
            continue
        output = run(options.engine, source, MODES[mode])
        if output is None and mode == "GC stress":
            continue
        if output != expected:
            return mode, expected, output or "too slow"
    return None


def check(options, seed):
    tree = generate.program(seed)
    modes = ["node", *(mode for mode in MODES if mode != "GC stress" or seed % STRESS_EACH == 0)]
    found = find_difference(options, generate.text(tree), modes)
    if not found:
        return None
    mode = found[0]
    # A crash must stay one, as it would be easy to end up with another problem.
    crashes = "[exit code" in found[2]

    def is_same_problem(tree):
        other = find_difference(options, generate.text(tree), [mode])
        return other is not None and ("[exit code" in other[2]) == crashes

    tree = reduce.reduce(tree, is_same_problem, time.time() + options.reduce_seconds)
    return seed, find_difference(options, generate.text(tree), [mode]) or found, tree


def first_difference(expected, output):
    for a, b in zip([*expected.split("\n"), None], [*output.split("\n"), None]):
        if a != b:
            return f"    {a!s:.300}\n    {b!s:.300}"
    return "    nothing the second time"


def main():
    parser = argparse.ArgumentParser(usage=__doc__, add_help=False)
    parser.add_argument("--seconds", type=float, default=60)
    parser.add_argument("--reduce-seconds", type=float, default=60)
    parser.add_argument("--seed", type=int, default=random.randrange(10**9))
    parser.add_argument("--count", type=int, default=10**9)
    parser.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 2) - 2))
    parser.add_argument("--node", type=shlex.split)
    parser.add_argument("engine", type=shlex.split)
    options = parser.parse_args()
    found = HERE / "found"
    end = time.time() + options.seconds
    seeds = iter(range(options.seed, options.seed + options.count))
    done = failed = 0
    with concurrent.futures.ProcessPoolExecutor(options.jobs) as pool:
        waiting = set()
        while True:
            while len(waiting) < options.jobs * 2 and time.time() < end:
                seed = next(seeds, None)
                if seed is None:
                    break
                waiting.add(pool.submit(check, options, seed))
            if not waiting:
                break
            ready, waiting = concurrent.futures.wait(
                waiting, return_when=concurrent.futures.FIRST_COMPLETED)
            for future in ready:
                done += 1
                result = future.result()
                if result is None:
                    continue
                failed += 1
                seed, (mode, expected, output), tree = result
                found.mkdir(exist_ok=True)
                (found / f"{seed}.js").write_text(generate.text(tree))
                print(f"seed {seed}, {mode}:\n{first_difference(expected, output)}", flush=True)
    print(f"{done} programs from seed {options.seed} on, {failed} with differences")
    sys.exit(failed > 0)


if __name__ == "__main__":
    main()
