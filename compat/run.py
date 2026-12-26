#!/usr/bin/env python3
"""Runs popular npm packages in pwjs and in Node, and compares what they print.

    cd compat
    npm install --ignore-scripts
    node build.mjs
    ./run.py ../target/release/pwjs [NAME...]

Both engines get the same globals from prelude.js and nothing else, so that only the language
matters. Each case runs with the JIT as usual, without it, and with it from the start.
"""

import glob
import os
import subprocess
import sys
import time

MODES = {"normal": {}, "no JIT": {"PWJS_JIT": "0"}, "JIT": {"PWJS_JIT": "1"}}
# Runs timers whenever nothing else is left to do.
DRIVER = """(async () => {
  for (let idle = 0; idle < 3000;) {
    for (let i = 0; i < 10; i++) await null;
    idle = __tick() ? 0 : idle + 1;
  }
})();
"""
NODE = """
const vm = require('vm'), fs = require('fs');
const print = (...a) => console.log(a.map(String).join(' '));
vm.runInContext(fs.readFileSync(process.argv[1], 'utf8'), vm.createContext({ print }));
"""


def run(command, env):
    start = time.time()
    try:
        done = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              env={**os.environ, **env}, timeout=120)
    except subprocess.TimeoutExpired:
        return "timed out", 120.0
    output = done.stdout.decode(errors="replace")
    if done.returncode:
        output += f"[exit code {done.returncode}]"
    return output, time.time() - start


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    engine = os.path.abspath(sys.argv[1])
    os.chdir(os.path.dirname(os.path.abspath(__file__)))
    names = sys.argv[2:] or sorted(os.path.basename(f)[:-3] for f in glob.glob("out/*.js"))
    prelude = open("prelude.js").read()
    os.makedirs("out/run", exist_ok=True)
    failed = 0
    for name in names:
        script = f"out/run/{name}.js"
        with open(script, "w") as file:
            file.write(prelude + DRIVER + "(async function () { 'use strict';\n")
            file.write(open(f"out/{name}.js").read())
            file.write("\n})().then(() => print('end'), e => print('FAILED', e?.name, e?.message));\n")
        expected, seconds = run(["node", "-e", NODE, script], {})
        line = f"{name:15} node {seconds:6.2f}s"
        if not expected.endswith("end\n"):
            line += "  FAILS IN NODE"
            failed += 1
        for mode, env in MODES.items():
            output, seconds = run([engine, script], env)
            is_same = output == expected
            failed += not is_same
            line += f"  {mode} {seconds:6.2f}s {'same' if is_same else 'DIFFERENT'}"
            if not is_same:
                open(f"out/run/{name}.{mode}.txt", "w").write(output)
        print(line, flush=True)
    print("everything is the same" if not failed else f"{failed} differences")
    sys.exit(failed > 0)


if __name__ == "__main__":
    main()
