import os
import re
import subprocess
import tempfile
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

import clean_app_path_deps
import lengths
import prune_ci_caches
import require_ci


class SourceLengthTests(unittest.TestCase):
    def test_limits_include_both_delimiters_and_ignore_braces_in_literals(self):
        def rust(lines):
            data = b'impl A { fn f() {\n' + b'  let s = "}";\n' * (lines - 2) + b'}}'
            return lengths.measure(Path("a.rs"), data)

        self.assertEqual(rust(200), {})
        self.assertEqual(rust(201), {"impl A::f": [201]})
        self.assertNotIn("<file>", rust(2000))
        self.assertEqual(rust(2001)["<file>"], [2001])

    def test_new_growth_and_regrowth_fail_but_shrinking_passes(self):
        def sizes(file, function):
            return {"x.rs": {"<file>": [file], "run": [function]}}

        old = sizes(2200, 310)
        smaller = sizes(2100, 305)
        self.assertFalse(list(lengths.growth(smaller, old)))
        self.assertEqual(len(list(lengths.growth(old, smaller))), 2)
        self.assertEqual(len(list(lengths.growth(old, {}))), 2)
        self.assertFalse(list(lengths.growth({}, old)))

    def test_overloaded_functions_do_not_share_one_exception(self):
        old = {"x.swift": {"run": [250, 201]}}
        new = {"x.swift": {"run": [249, 202]}}
        self.assertTrue(list(lengths.growth(new, old)))


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        self.run_ = dict(id=1, event="push", head_branch="main", head_sha="abc",
                         status="completed", conclusion="success")
        self.jobs = [dict(name=name, conclusion="success") for name in sorted(require_ci.REQUIRED)]

    def check(self, runs, jobs=None, total=None):
        jobs = self.jobs if jobs is None else jobs
        answers = [{"workflow_runs": runs}, {"jobs": jobs, "total_count": len(jobs) if total is None else total}]
        with patch.object(require_ci, "api", side_effect=answers) as api:
            require_ci.require_ci("main", "abc")
        return api

    def test_requires_successful_push_ci_on_this_branch_and_revision(self):
        api = self.check([self.run_])
        # The query itself pins the workflow, event, branch and revision.
        url = api.call_args_list[0].args[0]
        for part in ("workflows/ci.yml/runs", "event=push", "branch=main", "head_sha=abc"):
            self.assertIn(part, url)
        with self.assertRaises(SystemExit):
            self.check([])
        for change in (dict(event="pull_request"), dict(head_branch="staging"),
                       dict(head_sha="def"), dict(status="in_progress"),
                       dict(conclusion="failure"), dict(conclusion="cancelled")):
            with self.subTest(change=change), self.assertRaises(SystemExit):
                self.check([{**self.run_, **change}, self.run_])

    def test_every_required_job_must_have_succeeded(self):
        for index, job in enumerate(self.jobs):
            for conclusion in ("skipped", "failure", "cancelled", None):
                jobs = [dict(j) for j in self.jobs]
                jobs[index]["conclusion"] = conclusion
                with self.subTest(job=job["name"], conclusion=conclusion), self.assertRaises(SystemExit):
                    self.check([self.run_], jobs)
            with self.subTest(job=job["name"], missing=True), self.assertRaises(SystemExit):
                self.check([self.run_], self.jobs[:index] + self.jobs[index + 1:])

    def test_the_api_check_is_required_because_deploys_no_longer_repeat_it(self):
        # The deploy workflows skip their own API typecheck and test; this is what keeps a red API check from shipping.
        self.assertIn("api-checks", require_ci.REQUIRED)
        self.assertIn("takeaway-api", require_ci.REQUIRED)
        jobs = [j for j in self.jobs if j["name"] != "api-checks"]
        with self.assertRaises(SystemExit):
            self.check([self.run_], jobs)

    def test_a_run_with_more_jobs_than_one_page_fails_closed(self):
        with self.assertRaises(SystemExit):
            self.check([self.run_], total=len(self.jobs) + 1)


