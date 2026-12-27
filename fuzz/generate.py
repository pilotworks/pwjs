"""Writes random JS programs that always end and always print the same.

A program is a tree of lists. The first item of a list is a kind, and the others are strings
and more lists, which `reduce.py` can leave out:

    ["text", part...]       the parts one after the other
    ["block", statement...] statements, any of which can go
    ["expr", simpler, part...]  an expression, which `simpler` can replace

The programs are made to be hard for a compiler that guesses types: variables change what they
hold after some rounds of a loop, objects have different shapes, and calls lead elsewhere.
"""

import random

# What a program starts with. `show` tells all values apart, with -0 and holes.
PRELUDE = """\
let log = [], fuel = 3000;
function show(v, depth = 0) {
  if (typeof v === 'number') return Object.is(v, -0) ? '-0' : String(v);
  if (typeof v === 'string') return JSON.stringify(v.length > 60 ? v.slice(0, 60) + v.length : v);
  if (typeof v === 'function') return 'function';
  if (typeof v !== 'object' || v === null) return String(v);
  if (depth > 2) return '...';
  if (v instanceof Error) return v.name;
  let parts = [];
  if (Array.isArray(v)) {
    for (let i = 0; i < v.length && i < 40; i++) parts.push(i in v ? show(v[i], depth + 1) : 'hole');
    return '[' + parts.join() + ']' + v.length;
  }
  for (let key of Object.keys(v)) {
    let d = Object.getOwnPropertyDescriptor(v, key);
    parts.push(key + ':' + ('value' in d ? show(d.value, depth + 1) : 'accessor'));
  }
  return '{' + parts.join() + '}';
}
function out(...values) { if (log.length < 400) log.push(values.map(v => show(v)).join(' ')); }
function cut(v) { return typeof v === 'string' && v.length > 40 ? v.slice(0, 9) : typeof v === 'bigint' ? 7 : v; }
"""
EPILOGUE = "for (let line of log) print(line);\nprint('end');\n"

INTS = ["0", "1", "2", "3", "7", "-1", "-2", "31", "32", "255", "65535", "46341", "-46341",
        "1073741824", "2147483647", "-2147483648", "2147483646"]
NUMBERS = INTS + ["-0", "0.5", "-1.5", "1e9", "4294967296", "2147483648", "1e300", "-1e300",
                  "NaN", "Infinity", "-Infinity", "5e-324", "9007199254740991", "3.7"]
OTHERS = ["undefined", "null", "true", "false", "''", "'a'", "'12'", "'xyz'", "'-0'"]
KEYS = ["a", "b", "c", "d", "x"]
ARITHMETIC = ["+", "+", "-", "*", "/", "%", "&", "|", "^", "<<", ">>", ">>>"]
COMPARE = ["<", "<=", ">", ">=", "===", "!==", "==", "!="]


def text(tree):
    if isinstance(tree, str):
        return tree
    kind, *parts = tree
    if kind == "expr":
        parts = parts[1:]
    separator = "\n" if kind == "block" else ""
    return separator.join(map(text, parts))


class Function:
    """What is known about a function while its body gets written."""

    def __init__(self, params, is_method=False):
        self.vars = list(params)
        self.consts = []
        self.loops = 0
        self.labels = []
        self.is_method = is_method
        self.is_generator = False
        self.budget = 0


