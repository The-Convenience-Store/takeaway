"""Summarize GitHub job metadata without fetching logs or printing PR data."""

import json
import os
import subprocess
import sys
from collections import defaultdict
from datetime import datetime
from math import ceil
from statistics import median


def api(path):
    return json.loads(
        subprocess.check_output(
            ["gh", "api", f"repos/{os.environ['GITHUB_REPOSITORY']}/actions/{path}"],
            stderr=subprocess.DEVNULL,
            timeout=10,
        )
    )


def jobs(run):
    result = api(f"runs/{run['id']}/jobs?per_page=100")
    completed = {
        job["name"]: job
        for job in result["jobs"]
        if job["started_at"] and job["completed_at"] and job["conclusion"] != "skipped"
    }
    # Compare end-to-end times only with runs that built the same workspaces.
    gates = ("mac-app", "rust-crates", "mac-checks", "takeaway-api")
    if all(name in completed for name in gates):
        scope = [key for key in ("app", "crates") if f"quick-{key}" in completed]
        if "docs-only" in completed:
            scope = ["docs only"]
        passed = all(completed[name]["conclusion"] == "success" for name in gates)
        completed["All checks (" + " + ".join(scope or ["no Rust"]) + ")"] = {
            "started_at": run["created_at"],
            "completed_at": max(completed[name]["completed_at"] for name in gates),
            "conclusion": "success" if passed else "failure",
        }
    return completed


def seconds(job, start="started_at", end="completed_at"):
    delta = datetime.fromisoformat(job[end]) - datetime.fromisoformat(job[start])
    return max(0, int(delta.total_seconds()))


def duration(value):
    return f"{int(value) // 60}:{int(value) % 60:02d}"


def report():
    run_id = int(os.environ["GITHUB_RUN_ID"])
    event = os.environ["GITHUB_EVENT_NAME"]
    current = jobs(api(f"runs/{run_id}"))
    history = defaultdict(list)
    runs = api(f"workflows/ci.yml/runs?event={event}&status=success&per_page=10")
    for run in runs["workflow_runs"]:
        if run["id"] >= run_id or run["run_attempt"] != 1:
            continue
        previous = jobs(run)
        if "changes" not in previous:
            continue  # Before the split, the job names measured different work.
        for name, job in previous.items():
            if job["conclusion"] == "success":
                history[name].append(seconds(job))

    print("## CI timings (m:ss)\n")
    print(
        "Wait measures job creation to runner start. The total includes queue time. "
        "Baselines use up to ten successful runs of this event.\n"
    )
    print("| Job | Wait | Runtime | Median | P90 | Samples |")
    print("| --- | ---: | ---: | ---: | ---: | ---: |")
    for name in (
        "All checks (app + crates)",
        "All checks (app)",
        "All checks (crates)",
        "All checks (no Rust)",
        "All checks (docs only)",
        "docs-only",
        "changes",
        "quick-app",
        "quick-crates",
        "repo-guard",
        "api-checks",
        "mac-native",
        "dmg-size",
        "app-checks (clippy)",
        "app-checks (test)",
        "crates-portable",
        "crates-windows",
        "crates-checks (clippy)",
        "crates-checks (test)",
    ):
        if name not in current:
            continue
        job = current[name]
        wait = "—"
        if job.get("created_at"):
            wait = duration(seconds(job, "created_at", "started_at"))
        elapsed = seconds(job)
        samples = sorted(history[name])
        n = len(samples)
        baseline = median(samples) if n else 0
        typical = duration(baseline) if n else "—"
        p90 = duration(samples[ceil(n * 0.9) - 1]) if n >= 5 else "—"
        print(f"| {name} | {wait} | {duration(elapsed)} | {typical} | {p90} | {n} |")
        if (
            n >= 5
            and job["conclusion"] == "success"
            and elapsed > max(baseline * 1.2, baseline + 60)
        ):
            print(
                f"::warning::{name} took {duration(elapsed)} vs median {typical}",
                file=sys.stderr,
            )

    usage = api("cache/usage")
    gb = usage["active_caches_size_in_bytes"] / 1_000_000_000
    print(f"\nReported repository cache usage is {gb:.2f} GB against a 10 GB budget.")


if __name__ == "__main__":
    try:
        report()
    except (subprocess.SubprocessError, KeyError, ValueError, OSError):
        print("Timing data unavailable for this run.")