class IdenticalTreeTests(unittest.TestCase):
    """Main may ride on staging's green run only when its tree is byte for byte a parent's tree, and fails closed otherwise."""

    MAIN, STAGING, OLD = "m" * 40, "s" * 40, "o" * 40

    def setUp(self):
        self.env = patch.dict(os.environ, {"GITHUB_REPOSITORY": "o/r"})
        self.env.start()
        self.addCleanup(self.env.stop)
        self.commits = {
            self.MAIN: {"commit": {"tree": {"sha": "T"}}, "parents": [{"sha": self.OLD}, {"sha": self.STAGING}]},
            self.OLD: {"commit": {"tree": {"sha": "X"}}, "parents": []},
            self.STAGING: {"commit": {"tree": {"sha": "T"}}, "parents": []},
        }
        self.runs = {
            ("staging", self.STAGING): dict(id=10, event="push", head_branch="staging", head_sha=self.STAGING, status="completed",
                                            conclusion="success", head_repository={"full_name": "o/r"}),
            ("main", self.MAIN): dict(id=20, event="push", head_branch="main", head_sha=self.MAIN, status="completed",
                                      conclusion="success", head_repository={"full_name": "o/r"}),
        }
        self.jobs = {10: set(require_ci.REQUIRED), 20: set(require_ci.MAIN_WHEN_IDENTICAL)}
        self.broken = False
        # The last production release: a commit whose workflows, scripts and repo guard are the same objects as main's.
        self.REL = "r" * 40
        self.commits[self.REL] = {"commit": {"tree": {"sha": "TR"}}, "parents": []}
        self.trees = {
            "T": {"tree": [{"path": ".github", "sha": "G1"}, {"path": "tools", "sha": "TOOLS"}, {"path": "src", "sha": "S"}]},
            "TR": {"tree": [{"path": ".github", "sha": "G1"}, {"path": "tools", "sha": "TOOLS_R"}, {"path": "src", "sha": "S0"}]},
            "X": {"tree": []},
            "TOOLS": {"tree": [{"path": "repo-guard", "sha": "RG1"}]},
            "TOOLS_R": {"tree": [{"path": "repo-guard", "sha": "RG1"}]},
        }
        self.release_runs = [dict(id=1, conclusion="success", head_branch="main", head_sha=self.REL)]

    def gh(self, path):
        if self.broken:
            raise subprocess.CalledProcessError(1, "gh")
        kind, name = path.split("/", 1)[0], path.rsplit("/", 1)[1]
        return self.trees[name] if kind == "git" else self.commits[name]

    def api(self, path):
        if self.broken:
            raise subprocess.CalledProcessError(1, "gh")
        if path.startswith("workflows/deploy-production.yml/runs"):
            return {"workflow_runs": self.release_runs}
        if path.startswith("workflows/ci.yml/runs"):
            branch = re.search(r"branch=(\w+)", path).group(1)
            sha = re.search(r"head_sha=(\w+)", path).group(1)
            run = self.runs.get((branch, sha))
            return {"workflow_runs": [run] if run else []}
        run_id = int(re.search(r"runs/(\d+)/jobs", path).group(1))
        jobs = [dict(name=n, conclusion="success") for n in self.jobs[run_id]]
        return {"jobs": jobs, "total_count": len(jobs)}

    def ok(self):
        with patch.object(require_ci, "gh", self.gh), patch.object(require_ci, "api", self.api):
            require_ci.require_ci("main", self.MAIN)

    def refused(self):
        with self.assertRaises(SystemExit):
            self.ok()

    def test_an_identical_tree_with_a_full_green_staging_run_is_accepted(self):
        self.ok()
        with patch.object(require_ci, "gh", self.gh), patch.object(require_ci, "api", self.api):
            self.assertTrue(require_ci.same_as_staging(self.MAIN))

    def test_one_byte_different_is_refused(self):
        self.commits[self.MAIN]["commit"]["tree"]["sha"] = "T2"
        self.refused()
        with patch.object(require_ci, "gh", self.gh), patch.object(require_ci, "api", self.api):
            self.assertFalse(require_ci.same_as_staging(self.MAIN))

    def test_a_red_partial_or_pull_request_staging_run_is_refused(self):
        run = self.runs[("staging", self.STAGING)]
        for change in (dict(conclusion="failure"), dict(conclusion="cancelled"), dict(status="in_progress"),
                       dict(event="pull_request"), dict(head_branch="feature"), dict(head_sha="z" * 40),
                       dict(head_repository={"full_name": "fork/r"})):
            with self.subTest(change=change):
                self.runs[("staging", self.STAGING)] = {**run, **change}
                self.refused()
        self.runs[("staging", self.STAGING)] = run
        for job in require_ci.REQUIRED:
            with self.subTest(missing=job):
                self.jobs[10] = require_ci.REQUIRED - {job}
                self.refused()

    def test_a_commit_that_is_not_a_parent_is_refused(self):
        self.commits[self.MAIN]["parents"] = [{"sha": self.OLD}]
        self.refused()

    def test_an_api_error_is_refused(self):
        self.broken = True
        self.refused()
        with patch.object(require_ci, "gh", self.gh), patch.object(require_ci, "api", self.api):
            self.assertFalse(require_ci.same_as_staging(self.MAIN))

    def test_a_change_to_workflows_scripts_or_repo_guard_since_the_last_release_needs_a_full_run(self):
        for where, change in ((("T", 0), "G2"), (("TOOLS", 0), "RG2")):
            with self.subTest(changed=where):
                tree = self.trees[where[0]]["tree"]
                kept = tree[where[1]]["sha"]
                tree[where[1]]["sha"] = change
                self.refused()
                with patch.object(require_ci, "gh", self.gh), patch.object(require_ci, "api", self.api):
                    self.assertFalse(require_ci.same_as_staging(self.MAIN))
                tree[where[1]]["sha"] = kept
        self.ok()  # a change elsewhere in the tree (src differs from the release) is the normal case and is accepted

    def test_no_earlier_release_or_an_odd_one_or_a_truncated_listing_is_refused(self):
        self.release_runs = []
        self.refused()
        self.release_runs = [dict(id=1, conclusion="failure", head_branch="main", head_sha=self.REL)]
        self.refused()
        self.release_runs = [dict(id=1, conclusion="success", head_branch="feature", head_sha=self.REL)]
        self.refused()
        self.release_runs = [dict(id=1, conclusion="success", head_branch="main", head_sha=self.REL)]
        self.trees["T"]["truncated"] = True
        self.refused()

    def test_mains_own_scans_must_have_run(self):
        self.jobs[20] = require_ci.MAIN_WHEN_IDENTICAL - {"repo-guard"}
        self.refused()
        self.jobs[20] = set(require_ci.MAIN_WHEN_IDENTICAL)
        self.runs[("main", self.MAIN)]["status"] = "in_progress"
        self.refused()
        del self.runs[("main", self.MAIN)]
        self.refused()

    def test_staging_deploys_never_use_the_identical_path(self):
        def no_commit_lookup(path):
            raise AssertionError("staging must not compare trees")

        with patch.object(require_ci, "gh", no_commit_lookup), patch.object(require_ci, "api", self.api):
            require_ci.require_ci("staging", self.STAGING)  # a full green staging run is accepted as before
            self.jobs[10] = {"changes"}
            with self.assertRaises(SystemExit):
                require_ci.require_ci("staging", self.STAGING)


