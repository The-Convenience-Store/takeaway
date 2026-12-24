"""Check source lengths against the original ceiling and the current merge base."""

import argparse
import importlib
import json
import os
import subprocess
from collections import defaultdict
from functools import cache
from pathlib import Path

from tree_sitter import Language, Parser

BASELINE = Path(".github/scripts/lengths.json")
FILE_LIMIT = 2000
FUNCTION_LIMIT = 200
GRAMMARS = {
    ".rs": "rust", ".swift": "swift", ".ts": "typescript", ".tsx": "tsx",
    ".js": "javascript", ".mjs": "javascript", ".cjs": "javascript",
    ".py": "python", ".sh": "bash", ".m": "objc", ".h": "objc",
}
FUNCTIONS = {
    "function_item", "closure_expression", "function_declaration",
    "function_definition", "function_expression", "method_definition",
    "arrow_function", "generator_function", "generator_function_declaration",
    "lambda_literal", "init_declaration", "deinit_declaration",
}


@cache
def parser(grammar):
    module = "typescript" if grammar == "tsx" else grammar
    binding = importlib.import_module("tree_sitter_" + module)
    getter = "language_" + grammar if module == "typescript" else "language"
    return Parser(Language(getattr(binding, getter)()))


def label(node):
    if node.type == "impl_item":
        return node.text.split(b"{", 1)[0].decode().strip()
    # Give test suites their own budgets even when all use anonymous callbacks.
    if node.type == "arrow_function" and node.parent.type == "arguments":
        first = node.parent.named_children[0]
        if first.type == "string":
            return first.text.decode()
    name = node.child_by_field_name("name")
    if name is None and node.parent and node.type in FUNCTIONS:
        name = node.parent.child_by_field_name("name")
    if name is not None:
        return name.text.decode()
    return "<" + node.type + ">"


def functions(root):
    # Follow only subtrees large enough to contain an oversized function.
    stack = [(root, ())]
    while stack:
        node, scope = stack.pop()
        length = node.end_point.row - node.start_point.row + 1
        if length <= FUNCTION_LIMIT:
            continue
        if node.type in FUNCTIONS:
            scope += (label(node),)
            yield "::".join(scope), length
        elif node.type in {"impl_item", "mod_item", "class_declaration", "class_definition", "trait_item"}:
            scope += (label(node),)
        stack.extend((child, scope) for child in node.named_children)


def measure(path, data):
    size = data.count(b"\n") + int(bool(data) and not data.endswith(b"\n"))
    result = defaultdict(list)
    if size > FILE_LIMIT:
        result["<file>"].append(size)
    if size > FUNCTION_LIMIT:
        tree = parser(GRAMMARS[path.suffix]).parse(data)
        for name, lines in functions(tree.root_node):
            result[name].append(lines)
    # Overloads and callbacks with the same owner have separate ceilings.
    return {key: sorted(values, reverse=True) for key, values in result.items()}


def git(*args):
    return subprocess.check_output(["git", *args])


def snapshot():
    result = {}
    for name in git("ls-files", "-z").split(b"\0"):
        path = Path(name.decode(errors="surrogateescape"))
        if path.suffix in GRAMMARS and not path.is_symlink():
            sizes = measure(path, path.read_bytes())
            if sizes:
                result[str(path)] = sizes
    return result


def growth(current, reference):
    for path, entries in current.items():
        for key, sizes in entries.items():
            old = reference.get(path, {}).get(key, [])
            limit = FILE_LIMIT if key == "<file>" else FUNCTION_LIMIT
            for index, lines in enumerate(sizes):
                ceiling = old[index] if index < len(old) else limit
                if lines > ceiling:
                    yield f"{path} {key} grew to {lines} lines (limit {ceiling})"


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--base", help="Compare against this commit as well as the recorded limits")
    args = cli.parse_args()
    current = snapshot()
    caps = json.loads(BASELINE.read_text())
    errors = set(growth(current, caps))
    # On a main push, skip the base comparison.
    base_arg = args.base
    if os.getenv("GITHUB_EVENT_NAME") == "push" and os.getenv("GITHUB_REF") == "refs/heads/main":
        base_arg = None
    if base_arg and base_arg.strip("0"):
        # A reduction on a previous PR is permanent, even without baseline edits.
        try:
            base = git("rev-parse", "--verify", "--end-of-options", base_arg + "^{commit}").decode().strip()
        except subprocess.CalledProcessError:
            # A force-push leaves the old tip unreachable. The recorded limits still apply.
            print(f"Base {base_arg} is not in this clone; checked against the recorded limits only")
            base = None
        previous = {}
        for path in current if base else ():
            if git("ls-tree", base, "--", ":(literal)" + path):
                previous[path] = measure(Path(path), git("show", f"{base}:{path}"))
        errors.update(growth(current, previous))
    if errors:
        raise SystemExit("\n".join(sorted(errors)))
    print(f"Source length limits passed ({len(current)} files with exceptions)")


if __name__ == "__main__":
    main()
