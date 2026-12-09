#!/usr/bin/env python3
"""Writes THIRD_PARTY_LICENSES.md: every Rust crate and Swift package that ships in the Mac app
and CLI, grouped by licence, with copyright lines, NOTICE files and each licence text once.

Works offline from local data only:
  - `cargo metadata --offline --filter-platform aarch64-apple-darwin` for the root workspace and
    apps/desktop-gpui, following normal (non-dev, non-build) dependency edges from the members;
  - the crate sources cargo already has on disk;
  - SwiftPM checkouts of crates/transcribe-soniqo/swift-lib, passed with --swift-checkouts (the
    `checkouts` folder SwiftPM made under the cargo target dir). Without it, Swift packages are
    listed from Package.resolved as unverified.

Usage: python3 scripts/third-party-licenses.py [--swift-checkouts DIR] [--check]
"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "THIRD_PARTY_LICENSES.md")
TARGET = "aarch64-apple-darwin"
WORKSPACES = [ROOT, os.path.join(ROOT, "apps/desktop-gpui")]
SWIFT_RESOLVED = [
    "crates/transcribe-soniqo/swift-lib/Package.resolved",
    "crates/dictation-ui-macos/swift-lib/Package.resolved",
    "crates/notification-macos/swift-lib/Package.resolved",
    "crates/tcc/swift-lib/Package.resolved",
    "crates/transcribe-speechanalyzer/swift-lib/Package.resolved",
    "apps/desktop-gpui/swift/local-llm-swift/Package.resolved",
]

# Where a package offers a choice, Takeaway takes the first of these it allows.
PREFERENCE = [
    "MIT",
    "Apache-2.0",
    "BSD-3-Clause",
    "BSD-2-Clause",
    "ISC",
    "Zlib",
    "0BSD",
    "MIT-0",
    "Unlicense",
    "CC0-1.0",
    "BSL-1.0",
    "Unicode-3.0",
    "Apache-2.0 WITH LLVM-exception",
    "zlib-acknowledgement",
    "CDLA-Permissive-2.0",
    "MPL-2.0",
    "LGPL-3.0",
]
LICENSE_FILE = re.compile(r"^(licen[cs]e|copying|copyright|notice|unlicense|ofl)", re.I)
VERBATIM_FILE = re.compile(r"^(notice|copyright)", re.I)
SKIP_PARTS = {
    ".git",
    "target",
    "tests",
    "Tests",
    "test",
    "test_data",
    "testdata",
    "benches",
    "examples",
    ".github",
    "debian",
    "scripts",
    "CodeGeneration",
    "docs",
    "fuzz",
}
CODE_EXT = (".rs", ".swift", ".yml", ".yaml", ".toml", ".py", ".c", ".h", ".json")
BOILERPLATE = (
    "[yyyy]",
    "[year]",
    "<year>",
    "{yyyy}",
    "{year}",
    "copyright owner",
    "copyright holder",
    "copyright notice",
    "copyright license",
    "copyright and license",
    "copyright statement",
    "copyright law",
    "copyright and related",
    "copyright (c) <",
    "and permission notice",
    '"copyright"',
    "copyright line",
    "free software foundation",
)
# "Copyright 2020 X", "Copyright (c) X", "© X" or "(c) 2020 X"; not clause letters like "(c) You must".
COPYRIGHT_LINE = re.compile(r"^\W{0,4}(copyrights?\b\s*\S|©\s*\S|\(c\)\s*\d)", re.I)
EMAIL = re.compile(r"\s*<[^>]*@[^>]*>")


# ---- SPDX expressions ------------------------------------------------------------------------


def tokens(expr):
    expr = expr.replace("/", " OR ")
    return re.findall(r"\(|\)|[^\s()]+", expr)


def parse(expr):
    """A tiny SPDX parser: returns nested ('AND'|'OR', [children]) or an id string."""
    toks = tokens(expr)
    pos = 0

    def atom():
        nonlocal pos
        if toks[pos] == "(":
            pos += 1
            node = disj()
            pos += 1  # ')'
            return node
        name = toks[pos]
        pos += 1
        if pos < len(toks) and toks[pos] == "WITH":
            name = f"{name} WITH {toks[pos + 1]}"
            pos += 2
        return name

    def conj():
        nonlocal pos
        parts = [atom()]
        while pos < len(toks) and toks[pos] == "AND":
            pos += 1
            parts.append(atom())
        return parts[0] if len(parts) == 1 else ("AND", parts)

    def disj():
        nonlocal pos
        parts = [conj()]
        while pos < len(toks) and toks[pos] == "OR":
            pos += 1
            parts.append(conj())
        return parts[0] if len(parts) == 1 else ("OR", parts)

    return disj()


def rank(lic):
    return PREFERENCE.index(lic) if lic in PREFERENCE else len(PREFERENCE)


def choose(node):
    """The set of licences Takeaway relies on for one expression."""
    if isinstance(node, str):
        return {node}
    op, parts = node
    if op == "AND":
        return set().union(*(choose(p) for p in parts))
    options = [choose(p) for p in parts]
    return min(options, key=lambda s: (max(rank(x) for x in s), len(s)))


def chosen_key(expr):
    return " AND ".join(sorted(choose(parse(expr)), key=rank))


assert chosen_key("MIT OR Apache-2.0") == "MIT"
assert chosen_key("Apache-2.0/MIT") == "MIT"
assert chosen_key("(MIT OR Apache-2.0) AND Unicode-3.0") == "MIT AND Unicode-3.0"
assert chosen_key("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT") == "MIT"
assert chosen_key("ISC AND (Apache-2.0 OR ISC)") == "Apache-2.0 AND ISC"
assert chosen_key("Apache-2.0 AND ISC") == "Apache-2.0 AND ISC"
assert chosen_key("LGPL-3.0") == "LGPL-3.0"


# ---- reading licence files -------------------------------------------------------------------


def read(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read().replace("\r\n", "\n").strip("\n")


def top_files(root):
    if not os.path.isdir(root):
        return []
    return sorted(
        os.path.join(root, f)
        for f in os.listdir(root)
        if LICENSE_FILE.match(f)
        and os.path.isfile(os.path.join(root, f))
        and not f.endswith(CODE_EXT)
    )


def nested_files(root):
    found = []
    for dp, dn, fn in os.walk(root):
        dn[:] = sorted(d for d in dn if d not in SKIP_PARTS)
        if dp == root:
            continue
        found += [
            os.path.join(dp, f)
            for f in sorted(fn)
            if LICENSE_FILE.match(f) and not f.endswith(CODE_EXT)
        ]
    return found


def copyright_lines(text):
    out = []
    for line in text.splitlines():
        s = line.strip()
        if (
            COPYRIGHT_LINE.match(s)
            and not s.endswith(":")
            and not any(b in s.lower() for b in BOILERPLATE)
        ):
            out.append(re.sub(r"\s+", " ", s))
    return out


def licence_root(pkg):
    """The crate folder, or for git crates without their own files, the nearest parent with some."""
    root = os.path.dirname(pkg["manifest_path"])
    if pkg["source"].startswith("git+"):
        probe = root
        for _ in range(3):
            if (
                top_files(probe)
                or os.path.basename(os.path.dirname(probe)) == "checkouts"
            ):
                break
            probe = os.path.dirname(probe)
        if top_files(probe):
            return probe, root
    return root, root


# ---- collecting ------------------------------------------------------------------------------


def shipped_crates():
    crates = {}
    for ws in WORKSPACES:
        meta = json.loads(
            subprocess.check_output(
                [
                    "cargo",
                    "metadata",
                    "--offline",
                    "--format-version",
                    "1",
                    "--filter-platform",
                    TARGET,
                ],
                cwd=ws,
            )
        )
        pkgs = {p["id"]: p for p in meta["packages"]}
        nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
        seen, stack = set(), list(meta["workspace_members"])
        while stack:
            i = stack.pop()
            if i in seen:
                continue
            seen.add(i)
            for dep in nodes[i]["deps"]:
                if any(k["kind"] is None for k in dep["dep_kinds"]):
                    stack.append(dep["pkg"])
        for i in seen:
            p = pkgs[i]
            if p["source"]:
                crates[(p["name"], p["version"])] = p
    return sorted(crates.values(), key=lambda p: (p["name"].lower(), p["version"]))


def swift_packages(checkouts):
    pins = {}
    for rel in SWIFT_RESOLVED:
        path = os.path.join(ROOT, rel)
        if os.path.exists(path):
            for pin in json.load(open(path))["pins"]:
                state = pin["state"]
                pins[pin["identity"]] = (
                    pin["location"],
                    state.get("version") or state["revision"][:12],
                )
    dirs = {}
    if checkouts and os.path.isdir(checkouts):
        dirs = {d.lower(): os.path.join(checkouts, d) for d in os.listdir(checkouts)}
    return [
        (ident, url, ver, dirs.get(ident.lower()))
        for ident, (url, ver) in sorted(pins.items())
    ]


def detect(text):
    t = " ".join(text.split())
    checks = [
        ("UNICODE LICENSE V3", "Unicode-3.0"),
        ("Mozilla Public License Version 2.0", "MPL-2.0"),
        ("GNU LESSER GENERAL PUBLIC LICENSE Version 3", "LGPL-3.0"),
        (
            "Community Data License Agreement - Permissive - Version 2.0",
            "CDLA-Permissive-2.0",
        ),
        ("Boost Software License - Version 1.0", "BSL-1.0"),
        ("CC0 1.0 Universal", "CC0-1.0"),
        ("free and unencumbered software released into the public domain", "Unlicense"),
        ("This software is provided 'as-is'", "Zlib"),
    ]
    for needle, lic in checks:
        if needle.lower() in t.lower():
            return lic
    if "Apache License" in t and "Version 2.0" in t:
        return "Apache-2.0"
    if "Permission is hereby granted, free of charge" in t:
        return "MIT" if "shall be included in all copies" in t else "MIT-0"
    if "Redistribution and use in source and binary forms" in t:
        return "BSD-3-Clause" if "Neither the name" in t else "BSD-2-Clause"
    if "Permission to use, copy, modify, and/or distribute" in t:
        return "ISC" if "provided that the above copyright notice" in t else "0BSD"
    return None


def fence(text):
    ticks = "```"
    while ticks in text:
        ticks += "`"
    return f"{ticks}text\n{text}\n{ticks}"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--swift-checkouts")
    ap.add_argument(
        "--check", action="store_true", help="fail if the file is out of date"
    )
    args = ap.parse_args()

    groups = {}  # chosen licence -> [entry lines]
    verbatim = {}  # sha -> (text, [labels])
    texts = {}  # spdx id -> {stripped text -> count}
    unverified = [
        "ONNX Runtime: `ort-sys` links a prebuilt static libonnxruntime fetched at build time. Its"
        " ThirdPartyNotices.txt ships with the ONNX Runtime release, not the crate, and was not"
        " available offline.",
        "Swift: every package resolved for the soniqo bridge is listed, including server and CLI"
        " packages that `speech-swift` declares but the app's targets may not link.",
    ]
    no_copyright = []

    def add_verbatim(text, label):
        key = hashlib.sha256(text.encode()).hexdigest()
        verbatim.setdefault(key, (text, []))[1].append(label)

    def learn_text(lic, text):
        if lic:
            body = "\n".join(
                l for l in text.splitlines() if not COPYRIGHT_LINE.match(l.strip())
            ).strip("\n")
            texts.setdefault(lic, {}).setdefault(body, 0)
            texts[lic][body] += 1

    def record(name, version, declared, files, nested, authors, prefix, repo=None):
        key = chosen_key(declared) if declared else "Unknown"
        holders = []
        single = len(key.split(" AND ")) == 1
        for path in files + nested:
            text = read(path)
            holders += copyright_lines(text)
            base = os.path.basename(path)
            rel = os.path.relpath(path, prefix)
            if VERBATIM_FILE.match(base) or path in nested or not single:
                add_verbatim(text, f"{name} {version}: {rel}")
            else:
                hint = next(
                    (
                        l
                        for l in PREFERENCE
                        if l.split()[0].upper().replace("-2.0", "") in base.upper()
                    ),
                    None,
                )
                ids = [i for i in choose(parse(declared))] if declared else []
                lic = detect(text) or (
                    ids[0] if len(ids) == 1 and len(files) == 1 else hint
                )
                learn_text(lic, text)
        holders = list(dict.fromkeys(holders))
        if not holders:
            people = [EMAIL.sub("", a).strip() for a in authors if a.strip()]
            if people:
                holders = [
                    f"Copyright the {name} authors ({', '.join(people)}), per its manifest"
                ]
            elif repo:
                holders = [
                    f"Copyright the {name} contributors; no copyright line published, see {repo}"
                ]
            else:
                no_copyright.append(f"{name} {version}")
        entry = (
            f"{name} {version} ({declared})" if declared != key else f"{name} {version}"
        )
        groups.setdefault(key, []).append((entry, holders))

    crates = shipped_crates()
    for p in crates:
        lroot, croot = licence_root(p)
        record(
            p["name"],
            p["version"],
            p["license"],
            top_files(lroot),
            nested_files(croot),
            p.get("authors") or [],
            lroot,
            p.get("repository"),
        )

    swift = swift_packages(args.swift_checkouts)
    swift_groups = {}
    for ident, url, ver, path in swift:
        if not path:
            unverified.append(
                f"Swift package {ident} {ver} ({url}): no local checkout, licence not read."
            )
            continue
        files = top_files(path)
        lics = sorted(
            {
                detect(read(f))
                for f in files
                if not VERBATIM_FILE.match(os.path.basename(f))
            }
            - {None},
            key=rank,
        )
        declared = " OR ".join(lics) if lics else None
        if not declared:
            unverified.append(
                f"Swift package {ident} {ver}: licence file not recognised, text included verbatim."
            )
            for f in files:
                add_verbatim(read(f), f"{ident} {ver}: {os.path.basename(f)}")
        record(ident, ver, declared or "", files, nested_files(path), [], path, url)
        # move the Swift entry into its own table
        k = chosen_key(declared) if declared else "Unknown"
        swift_groups.setdefault(k, []).append(groups[k].pop())
        if not groups[k]:
            del groups[k]

    lines = [
        "# Third-party licences",
        "",
        "Generated by `scripts/third-party-licenses.py`; do not edit by hand. It lists every Rust",
        f"crate and Swift package compiled into the Takeaway Mac app and CLI for `{TARGET}`, the",
        "licence Takeaway uses each one under, the copyright lines found in its licence files, every",
        "NOTICE file word for word, and each licence text once. Hand-written notes on models, fonts,",
        "icons, brand marks and ported code are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).",
        "",
        "Where a package offers a choice of licences, Takeaway takes the first it allows from this",
        "order: " + ", ".join(PREFERENCE) + ".",
        "",
        "## Summary",
        "",
        "| Licence | Rust crates | Swift packages |",
        "| --- | --- | --- |",
    ]
    for k in sorted(
        set(groups) | set(swift_groups), key=lambda k: (-len(groups.get(k, [])), k)
    ):
        lines.append(
            f"| {k} | {len(groups.get(k, []))} | {len(swift_groups.get(k, []))} |"
        )

    def emit(title, table):
        lines.extend(["", f"## {title}"])
        for k in sorted(table, key=lambda k: (-len(table[k]), k)):
            body = []
            for entry, holders in table[k]:
                body.append(entry)
                body += [f"    {h}" for h in holders]
            lines.extend(["", f"### {k} ({len(table[k])})", "", fence("\n".join(body))])

    emit("Rust crates", groups)
    emit(
        "Swift packages (crates/transcribe-soniqo and the other swift-lib bridges)",
        swift_groups,
    )

    lines.extend(
        [
            "",
            "## NOTICE files and other licence files, word for word",
            "",
            "NOTICE and COPYRIGHT files, the licence files of packages under more than one licence at",
            "once, and licence files of code bundled inside a package. Identical files appear once.",
        ]
    )
    for text, labels in sorted(verbatim.values(), key=lambda v: v[1][0].lower()):
        lines.extend(["", f"### {labels[0]}"])
        if len(labels) > 1:
            lines.extend(
                ["", "Same text in: " + "; ".join(f"`{l}`" for l in labels[1:]) + "."]
            )
        lines.extend(["", fence(text)])

    lines.extend(["", "## Licence texts"])
    used = set()
    for k in list(groups) + list(swift_groups):
        used |= set(k.split(" AND "))
    for lic in sorted(used, key=rank):
        lines.extend(["", f"### {lic}", ""])
        if lic == "LGPL-3.0":
            lines.extend(
                [
                    "The LGPL-3.0 adds permissions to the GNU GPL version 3, whose full text ships as",
                    "LICENSE-GPL-3.0.txt beside this file.",
                    "",
                ]
            )
        options = texts.get(lic)
        if options:
            full = {
                b: n
                for b, n in options.items()
                if lic != "Apache-2.0" or "TERMS AND CONDITIONS" in b
            }
            body = max((full or options).items(), key=lambda kv: (kv[1], len(kv[0])))[0]
            if lic in (
                "MIT",
                "BSD-2-Clause",
                "BSD-3-Clause",
                "ISC",
                "Zlib",
                "0BSD",
                "MIT-0",
            ):
                lines.extend(
                    [
                        "Each package above carries these terms with its own copyright line, listed with",
                        "the package.",
                        "",
                    ]
                )
            lines.append(fence(body))
        else:
            lines.append(
                "No copy of this text was found in the local sources. See https://spdx.org/licenses/"
                + lic.split()[0]
                + ".html."
            )
            unverified.append(f"Licence text for {lic} not found locally.")

    lines.extend(["", "## Unverified", ""])
    if no_copyright:
        unverified.append(
            "No copyright line or author published: " + ", ".join(no_copyright) + "."
        )
    lines.extend([f"- {u}" for u in unverified] or ["- Nothing."])
    out = "\n".join(lines) + "\n"
    # Copyright lines quote authors' emails, so the repo guard skips this file's body. The marker
    # is built in parts so this script doesn't mark itself.
    allow = "check-clean:allow"
    title, rest = out.split("\n", 1)
    out = (
        f"{title}\n\n<!-- {allow}-start: upstream copyright notices quote their authors' emails -->\n"
        f"{rest}\n<!-- {allow}-end -->\n"
    )

    if args.check:
        if not os.path.exists(OUT) or read(OUT) + "\n" != out:
            sys.exit(
                "THIRD_PARTY_LICENSES.md is out of date; run scripts/third-party-licenses.py"
            )
        return
    with open(OUT, "w", encoding="utf-8") as f:
        f.write(out)
    print(
        f"{len(crates)} crates, {len(swift)} Swift packages, {len(unverified)} unverified items"
    )


if __name__ == "__main__":
    main()