class DocsOnlyTests(unittest.TestCase):
    """Runs the workflow's own classifier, so a path list that skips Rust checks is tested as written."""

    @staticmethod
    def docs_only(paths):
        yml = (Path(__file__).parent.parent / "workflows" / "ci.yml").read_text()
        block = re.search(r"            docs_only=true\n(.*?)            done < \"\$paths\"", yml, re.S).group(1)
        script = "docs_only=true\nwhile IFS= read -r -d '' path; do\n" + block.split("while IFS= read -r -d '' path; do\n", 1)[1] + "done\necho $docs_only\n"
        out = subprocess.run(["bash", "-c", script], input="".join(p + "\0" for p in paths), text=True, capture_output=True, check=True)
        return out.stdout.strip() == "true"

    def test_only_markdown_counts_under_docs_guides(self):
        self.assertTrue(self.docs_only(["docs/guides/start.md", "docs/guides/sub/page.md"]))
        for path in ("docs/guides/big.rs", "docs/guides/script.sh", "docs/guides/data.json"):
            with self.subTest(path=path):
                self.assertFalse(self.docs_only([path]))

    def test_design_tokens_are_not_skipped_for_the_crate_jobs(self):
        # A Swift test in notification-macos reads packages/design-system/src/tokens.css.
        yml = (Path(__file__).parent.parent / "workflows" / "ci.yml").read_text()
        self.assertNotIn("(exclude)packages/design-system", yml)
        self.assertNotIn("(exclude)docs/guides'", yml)

    def test_only_markdown_that_no_code_reads_is_docs_only(self):
        for path in ("README.md", "docs/guides/start.md", "docs/api.md", "docs/ci-plan.md", "apps/takeaway-api/README.md"):
            with self.subTest(path=path):
                self.assertTrue(self.docs_only([path]))
        # Read by include_str! or asserted on by Rust tests, or part of CI itself.
        for path in ("skills/takeaway/references/cli.md", "docs/reference/mcp.mdx", "apps/desktop-gpui/changelog/1.0.2.md",
                     ".github/README.md", "crates/db-core/README.md", "apps/cli/src/cli.rs", "Cargo.lock"):
            with self.subTest(path=path):
                self.assertFalse(self.docs_only([path]))
                self.assertFalse(self.docs_only(["README.md", path]))

    def test_xcodebuild_output_is_never_piped(self):
        root = Path(__file__).parent.parent
        for file in [*root.glob("workflows/*.yml"), *root.glob("actions/*/action.yaml")]:
            with self.subTest(file=file):
                self.assertNotIn("xcodebuild -version |", file.read_text())

    def test_dmg_size_runs_only_for_size_relevant_files(self):
        yml = (Path(__file__).parent.parent / "workflows" / "ci.yml").read_text()
        self.assertGreaterEqual(yml.count("needs.changes.outputs.size-relevant == 'true'"), 2)
        size = re.search(r"          size=\(\n(.*?)          \)", yml, re.S).group(1)
        for path in ("Cargo.lock", "':(glob)**/Cargo.toml'", "':(glob)**/build.rs'", "rust-toolchain.toml",
                     "apps/desktop-gpui/packaging", "apps/desktop-gpui/assets", "tools/meeting-capture"):
            with self.subTest(path=path):
                self.assertIn(path, size)

    def test_cache_save_replaces_its_own_older_caches(self):
        yml = (Path(__file__).parent.parent / "workflows" / "ci.yml").read_text()
        self.assertIn('-X DELETE "repos/$GITHUB_REPOSITORY/actions/caches/$id"', yml)
        self.assertEqual(yml.count("actions: write # delete this job"), 2)


