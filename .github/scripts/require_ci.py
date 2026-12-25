"""Only a completed full push run for this deployment revision can authorize release.

A main commit may also be released on the strength of staging's run, but only when its tree is byte for byte the
tree of a parent commit that passed there, in full or with its Mac lanes proven by its pull request on that same
tree. Everything else, and any doubt, needs main's own full run.
"""

import json
import os
import subprocess
import sys

# Include the underlying jobs so a green rollup with skipped native work is insufficient.
REQUIRED = {
    "changes", "api-checks", "repo-guard", "mac-native",
    "quick-crates", "quick-app", "rust-crates", "mac-app", "mac-checks", "takeaway-api",
    "crates-portable", "crates-windows", "crates-checks (test)", "crates-checks (clippy)", "app-checks (test)", "app-checks (clippy)",
}
# What main's own run must show when its heavy lanes were skipped because staging already proved the same tree:
# the history and secret scan really ran, and the four named checks passed.
# The gate and the checks run from the commit they judge, so the shortcut is refused whenever these paths changed
# since the last production release (the code that could weaken a check is then checked by a full run on main).
PROTECTED_PATHS = (".github", "tools/repo-guard")
MAIN_WHEN_IDENTICAL = {"changes", "identical", "repo-guard", "rust-crates", "mac-app", "mac-checks", "takeaway-api"}
# The Mac lanes a staging push may skip when the merged pull request already passed them on this very tree.
MAC = {"mac-native", "crates-checks (test)", "crates-checks (clippy)", "app-checks (test)", "app-checks (clippy)"}


