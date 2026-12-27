"""Makes the trees of `generate.py` smaller while a program still shows the same problem."""

import time


def nodes(tree, path=()):
    """Returns the paths to all lists in a tree, with the bigger ones first."""
    paths, open_ = [], [(tree, path)]
    while open_:
        following = []
        for node, path in open_:
            paths.append(path)
            following += [(part, (*path, at)) for at, part in enumerate(node)
                          if isinstance(part, list)]
        open_ = following
    return paths


def get(tree, path):
    for at in path:
        tree = tree[at]
    return tree


def replace(tree, path, new):
    """Returns a copy with something else at a path."""
    if not path:
        return new
    copy = list(tree)
    copy[path[0]] = replace(tree[path[0]], path[1:], new)
    return copy


def smaller(node):
    """Returns what could stand in for a node, starting with what is smallest."""
    if node[0] == "expr":
        yield node[1]
        yield "1"
        # A part instead of the whole.
        yield from (part for part in node[2:] if isinstance(part, list))
    elif node[0] == "block":
        count = len(node) - 1
        size = count
        while size:
            for start in range(1, count + 1, size):
                yield node[:start] + node[start + size:]
            size //= 2
        # The contents instead of the statement around them.
        for at, part in enumerate(node[1:], 1):
            if isinstance(part, list):
                for path in nodes(part)[1:]:
                    inner = get(part, path)
                    if inner[0] == "block":
                        yield node[:at] + inner[1:] + node[at + 1:]


def reduce(tree, is_same_problem, end):
    """Tries everything again and again until nothing helps or the time is over."""
    changed = True
    while changed:
        changed = False
        at = 0
        while at < len(paths := nodes(tree)):
            path = paths[at]
            node = get(tree, path)
            for new in smaller(node):
                if time.time() > end:
                    return tree
                candidate = replace(tree, path, new)
                if new != node and is_same_problem(candidate):
                    tree = candidate
                    changed = True
                    break
            else:
                at += 1
    return tree