class ShallowBaseTests(unittest.TestCase):
    """The paths step fetches the base commit when the shallow checkout does not have it."""

    def test_the_paths_step_fetches_a_missing_base(self):
        root = Path(__file__).parent.parent
        step = (root / "workflows" / "ci.yml").read_text().split("      - id: paths\n", 1)[1].split("\n      - ", 1)[0]
        fetch = next(line.strip() for line in step.splitlines() if line.strip().startswith("git cat-file -e"))
        with tempfile.TemporaryDirectory() as tmp:
            origin, copy = Path(tmp) / "origin", Path(tmp) / "copy"

            def git(cwd, *args):
                return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True)

            origin.mkdir()
            git(origin, "init", "-q")
            git(origin, "config", "user.email", "tester@users.noreply.github.com")
            git(origin, "config", "user.name", "Tester")
            git(origin, "config", "uploadpack.allowReachableSHA1InWant", "true")
            (origin / "a.txt").write_text("one\n")
            git(origin, "add", "-A")
            git(origin, "commit", "-qm", "one")
            base = git(origin, "rev-parse", "HEAD").stdout.strip()
            (origin / "a.txt").write_text("two\n")
            git(origin, "commit", "-qam", "two")
            git(Path(tmp), "clone", "-q", "--depth=1", f"file://{origin}", str(copy))
            self.assertNotEqual(subprocess.run(["git", "cat-file", "-e", f"{base}^{{commit}}"], cwd=copy).returncode, 0)
            subprocess.run(["bash", "-c", f"BASE_SHA={base}; " + fetch], cwd=copy, check=True)
            self.assertEqual(subprocess.run(["git", "cat-file", "-e", f"{base}^{{commit}}"], cwd=copy).returncode, 0)

