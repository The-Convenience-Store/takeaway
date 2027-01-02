"""The crates that run on Linux instead of the Mac. One list, one rule, used by the workflow and the guard test."""
import pathlib
import re
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[2]
LIST = ROOT / ".github" / "ci-portable-crates.txt"
# Anything Apple-specific. A listed crate would pass on Linux while its Mac code never ran.
APPLE = re.compile(r'target_os\s*=\s*"(macos|ios|tvos|watchos|visionos)"|target_vendor\s*=\s*"apple"|swift[-_]rs|kind\s*=\s*"framework"', re.I)


def listed(path=LIST):
    return [l.strip() for l in path.read_text().splitlines() if l.strip() and not l.startswith("#")]


def workspace_crates(root=ROOT):
    """name -> directory, for every member of the root workspace."""
    manifest = tomllib.loads((root / "Cargo.toml").read_text())
    found = {}
    for pattern in manifest["workspace"]["members"]:
        for cargo in sorted(root.glob(pattern + "/Cargo.toml")):
            found[tomllib.loads(cargo.read_text())["package"]["name"]] = cargo.parent
    return found


def problems(root=ROOT, path=LIST):
    names = listed(path)
    out = []
    if names != sorted(set(names)):
        out.append("the list must be sorted with no repeats")
    crates = workspace_crates(root)
    for name in names:
        if name not in crates:
            out.append(f"{name} is not a crate in the root workspace")
            continue
        for f in sorted(crates[name].rglob("*")):
            if f.is_file() and (f.suffix in (".rs", ".toml", ".swift") or f.name == "build.rs") and "target" not in f.parts:
                hit = APPLE.search(f.read_text(errors="ignore"))
                if hit:
                    out.append(f"{name} has Apple-only code ({hit.group(0)!r} in {f.relative_to(root)}); take it off the list")
                    break
    return out


def ios_problems(root=ROOT, start="ios-core"):
    """GPL code or the LAME encoder reaching a phone app. Their licences don't fit the app stores.

    An optional dependency counts only when a feature on the way to it turns it on, as in Cargo.
    """
    dirs = {d.resolve(): name for name, d in workspace_crates(root).items()}
    shared = tomllib.loads((root / "Cargo.toml").read_text())["workspace"].get("dependencies", {})
    todo = [(d, start, {"default"}) for d, name in dirs.items() if name == start]
    if not todo:
        return [f"{start} is not a crate in the root workspace"]
    out, on = [], {}
    while todo:
        crate, route, wanted = todo.pop()
        first = crate not in on
        known = on.setdefault(crate, set())
        if not first and wanted <= known:
            continue
        if first:
            for f in sorted(crate.rglob("*")):
                if f.is_file() and "target" not in f.parts and "GPL-3.0-or-later" in f.read_text(errors="ignore"):
                    out.append(f"{route} brings GPL code into the phone app ({f.relative_to(root.resolve())})")
                    break
        manifest = tomllib.loads((crate / "Cargo.toml").read_text())
        table, queue = manifest.get("features", {}), list(wanted)
        while queue:
            feature = queue.pop()
            if feature not in known:
                known.add(feature)
                queue += table.get(feature, [])
        # Every target's table counts, so a crate only macOS needs is refused too: keep those out of the bridge.
        for deps in [manifest, *manifest.get("target", {}).values()]:
            for key, dep in deps.get("dependencies", {}).items():
                dep = dep if isinstance(dep, dict) else {}
                turned_on = {key, f"dep:{key}"} & known or any(f.startswith(f"{key}/") for f in known)
                if dep.get("optional") and not turned_on:
                    continue
                if key.startswith("mp3lame"):
                    out.append(f"{route} links LAME into the phone app")
                source = shared[key] if dep.get("workspace") else dep
                if not isinstance(source, dict) or "path" not in source:
                    continue
                path = ((root if dep.get("workspace") else crate) / source["path"]).resolve()
                asked = {*dep.get("features", []), *source.get("features", [])}
                asked |= {f.split("/", 1)[1] for f in known if f.startswith((f"{key}/", f"{key}?/"))}
                if source.get("default-features", True) and dep.get("default-features", True):
                    asked.add("default")
                todo.append((path, f"{route} -> {dirs.get(path, path.name)}", asked))
    for f in sorted((root / "apps/ios").rglob("*")):
        if f.is_file() and "GPL-3.0-or-later" in f.read_text(errors="ignore"):
            out.append(f"apps/ios holds GPL code ({f.relative_to(root)})")
    return out


if __name__ == "__main__":
    mode = sys.argv[1]
    if mode == "check":
        bad = problems() + ios_problems()
        print("\n".join(bad) or "ok")
        sys.exit(1 if bad else 0)
    flag = {"exclude": "--exclude", "package": "-p"}[mode]
    print(" ".join(f"{flag} {n}" for n in listed()))