def gh(path):
    return json.loads(subprocess.check_output(["gh", "api", f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}"]))


def api(path):
    return gh(f"actions/{path}")


def successful_jobs(run):
    result = api(f"runs/{run['id']}/jobs?filter=latest&per_page=100")
    # Fail closed if the run ever has more jobs than one page shows.
    if result["total_count"] > len(result["jobs"]):
        raise SystemExit(f"CI run {run['id']} has {result['total_count']} jobs; only {len(result['jobs'])} were read")
    return {job["name"] for job in result["jobs"] if job["conclusion"] == "success"}


def latest_push_run(branch, sha):
    runs = api(f"workflows/ci.yml/runs?event=push&branch={branch}&head_sha={sha}&per_page=1")
    # Never fall back to an older success while the latest attempt is red or pending.
    return next(iter(runs["workflow_runs"]), None)


def completed_ok(run, branch, sha):
    return bool(run) and (
        run["event"] == "push" and run["head_branch"] == branch and run["head_sha"] == sha
        and run["status"] == "completed" and run["conclusion"] == "success"
    )


def full_run(branch, sha):
    run = latest_push_run(branch, sha)
    if not completed_ok(run, branch, sha):
        raise SystemExit(f"Full push CI has not passed for {branch} at {sha}")
    if missing := REQUIRED - successful_jobs(run):
        raise SystemExit("Missing successful CI jobs: " + ", ".join(sorted(missing)))
    return run


def path_sha(commit, path):
    """The git object id of `path` in a commit (None if absent), read one directory level at a time."""
    sha = gh(f"commits/{commit}")["commit"]["tree"]["sha"]
    for name in path.split("/"):
        tree = gh(f"git/trees/{sha}")
        if tree.get("truncated"):
            raise SystemExit("A directory listing was truncated")
        sha = next((e["sha"] for e in tree["tree"] if e["path"] == name), None)
        if sha is None:
            return None
    return sha


def protected_paths_unchanged(sha):
    """Refuse unless the workflows, gate scripts and repo guard are exactly as in the last successful production release."""
    runs = api("workflows/deploy-production.yml/runs?status=success&branch=main&per_page=1")["workflow_runs"]
    released = next(iter(runs), None)
    if not released or released["conclusion"] != "success" or released["head_branch"] != "main":
        raise SystemExit("No earlier production release to compare the workflows with")
    for path in PROTECTED_PATHS:
        if path_sha(sha, path) != path_sha(released["head_sha"], path):
            raise SystemExit(f"{path} changed since the last production release; main needs its own full run")


def staging_passed(sha, run):
    """Every required job passed in staging's run of `sha`, or all but Mac lanes its pull request proves."""
    missing = REQUIRED - successful_jobs(run)
    if missing and missing <= MAC:
        passed_pull_request_run(sha)
        return True
    return not missing


def identical_staging_run(sha):
    """The green staging push run of a parent of `sha` whose tree equals sha's, else SystemExit. Any error is a refusal."""
    try:
        protected_paths_unchanged(sha)
        commit = gh(f"commits/{sha}")
        tree = commit["commit"]["tree"]["sha"]
        for parent in (p["sha"] for p in commit["parents"]):
            if gh(f"commits/{parent}")["commit"]["tree"]["sha"] != tree:
                continue
            run = latest_push_run("staging", parent)
            if (
                completed_ok(run, "staging", parent)
                and run["head_repository"]["full_name"] == os.environ["GITHUB_REPOSITORY"]
                and staging_passed(parent, run)
            ):
                return run
    except SystemExit:
        raise
    except Exception as error:  # an API error, a missing field: never an approval
        raise SystemExit(f"Could not compare with staging: {type(error).__name__}")
    raise SystemExit(f"No full green staging run on a parent of {sha} with an identical tree")


def require_identical(sha):
    staging = identical_staging_run(sha)
    # Main still scans its own history and commit messages; the tree hash does not cover those.
    run = latest_push_run("main", sha)
    if not completed_ok(run, "main", sha) or MAIN_WHEN_IDENTICAL - successful_jobs(run):
        raise SystemExit(f"Main's own run for {sha} has not finished its scans and checks")
    print(f"Verified main at {sha} by identical tree, staging run {staging['id']} at {staging['head_sha']}")


def rechecks(path):
    """Changes that need the push's own Mac run: the checks themselves, and what keys the caches it saves."""
    name = path.rsplit("/", 1)[-1]
    return (path.startswith((".github/", "tools/repo-guard/")) or "/.cargo/" in f"/{path}"
            or name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"))


def passed_pull_request_run(sha):
    """The pull request run that passed every Mac lane on exactly the tree of merge commit `sha`, else SystemExit.

    A pull request run tests its head merged into staging. When the head already holds the staging commit it
    lands on, that merge is the head itself, so an identical tree was tested. Any error is a refusal.
    """
    try:
        commit = gh(f"commits/{sha}")
        parents = [p["sha"] for p in commit["parents"]]
        if len(parents) != 2:
            raise SystemExit("Not a merge commit")
        base, head = parents
        if gh(f"commits/{head}")["commit"]["tree"]["sha"] != commit["commit"]["tree"]["sha"]:
            raise SystemExit("The merge is not the pull request's own tree")
        compared = gh(f"compare/{base}...{head}")
        # The listing stops at 300 files, so a full one may hide a change.
        if compared["status"] != "ahead" or compared["behind_by"] != 0 or len(compared["files"]) >= 300:
            raise SystemExit("The pull request was not up to date, or is too large to read")
        if any(rechecks(f[key]) for f in compared["files"] for key in ("filename", "previous_filename") if key in f):
            raise SystemExit("Workflows, scripts or dependencies changed")
        runs = api(f"workflows/ci.yml/runs?event=pull_request&head_sha={head}&per_page=1")["workflow_runs"]
        run = next(iter(runs), None)
        if not (
            run and run["event"] == "pull_request" and run["head_sha"] == head
            and run["status"] == "completed" and run["conclusion"] == "success"
            and run["head_repository"]["full_name"] == os.environ["GITHUB_REPOSITORY"]
            and not MAC - successful_jobs(run)
        ):
            raise SystemExit("No finished green pull request run with every Mac lane")
        return run
    except SystemExit:
        raise
    except Exception as error:
        raise SystemExit(f"Could not compare with the pull request: {type(error).__name__}")


def require_proven(sha):
    proven = passed_pull_request_run(sha)
    run = latest_push_run("staging", sha)
    if not completed_ok(run, "staging", sha) or (REQUIRED - MAC) - successful_jobs(run):
        raise SystemExit(f"Staging's own run for {sha} has not finished its other checks")
    print(f"Verified staging at {sha}, Mac lanes from pull request run {proven['id']} on the identical tree")


def require_ci(branch, sha):
    if branch not in ("staging", "main"):
        raise SystemExit("Deployments require staging or main")
    try:
        run = full_run(branch, sha)
    except (SystemExit, Exception) as error:
        full = error if isinstance(error, SystemExit) else SystemExit(f"Could not read CI runs: {type(error).__name__}")
        try:
            (require_identical if branch == "main" else require_proven)(sha)
        except SystemExit as identical:
            raise SystemExit(f"{full}\n{identical}")
        return
    print(f"Verified CI run {run['id']} for {branch} at {sha}")


def passed_in_pull_request(sha):
    """For the CI run on staging: can the Mac lanes be skipped? False on any doubt."""
    try:
        passed_pull_request_run(sha)
        return True
    except BaseException:
        return False


def same_as_staging(sha):
    """For the CI run on main: can the heavy lanes be skipped? False on any doubt. The deploy gate decides again on its own."""
    try:
        identical_staging_run(sha)
        return True
    except BaseException:
        return False


if __name__ == "__main__":
    if sys.argv[1:] == ["identical"]:
        is_main_push = os.environ.get("GITHUB_EVENT_NAME") == "push" and os.environ.get("GITHUB_REF") == "refs/heads/main"
        same = is_main_push and same_as_staging(os.environ["GITHUB_SHA"])
        is_staging_push = os.environ.get("GITHUB_EVENT_NAME") == "push" and os.environ.get("GITHUB_REF") == "refs/heads/staging"
        proven = is_staging_push and passed_in_pull_request(os.environ["GITHUB_SHA"])
        with open(os.environ["GITHUB_OUTPUT"], "a") as out:
            out.write(f"same={'true' if same else 'false'}\nmac-proven={'true' if proven else 'false'}\n")
        print(f"same={same} mac-proven={proven}")
    else:
        require_ci(os.environ["GITHUB_REF_NAME"], os.environ["GITHUB_SHA"])