class ProductionTagTests(unittest.TestCase):
    """Every published version is tagged on the commit it was built from, and only after a real publish."""

    @staticmethod
    def jobs():
        yml = (Path(__file__).parent.parent / "workflows" / "deploy-production.yml").read_text()
        body = yml.split("\njobs:\n", 1)[1]
        parts = re.split(r"(?m)^  ([a-z-]+):\n", body)
        return {name: text for name, text in zip(parts[1::2], parts[2::2])}

    def test_the_tag_job_exists_and_follows_the_whole_release_chain(self):
        jobs = self.jobs()
        self.assertIn("tag", jobs)
        self.assertIn("needs: verify-ci", jobs["api"])
        self.assertIn("needs: api", jobs["mac"])
        self.assertIn("needs: mac", jobs["tag"])
        self.assertIn("version: ${{ steps.build.outputs.version }}", jobs["mac"])
        self.assertIn("needs.mac.outputs.version", jobs["tag"])

    def test_the_tag_job_has_no_condition_that_lets_it_run_after_a_failure(self):
        tag = self.jobs()["tag"]
        for word in ("always()", "failure()", "cancelled()", "if:"):
            self.assertNotIn(word, tag)
        self.assertIn("contents: write", tag)
        self.assertIn('refs/tags/v$VERSION', tag)


class CleanTests(unittest.TestCase):
    repo = Path("/repo")

    def package(self, name, where):
        return {"name": name, "manifest_path": f"{where}/{name}/Cargo.toml"}

    def test_names_only_the_repo_owned_packages(self):
        meta = {"packages": [self.package("data", "/repo/crates"), self.package("serde", "/home/.cargo/registry")]}
        self.assertEqual(clean_app_path_deps.own_package_names(meta, self.repo), ["data"])

    def test_a_name_shared_with_a_dependency_is_refused(self):
        meta = {"packages": [self.package("data", "/repo/crates"), self.package("data", "/home/.cargo/registry")]}
        with self.assertRaises(SystemExit):
            clean_app_path_deps.own_package_names(meta, self.repo)

    def test_every_package_gets_its_own_p_flag_and_a_dry_run_is_passed_on(self):
        manifest = Path("/repo/Cargo.toml")
        self.assertEqual(
            clean_app_path_deps.clean_command(manifest, ["a", "b"]),
            ["cargo", "clean", "--manifest-path", "/repo/Cargo.toml", "-p", "a", "-p", "b"],
        )
        self.assertIn("--dry-run", clean_app_path_deps.clean_command(manifest, ["a"], dry_run=True))