class Generator:
    def __init__(self, seed):
        self.random = random.Random(seed)
        self.count = 0
        # Names and numbers of parameters. Bodies only call those that exist already, and
        # themselves, so that there are no endless recursions.
        self.functions = []
        self.classes = []
        self.f = Function([])

    def name(self, prefix):
        self.count += 1
        return f"{prefix}{self.count}"

    def chance(self, probability):
        return self.random.random() < probability

    def pick(self, items):
        return self.random.choice(items)

    def variable(self):
        return self.pick(self.f.vars + self.f.consts) if self.f.vars or self.f.consts else "(1)"

    # Expressions

    def constant(self):
        kind = self.random.random()
        if kind < 0.5 or not self.chance(self.oddness):
            return self.pick(INTS[:7])
        return self.pick(NUMBERS) if kind < 0.8 else self.pick(OTHERS)

    def leaf(self):
        kind = self.random.random()
        if kind < 0.7:
            return self.variable()
        if kind < 0.75 and self.f.is_method:
            return "this"
        return self.constant()

    def expr(self, depth=3):
        """Returns an expression that can be a part of any other one."""
        if depth <= 0 or self.chance(0.2):
            return self.leaf()
        e = lambda: self.expr(depth - 1)
        simpler = self.leaf()
        options = [
            (22, lambda: ["(", e(), f" {self.pick(ARITHMETIC)} ", e(), ")"]),
            (8, lambda: ["(", e(), f" {self.pick(COMPARE)} ", e(), ")"]),
            (4, lambda: ["(", e(), " | 0)"]),
            (3, lambda: [f"({self.pick(['-', '~', '!', '+', 'typeof ', 'void '])}", e(), ")"]),
            (4, lambda: ["(", e(), " ? ", e(), " : ", e(), ")"]),
            (4, lambda: ["(", e(), f" {self.pick(['&&', '||', '??'])} ", e(), ")"]),
            (7, lambda: ["(", e(), f")?.{self.pick(KEYS)}"]),
            (3, lambda: ["Object(", e(), f").{self.pick(KEYS)}"]),
            (6, lambda: ["(", e(), ")?.[", e(), "]"]),
            (3, lambda: ["cut(", e(), ")"]),
            (5, lambda: self.object(depth)),
            (4, lambda: self.array(depth)),
            (5, lambda: self.math(depth)),
            (3, lambda: self.string(depth)),
            (2, lambda: self.closure(depth)),
            (2, lambda: ["(", e(), ")?.length"]),
        ]
        if self.functions:
            options.append((9, lambda: self.call(depth)))
        if self.classes:
            options.append((6, lambda: self.instance(depth)))
        if self.f.vars:
            options.append((4, lambda: self.update()))
            options.append((3, lambda: ["(", self.pick(self.f.vars), " = ", e(), ")"]))
        total = sum(weight for weight, _ in options)
        at = self.random.uniform(0, total)
        for weight, option in options:
            at -= weight
            if at <= 0:
                break
        return ["expr", simpler, *option()]

    def update(self):
        name = self.pick(self.f.vars)
        return [self.pick([f"{name}++", f"{name}--", f"(++{name})", f"(--{name})"])]

    def object(self, depth):
        keys = self.random.sample(KEYS, self.random.randint(0, 3))
        parts = ["({"]
        for key in keys:
            parts += [f"{key}: ", self.expr(depth - 2), ", "]
        if self.chance(0.05):
            parts += ["get x() { out('get'); return ", self.constant(), "; }"]
        elif self.chance(0.05):
            parts += ["valueOf() { out('valueOf'); return ", self.constant(), "; }"]
        elif self.chance(0.05):
            parts += ["...", self.leaf()]
        return parts + ["})"]

    def array(self, depth):
        parts = ["["]
        for _ in range(self.random.randint(0, 4)):
            if self.chance(0.05):
                parts.append(", ")
                continue
            parts += [self.expr(depth - 2), ", "]
        return parts + ["]"]

    def math(self, depth):
        name = self.pick(["abs", "ceil", "floor", "sqrt", "trunc", "max", "min", "imul", "round"])
        parts = [f"Math.{name}(", self.expr(depth - 1)]
        if name in ("max", "min", "imul"):
            parts += [", ", self.expr(depth - 1)]
        return parts + [")"]

    def string(self, depth):
        e = self.expr(depth - 1)
        return self.pick([
            ["String(", e, ").charCodeAt(", self.leaf(), ")"],
            ["`${cut(String(", e, "))}|`"],
            ["(cut(String(", e, ")) + ", self.leaf(), ")"],
        ])

    def closure(self, depth):
        f, param = self.f, self.name("p")
        self.f = Function([param] + f.vars[:3], f.is_method)
        body = self.expr(depth - 1)
        self.f = f
        return [f"({param} => ", body, ")(", self.expr(depth - 2), ")"]

    def args(self, count, depth):
        count = max(0, count + self.pick([0, 0, 0, 0, 0, 1, -1]))
        parts = []
        for _ in range(count):
            parts += [self.expr(depth - 1), ", "]
        return parts

    def call(self, depth):
        name, params = self.pick(self.functions)
        kind = self.random.random()
        if kind < 0.06:
            return [f"{name}.call(", self.leaf(), ", ", *self.args(params, depth), ")"]
        if kind < 0.1:
            return [f"{name}(...[", *self.args(params, depth), "])"]
        return [f"{name}(", *self.args(params, depth), ")"]

    def instance(self, depth):
        name, methods, params = self.pick(self.classes)
        new = [f"new {name}(", *self.args(params, depth), ")"]
        kind = self.random.random()
        if kind < 0.4 or not methods:
            return new
        method, count = self.pick(methods)
        target = new if kind < 0.7 else ["(", self.variable(), " instanceof ", name, " ? ",
                                         self.variable(), " : new ", name, "(1, 2))"]
        return [*target, f".{method}(", *self.args(count, depth), ")"]

    # Statements

    def block(self, count):
        """Writes statements in a scope of their own."""
        f = self.f
        vars, consts = list(f.vars), list(f.consts)
        block = ["block"] + [self.statement() for _ in range(count)]
        f.vars, f.consts = vars, consts
        return block

    def body(self, count):
        return ["text", "{\n", self.block(count), "\n}"]

    def statement(self):
        f = self.f
        f.budget -= 1
        options = [
            (10, self.declare),
            (16, self.assign),
            (7, self.store),
            (5, lambda: ["out(", self.expr(2), ");"]),
        ]
        if f.budget > 0:
            options += [
                (9, self.condition),
                (4, self.try_),
                (2, self.switch),
                (4, self.shift),
                (2, self.destructure),
            ]
            if f.loops < 2:
                options += [(12 if f.loops == 0 else 5, self.loop)]
        if f.loops:
            options += [(3, self.jump)]
        if f is not self.top:
            options += [(3, lambda: ["if (", self.expr(2), ") return ", self.expr(2), ";"])]
        if f.is_generator:
            options += [(6, lambda: [f"{self.pick(f.vars)} = yield ", self.expr(2), ";"])]
        options += [(1, self.mutate_world)]
        weights = [weight for weight, _ in options]
        choice = self.random.choices([option for _, option in options], weights)[0]
        return ["text", *choice()]

    def declare(self):
        name = self.name("v")
        parts = [name, " = ", self.expr(3), ";"]
        if self.chance(0.8):
            self.f.vars.append(name)
            return ["let ", *parts]
        self.f.consts.append(name)
        return ["const ", *parts]

    def assign(self):
        if not self.f.vars:
            return self.declare()
        name = self.pick(self.f.vars)
        if self.chance(0.4):
            operator = self.pick(["+", "-", "*", "|", "&", "^", "%", ">>>", "<<"])
            # Strings must not double in every round.
            return [f"{name} = cut({name} {operator} ", self.expr(2), ");"]
        return [f"{name} = ", self.expr(3), ";"]

    def store(self):
        target = self.variable()
        key = self.pick([f".{self.pick(KEYS)}", None])
        guard = f"if (typeof {target} === 'object' && {target}) "
        if key:
            operator = self.pick(["=", "=", "=", "+="])
            value = ["cut(", self.expr(2), ")"]
            return [guard, target, key, f" {operator} ", *value, ";"]
        if self.chance(0.4):
            return [f"if (Array.isArray({target}) && {target}.length < 50) {target}.push(",
                    self.expr(2), ");"]
        return [guard, target, "[(", self.expr(2), ") & 15] = ", self.expr(2), ";"]

    def condition(self):
        parts = ["if (", self.expr(2), ") ", self.body(self.random.randint(1, 3))]
        if self.chance(0.4):
            parts += [" else ", self.body(self.random.randint(1, 2))]
        return parts

    def shift(self):
        """Changes what a variable holds, but only after some rounds or calls."""
        if not self.f.vars:
            return self.declare()
        counter, name = self.name("k"), self.pick(self.f.vars)
        self.counters.append(counter)
        limit = self.pick([2, 5, 9, 60, 150, 1100])
        operator = self.pick(["===", "===", ">", "%"])
        return [f"if (++{counter} {operator} {limit}) {name} = ", self.expr(2), ";"]

    def try_(self):
        error = self.name("e")
        parts = ["try ", self.body(self.random.randint(1, 3))]
        has_catch = self.chance(0.8)
        if has_catch:
            self.f.vars.append(error)
            parts += [f" catch ({error}) ", self.body(self.random.randint(1, 2))]
            self.f.vars.remove(error)
        if not has_catch or self.chance(0.3):
            parts += [" finally ", self.body(1)]
        if self.chance(0.5):
            throw = ["text", "if (", self.expr(2), ") throw ", self.expr(1), ";"]
            parts[1][2].append(throw)
        return parts

    def switch(self):
        parts = ["switch (", self.expr(2), ") {\n"]
        for _ in range(self.random.randint(1, 3)):
            parts += ["case ", self.constant(), ": ", self.body(1)]
            parts += [" break;\n" if self.chance(0.7) else "\n"]
        return parts + ["default: ", self.body(1), "\n}"]

    def destructure(self):
        a, b = self.name("v"), self.name("v")
        source = self.expr(2)
        self.f.vars += [a, b]
        if self.chance(0.5):
            return [f"let {{ {self.pick(KEYS)}: {a} = ", self.constant(), f", {self.pick(KEYS)}: "
                    f"{b} }} = Object(", source, ");"]
        return [f"let [{a}, {b} = ", self.constant(), "] = [", source, "];"]

    def jump(self):
        if not self.f.labels:
            return self.assign()
        label = self.pick(self.f.labels)
        word = self.pick(["break", "continue"])
        return ["if (", self.expr(2), f") {word}{self.pick(['', ' ' + label])};"]

    def loop(self):
        f = self.f
        label = self.name("l")
        i = self.name("i")
        hot = f.loops == 0 and self.chance(self.hotness)
        rounds = self.pick([1300, 2500] if hot else [3, 10, 20, 40])
        f.loops += 1
        f.labels.append(label)
        count = self.random.randint(1, 5)
        kind = self.random.random()
        if kind < 0.6:
            step = self.pick([f"{i}++", f"{i}++", f"{i} += 2"])
            start, end = "0", rounds
            if self.chance(0.15):
                # Leaves the range of int32 on the way.
                start, end = str(2**31 - rounds // 2), 2**31 + rounds // 2
            f.consts.append(i)
            parts = [f"{label}: for (let {i} = {start}; {i} < {end}; {step}) ", self.body(count)]
        elif kind < 0.75:
            parts = [f"let {i} = 0;\n{label}: while ({i}++ < {rounds}) ", self.body(count)]
        elif kind < 0.92:
            size = self.pick([5, 20])
            item = self.pick([f"{i} of Array({size}).fill(", f"{i} of ["])
            close = ")" if "fill" in item else "]"
            parts = [f"{label}: for (let ", item, self.expr(1), close, ") "]
            f.consts.append(i)
            parts.append(self.body(count))
        else:
            parts = [f"{label}: for (let {i} in Object(", self.expr(2), ")) "]
            f.consts.append(i)
            parts.append(self.body(count))
        if i in f.consts:
            f.consts.remove(i)
        f.labels.pop()
        f.loops -= 1
        return parts

    def mutate_world(self):
        """Changes what compiled code relies on, from the middle of it."""
        counter = self.name("k")
        self.counters.append(counter)
        limit = self.pick([3, 40, 1050])
        options = [
            [f"Object.prototype.{self.pick(KEYS)} = ", self.constant(), ";"],
            ["Object.defineProperty(Object(", self.variable(), f"), '{self.pick(KEYS)}', ",
             "{ get() { return ", self.constant(), "; }, set(v) { out('set', v); }, ",
             "configurable: true });"],
            ["Object.freeze(", self.variable(), ");"],
            ["delete Object(", self.variable(), f").{self.pick(KEYS)};"],
            ["Array.prototype[3] = ", self.constant(), ";"],
        ]
        if self.classes:
            name, methods, _ = self.pick(self.classes)
            if methods:
                method, _ = self.pick(methods)
                options += [[f"{name}.prototype.{method} = function (p) {{ return ",
                             self.pick(["p", "this", "1.5", "'m'"]), "; };"]] * 3
        return [f"if (++{counter} === {limit}) try {{ ", *self.pick(options), " } catch { }"]

    # Functions

    def function(self):
        name = self.name("f")
        params = [self.name("p") for _ in range(self.random.randint(0, 4))]
        kind = self.random.random()
        f = self.f = Function(params)
        f.budget = self.random.randint(0, 9)
        head = ", ".join(p + (" = " + self.pick(INTS) if self.chance(0.08) else "") for p in params)
        if kind < 0.35:
            # Small enough to become a part of its callers.
            f.budget = 0
            f.loops = 9
            parts = [f"function {name}({head}) {{ return ", self.expr(3), "; }"]
        elif kind < 0.6:
            parts = self.recursive(name, params)
        elif kind < 0.65:
            f.is_generator = bool(params)
            star = "*" if f.is_generator else ""
            inner = self.name("g")
            parts = [f"function{star} {inner}({head}) ", self.body(3), "\n",
                     f"function {name}(...args) {{ let r = 0, n = 0; if (--fuel < 0) return 1; ",
                     f"for (let v of {inner}(...args)) if (n++ > 20) break; else r = v; "
                     "return r; }" if star else f"return {inner}(...args); }}"]
        else:
            # A function with default values cannot be strict on its own.
            strict = "'use strict';\n" if self.chance(0.5) and "=" not in head else ""
            uses = "arguments.length" if self.chance(0.1) else ""
            parts = [f"function {name}({head}) {{\n{strict}if (--fuel < 0) return 1;\n",
                     self.block(self.random.randint(2, 6)), "\nreturn ",
                     f"{uses} + " if uses else "", self.expr(2), ";\n}"]
        self.f = self.top
        self.functions.append((name, len(params)))
        return ["text", *parts]

    def recursive(self, name, params):
        """Calls itself with a smaller first argument, like `fib` or a walk through a tree."""
        f = self.f
        if not params:
            params.append(self.name("p"))
            f.vars.append(params[0])
        n, rest = params[0], params[1:]
        f.vars.remove(n)
        f.consts.append(n)
        f.loops = 9
        f.budget = self.random.randint(0, 4)
        calls = []
        for _ in range(self.random.randint(1, 2)):
            parts = [f"{name}({n} - {self.pick([1, 1, 2])}"]
            for _ in rest:
                parts += [", ", self.expr(1)]
            calls.append(["expr", self.leaf(), *parts, ")"])
        use = self.pick([[" + "], [" - "], [", "], [" | "], [" < "]])
        parts = [f"function {name}({', '.join(params)}) {{\n",
                 f"if (!({n} > 0 && {n} < 14)) return ", self.expr(1), ";\n",
                 "if (--fuel < 0) return 2;\n" if len(calls) > 1 else "",
                 self.block(self.random.randint(0, 3)), "\nreturn cut((", calls[0]]
        if len(calls) > 1:
            parts += [*use, calls[1]]
        return parts + [")", self.pick(["", f" + {n}", " + 0.5"]), ");\n}"]

    def class_(self):
        name = self.name("C")
        parent = self.pick(self.classes)[0] if self.classes and self.chance(0.5) else None
        params = [self.name("p") for _ in range(2)]
        parts = [f"class {name}" + (f" extends {parent}" if parent else "") + " {\n"]
        private = self.chance(0.3)
        if private:
            parts += ["#q = ", self.constant(), ";\n"]
        elif self.chance(0.2):
            parts += [f"{self.pick(KEYS)} = ", self.constant(), ";\n"]
        self.f = Function(params)
        parts += [f"constructor({', '.join(params)}) {{\n"]
        if parent:
            parts += ["super(", self.expr(1), ", ", self.expr(1), ");\n"]
        body = ["block"]
        for key in self.random.sample(KEYS, self.random.randint(1, 4)):
            body.append(["text", f"this.{key} = ", self.expr(1), ";"])
        parts += [body, "\n}\n"]
        methods = []
        for _ in range(self.random.randint(1, 3)):
            method = self.pick(["m", "n", "o"])
            args = [self.name("p") for _ in range(self.random.randint(0, 2))]
            self.f = f = Function(args, is_method=True)
            f.loops = 9
            f.budget = 2
            extra = "this.#q" if private and self.chance(0.6) else \
                f"this.{self.pick(KEYS)}" if self.chance(0.7) else "1"
            if private and self.chance(0.5):
                extra = "(this.#q = cut(this.#q + 1))"
            if parent and self.chance(0.4):
                extra += f" + super.{self.pick(['m', 'n', 'o'])}?.(1)"
            parts += [f"{method}({', '.join(args)}) {{\n", self.block(self.random.randint(0, 2)),
                      f"\nreturn cut({extra} + ", self.expr(2), ");\n}\n"]
            methods.append((method, len(args)))
        if self.chance(0.3):
            parts += [f"get {self.pick(KEYS)}() {{ return ", self.constant(), "; }\n",
                      f"set {self.pick(KEYS)}(v) {{ this.z = v; }}\n"]
        self.f = self.top
        self.classes.append((name, methods, 2))
        return ["text", *parts, "}"]

    def program(self):
        self.counters = []
        self.hotness = self.pick([0, 0.2, 0.5])
        # Most programs mostly work with small numbers, as compilers give up on the others.
        self.oddness = self.pick([0.05, 0.05, 0.2, 1])
        self.top = self.f = Function([])
        parts = ["block"]
        for _ in range(self.random.randint(2, 6)):
            parts.append(self.class_() if self.chance(0.25) else self.function())
        # Calls the functions often enough to compile them, with arguments that change.
        for name, params in self.functions:
            rounds = self.pick([3, 30, 150, 400])
            usual = [self.pick(["i", "i % 7", self.pick(INTS), "i * 0.5", "{ a: i, b: 1 }",
                                "[i, 2, 3]", "{ b: 1, a: i }"]) for _ in range(params)]
            odd = [self.constant() for _ in range(params)]
            at = self.pick([2, 50, rounds - 2])
            body = [f"let r = i === {at} ? {name}({', '.join(odd)}) : {name}({', '.join(usual)});",
                    " if (i < 3 || i % 50 < 2 || r !== r) out(r);"]
            parts.append(["text", f"fuel = 3000;\nfor (let i = 0; i < {rounds}; i++) ",
                          "try { ", *body, " } catch (e) { out('caught', e); }"])
        self.f.budget = 12
        self.top = None
        self.f.vars = []
        main = ["block"] + [self.statement_at_top() for _ in range(self.random.randint(2, 6))]
        parts.append(["text", "fuel = 3000;\ntry {\n", main, "\n} catch (e) { out('thrown', e); }"])
        counters = ["text", *(f"let {name} = 0;\n" for name in self.counters)]
        return ["text", PRELUDE, counters, parts, "\n", EPILOGUE]

    def statement_at_top(self):
        self.top = self.f
        statement = self.statement()
        return ["text", statement, *(f"\nout({name});" for name in self.f.vars[-3:])]


class Typed(Generator):
    """Writes code that a compiler can do a lot with: loops over numbers, arrays and objects of
    a few shapes. Several names lead to the same object, so that keeping what is in memory in a
    register for too long shows. Now and then something has another type than before.
    """

    ARRAYS = ["A", "B"]
    OBJECTS = ["o", "p", "q"]
    FIELDS = ["a", "b", "c"]

    def number(self, depth=2):
        n = lambda: self.number(depth - 1)
        simpler = self.pick(self.numbers) if self.numbers else "1"
        if depth <= 0 or self.chance(0.15):
            kind = self.random.random()
            if kind < 0.6:
                return simpler
            if kind < 0.7:
                return f"{self.pick(self.OBJECTS)}.{self.pick(self.FIELDS)}"
            return self.pick(INTS[:6]) if kind < 0.95 else self.pick(NUMBERS)
        options = [
            (10, lambda: ["(", n(), f" {self.pick(['+', '+', '-', '*'])} ", n(), ")"]),
            (3, lambda: ["(", n(), f" {self.pick(['/', '%'])} ", n(), ")"]),
            (5, lambda: ["(", n(), f" {self.pick(['&', '|', '^', '<<', '>>', '>>>'])} ", n(), ")"]),
            (3, lambda: [self.pick(["(-", "(~", "(+"]), n(), ")"]),
            (6, lambda: [f"{self.pick(self.OBJECTS)}.{self.pick(self.FIELDS)}"]),
            (6, lambda: [f"{self.pick(self.ARRAYS)}[", n(), " & 7]"]),
            (3, lambda: ["(", self.test(depth - 1), " ? ", n(), " : ", n(), ")"]),
            (2, lambda: [f"Math.{self.pick(['abs', 'floor', 'sqrt', 'trunc', 'ceil'])}(", n(), ")"]),
            (2, lambda: [f"Math.{self.pick(['max', 'min'])}(", n(), ", ", n(), ")"]),
            (1, lambda: [f"{self.pick(self.ARRAYS)}.length"]),
            (2, lambda: [f"{self.pick(self.OBJECTS)}.m(", n(), ")"]),
        ]
        if self.functions:
            options.append((7, lambda: self.call_number(depth)))
        weights = [weight for weight, _ in options]
        choice = self.random.choices([option for _, option in options], weights)[0]
        return ["expr", simpler, *choice()]

    def call_number(self, depth):
        name, params = self.pick(self.functions)
        parts = [f"{name}("]
        for at in range(params):
            parts += [", " if at else "", self.number(depth - 1)]
        return parts + [")"]

    def test(self, depth=1):
        return ["expr", "true", "(", self.number(depth), f" {self.pick(COMPARE)} ",
                self.number(depth), ")"]

    def block(self, count):
        numbers = list(self.numbers)
        block = ["block"] + [self.step() for _ in range(count)]
        self.numbers = numbers
        return block

    def step(self):
        options = [
            (14, lambda: [f"{self.pick(self.writable)} = ", self.number(3), ";"]),
            (4, lambda: [f"{self.pick(self.writable)}{self.pick(['++', '--'])};"]),
            (5, lambda: [f"{self.pick(self.writable)} {self.pick(['+=', '-=', '|=', '*='])} ",
                         self.number(2), ";"]),
            (8, lambda: [f"{self.pick(self.OBJECTS)}.{self.pick(self.FIELDS)} = ",
                         self.number(2), ";"]),
            (8, lambda: [f"{self.pick(self.ARRAYS)}[", self.number(1), " & 7] = ",
                         self.number(2), ";"]),
            (3, self.local),
            (2, lambda: self.alias()),
            (2, self.odd),
        ]
        if self.nesting < 3:
            options += [(6, self.branch), (2, self.catch), (3, self.inner)]
        if self.in_loop:
            options += [(1, lambda: ["if (", self.test(), f") {self.pick(['break', 'continue'])};"])]
        weights = [weight for weight, _ in options]
        choice = self.random.choices([option for _, option in options], weights)[0]
        return ["text", *choice()]

    def nested(self, count):
        self.nesting += 1
        block = self.body(count)
        self.nesting -= 1
        return block

    def local(self):
        value = self.number(2)
        name = self.name("t")
        self.numbers.append(name)
        return [f"let {name} = ", value, ";"]

    def alias(self):
        if self.chance(0.3):
            return ["[A, B] = [B, A];"]
        a, b = self.pick(self.OBJECTS), self.pick(self.OBJECTS)
        new = [["{ a: ", self.number(1), ", b: 2, c: 0.5, m }"], ["new K(", self.number(1), ")"],
               ["{ c: 1, b: 2, a: ", self.number(1), ", m }"], [b], [b]]
        return [f"{a} = ", *self.pick(new), ";"]

    def odd(self):
        """Something that a compiler does not expect, but only in one round."""
        counter = self.name("k")
        self.counters.append(counter)
        limit = self.pick([4, 11, 60, 900, 1200, 1500])
        value = self.pick(NUMBERS + ["'5'", "undefined", "null", "true"])
        place = self.pick([*self.writable, f"{self.pick(self.OBJECTS)}.{self.pick(self.FIELDS)}",
                           f"{self.pick(self.ARRAYS)}[2]"])
        change = self.pick([f"{place} = {value}", f"{place} = {value}", f"{place} = {value}",
                            "K.prototype.m = m", "delete A[3]", "A.length = 5",
                            f"{self.pick(self.OBJECTS)}.z = 1", "g = 1.5", "Object.freeze(p)",
                            "Object.defineProperty(q, 'b', { get() { x = 1; return 2; } })"])
        return [f"if (++{counter} === {limit}) {{ {change}; }}"]

    def branch(self):
        parts = ["if (", self.test(), ") ", self.nested(self.random.randint(1, 3))]
        if self.chance(0.5):
            parts += [" else ", self.nested(self.random.randint(1, 2))]
        return parts

    def catch(self):
        body = self.nested(self.random.randint(1, 3))
        body[2].append(["text", "if (", self.test(), ") throw ", self.number(1), ";"])
        self.numbers.append("e")
        handler = self.nested(self.random.randint(1, 2))
        self.numbers.remove("e")
        return ["try ", body, " catch (e) ", handler]

    def inner(self):
        i = self.name("i")
        self.numbers.append(i)
        outside, self.in_loop = self.in_loop, True
        if self.chance(0.7):
            head = f"for (let {i} = 0; {i} < {self.pick([2, 5, 9])}; {i}++) "
        else:
            head = f"for (let {i} of {self.pick(self.ARRAYS)}) "
        body = self.nested(self.random.randint(1, 3))
        self.in_loop = outside
        self.numbers.remove(i)
        return [head, body]

    def helper(self):
        name = self.name("f")
        params = [self.name("p") for _ in range(self.random.randint(1, 3))]
        old = self.numbers, self.writable, self.in_loop
        self.numbers, self.writable, self.in_loop = [*params, "g"], list(params), False
        head = f"function {name}({', '.join(params)}) {{ "
        kind = self.random.random()
        if kind < 0.45:
            self.nesting = 3
            parts = [head, self.block(self.random.randint(0, 2)), " return ", self.number(3), "; }"]
        elif kind < 0.65:
            # Recursion, with values that have to survive the calls.
            n = params[0]
            self.nesting = 2
            self.writable = params[1:] or ["g"]
            rest = "".join(f", {self.pick(params)}" for _ in params[1:])
            calls = [f"{name}(({n} & 7) - {step}{rest})" for step in (1, 2)]
            parts = [head, f"if (!({n} > 0)) return ", self.number(1), "; ",
                     self.block(self.random.randint(0, 2)), " let r = ", calls[0], "; ",
                     self.block(self.random.randint(0, 1)),
                     f" return r {self.pick(['+', '-', '^', '*'])} ", calls[1], " + ",
                     self.number(1), "; }"]
        else:
            self.nesting = 1
            self.numbers.append("s")
            self.writable.append("s")
            parts = [head, "let s = 0; ", self.block(self.random.randint(2, 6)), " return s + ",
                     self.number(2), "; }"]
        self.numbers, self.writable, self.in_loop = old
        self.functions.append((name, len(params)))
        return ["text", *parts]

    def program(self):
        self.counters = []
        self.nesting = 0
        self.in_loop = False
        self.numbers = []
        self.writable = []
        parts = ["block", "let g = 3, x = 1;", "let A = [1, 2, 3, 4, 5, 6, 7, 8], "
                 "B = [0.5, 1, -1, 2, 2.5, 3, 3.5, 4];",
                 "class K { constructor(v) { this.a = v; this.b = 1; this.c = 2; } "
                 "m(v) { return this.a + v; } }",
                 "function m(v) { return this.b - v; }",
                 "let o = { a: 1, b: 2, c: 3, m }, p = { a: 1, b: 2, c: 3, m }, q = new K(4);"]
        parts += [self.helper() for _ in range(self.random.randint(0, 4))]
        mains = []
        for _ in range(self.random.randint(1, 3)):
            name = self.name("main")
            self.nesting = 0
            self.numbers = ["x", "y", "z", "i", "g", "n"]
            self.writable = ["x", "y", "z", "g"]
            self.in_loop = True
            rounds = self.pick([20, 60, 300, 1400, 2500])
            start = self.pick(["0", "0", "0", "2147483640", "-5", "0.5"])
            body = self.body(self.random.randint(2, 7))
            end = "out(x, y, z, g, A, B, o, p, q);"
            parts.append(["text", f"function {name}(n) {{\nlet x = {self.pick(INTS[:6])}, "
                          f"y = {self.pick(NUMBERS)}, z = 0;\nfor (let i = {start}, c = 0; "
                          f"c < {rounds}; i++, c++) ", body, "\n", end, "\nreturn x; }"])
            mains.append(name)
        for name in mains:
            times = self.pick([1, 2, 5])
            parts.append(["text", f"for (let j = 0; j < {times}; j++) try {{ out({name}(j)); }} "
                          "catch (e) { out('caught', e); }"])
        counters = ["text", *(f"let {name} = 0;\n" for name in self.counters)]
        return ["text", PRELUDE, counters, parts, "\n", EPILOGUE]


def program(seed):
    return (Generator if seed % 3 == 0 else Typed)(seed).program()


if __name__ == "__main__":
    import sys
    print(text(program(int(sys.argv[1]))), end="")