class BaseTests(unittest.TestCase):
    def test_an_unreachable_base_checks_the_recorded_limits_only(self):
        error = subprocess.CalledProcessError(128, "git")
        with patch.object(sys, "argv", ["lengths.py", "--base", "deadbeef"]), \
                patch.object(lengths, "snapshot", return_value={}), \
                patch.object(lengths, "git", side_effect=error), \
                patch.object(lengths.BASELINE.__class__, "read_text", return_value="{}"):
            lengths.main()

    def test_a_push_to_main_checks_the_recorded_limits_only_and_others_keep_the_base(self):
        # The recorded ceiling was raised above the previous tip: only a push to main skips the base.
        current = {"x.rs": {"<file>": [2200]}}
        baseline = '{"x.rs": {"<file>": [2300]}}'
        def git(*args):
            if args[:2] == ("rev-parse", "--verify"):
                return b"abc"
            return b"x.rs" if args[0] == "ls-tree" else bytes([120, 10]) * 2000
        cases = [
            ("main push", {"GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/main"}, True),
            ("staging push", {"GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/staging"}, False),
            ("pull request", {"GITHUB_EVENT_NAME": "pull_request", "GITHUB_REF": "refs/pull/7/merge"}, False),
            ("merge group", {"GITHUB_EVENT_NAME": "merge_group", "GITHUB_REF": "refs/gh-readonly-queue/staging/pr-7"}, False),
        ]
        for name, env, passes in cases:
            with (
                self.subTest(name),
                patch.dict(os.environ, env),
                patch.object(sys, "argv", ["lengths.py", "--base", "deadbeef"]),
                patch.object(lengths, "snapshot", return_value=current),
                patch.object(lengths, "git", side_effect=git),
                patch.object(lengths.BASELINE.__class__, "read_text", return_value=baseline),
            ):
                if passes:
                    lengths.main()
                else:
                    with self.assertRaises(SystemExit):
                        lengths.main()


class PruneTests(unittest.TestCase):
    def cache(self, key, day, ref="refs/heads/staging", id_=None):
        return {"id": id_ or hash((key, day)) % 10**6, "key": key, "created_at": f"2026-12-{day:02d}T00:00:00Z", "ref": ref}

    def test_keeps_the_newest_per_job_and_check_and_never_matches_deploy_caches(self):
        caches = [
            self.cache("ci-deps-v2-app-checks-test-xcode-26.2-lock-a", 1),
            self.cache("ci-deps-v2-app-checks-test-xcode-26.2-lock-b", 3),
            self.cache("ci-deps-v2-app-checks-clippy-xcode-26.2-lock-a", 2),
            self.cache("ci-deps-v2-crates-checks-test-xcode-26.2-lock-a", 1),
            self.cache("ci-deps-v2-crates-checks-test-xcode-26.2-lock-b", 2),
            self.cache("staging-rust-v2-macOS-abc", 1),
            self.cache("production-rust-abc", 1),
            self.cache("ci-deps-v2-app-checks-lint-xcode-26.2-lock-a", 1),
            self.cache("ci-deps-v2-app-checks-test-xcode-26.2-lock-c", 9, ref="refs/pull/7/merge"),
        ]
        delete, keep = prune_ci_caches.stale(caches)
        self.assertEqual(sorted(c["key"] for c in delete), [
            "ci-deps-v2-app-checks-test-xcode-26.2-lock-a",
            "ci-deps-v2-crates-checks-test-xcode-26.2-lock-a",
        ])
        self.assertEqual(len(keep), 3)
        self.assertFalse(any(c["key"].startswith(("staging-rust", "production-rust")) for c in delete))

    def test_reads_every_page_of_the_listing(self):
        pages = '{"actions_caches":[{"id":1}]}\n{"actions_caches":[{"id":2}]}\n'
        with patch.object(prune_ci_caches, "api", return_value=pages):
            self.assertEqual([c["id"] for c in prune_ci_caches.listed("o/r")], [1, 2])
