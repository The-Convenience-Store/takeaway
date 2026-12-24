import inspect
import base64
import json
import os
import plistlib
from pathlib import Path
import shutil
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bundle  # noqa: E402
import executables  # noqa: E402
import release_checks  # noqa: E402


FAKE_PRINT_PACKAGE_SCRIPT = """#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

if "--print-package" not in sys.argv:
    sys.exit(2)

# Mirror platform/package.rs: `APPDIR` and executable path determine resources & executables.
exe = Path(sys.argv[0]).resolve()
executables = exe.parent
product = os.environ.get("TEST_PRODUCT", "Takeaway Staging")
beside = executables.parent / "lib" / product
if beside.is_dir():
    resources = beside
else:
    appdir = Path(os.environ.get("APPDIR", "/"))
    resources = appdir / "usr" / "lib" / product

env_log = os.environ.get("TEST_ENV_LOG")
if env_log:
    Path(env_log).write_text(json.dumps({
        "APPDIR": os.environ.get("APPDIR"),
        "APPIMAGE": os.environ.get("APPIMAGE"),
        "TAKEAWAY_NATIVE_RESOURCES": os.environ.get("TAKEAWAY_NATIVE_RESOURCES"),
    }))

print(json.dumps({
    "channel": os.environ.get("TEST_CHANNEL", "staging"),
    "version": os.environ.get("TEST_VERSION", "1.5.0"),
    "bundle_type": os.environ.get("TEST_BUNDLE_TYPE"),
    "resources": str(resources),
    "executables": str(executables),
    "seen_appdir": os.environ.get("APPDIR"),
    "seen_appimage": os.environ.get("APPIMAGE"),
    "seen_native_resources": os.environ.get("TAKEAWAY_NATIVE_RESOURCES"),
}))
"""


def write_fake_appdir_contents(
    root: Path,
    *,
    product: str,
    exe: str,
    channel: str,
    version: str,
    bundle_type: str | None,
    marker: bytes = b"__TAKEAWAY_BUNDLE_TYPE_VAR_APP",
    include_sidecar: bool = True,
    include_resource: bool = True,
    apprun_mode: int = 0o755,
    apprun_is_dir: bool = False,
    desktop_entry: str | None = None,
):
    root.mkdir(parents=True, exist_ok=True)
    apprun = root / "AppRun"
    if apprun_is_dir:
        apprun.mkdir(parents=True, exist_ok=True)
    else:
        apprun.write_text("#!/bin/sh\nexit 0\n")
        apprun.chmod(apprun_mode)
    usr_bin = root / "usr/bin"
    usr_bin.mkdir(parents=True, exist_ok=True)
    binary = usr_bin / exe
    script = (
        FAKE_PRINT_PACKAGE_SCRIPT.replace(
            'os.environ.get("TEST_PRODUCT", "Takeaway Staging")', repr(product)
        )
        .replace('os.environ.get("TEST_CHANNEL", "staging")', repr(channel))
        .replace('os.environ.get("TEST_VERSION", "1.5.0")', repr(version))
        .replace('os.environ.get("TEST_BUNDLE_TYPE")', repr(bundle_type))
        + f"\n# {marker.decode('ascii', errors='replace')}\n"
    )
    binary.write_text(script)
    binary.chmod(0o755)
    if include_sidecar:
        for sidecar in bundle.EXTERNAL_BIN["linux"]:
            path = usr_bin / Path(sidecar).name
            path.write_text("#!/bin/sh\nexit 0\n")
            path.chmod(0o755)
    if include_resource:
        res_dir = root / "usr/lib" / product / "icons"
        res_dir.mkdir(parents=True, exist_ok=True)
        (res_dir / "staging.icns").write_bytes(b"icns")
    rendered_desktop = (
        desktop_entry
        if desktop_entry is not None
        else bundle.render_linux_desktop_entry(
            make_config(product=product, exe=exe), "appimage"
        )
    )
    apps_dir = root / "usr/share/applications"
    apps_dir.mkdir(parents=True, exist_ok=True)
    (apps_dir / f"{product}.desktop").write_text(rendered_desktop)
    (root / f"{product}.desktop").write_text(rendered_desktop)


def write_self_extracting_appimage(
    path: Path,
    *,
    product: str,
    exe: str,
    channel: str,
    version: str,
    bundle_type: str | None = "AppImage",
    include_sidecar: bool = True,
    include_resource: bool = True,
    apprun_mode: int = 0o755,
    apprun_is_dir: bool = False,
    desktop_entry: str | None = None,
):
    payload_dir = path.parent / "_payload_src"
    payload_dir.mkdir(parents=True, exist_ok=True)
    write_fake_appdir_contents(
        payload_dir,
        product=product,
        exe=exe,
        channel=channel,
        version=version,
        bundle_type=bundle_type,
        include_sidecar=include_sidecar,
        include_resource=include_resource,
        apprun_mode=apprun_mode,
        apprun_is_dir=apprun_is_dir,
        desktop_entry=desktop_entry,
    )
    script = f"""#!/usr/bin/env python3
import os, shutil, sys
from pathlib import Path
if "--appimage-extract" in sys.argv:
    dest = Path.cwd() / "squashfs-root"
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree({str(payload_dir)!r}, dest)
    sys.exit(0)
sys.exit(1)
"""
    path.write_text(script)
    path.chmod(0o644)


def make_config(product="Takeaway Staging", exe="takeaway-staging"):
    return {
        "productName": product,
        "mainBinaryName": exe,
        "identifier": "ai.theconveniencestore.takeaway.staging",
        "bundle": {
            "publisher": "The Convenience Store",
            "resources": {"src/staging.icns": "icons/staging.icns"},
            "linux": {"deb": {"depends": []}},
        },
        "deepLink": {"schemes": ["takeaway-staging"]},
    }


def make_args(bundle_dir: Path, *, target="x86_64-unknown-linux-gnu"):
    return SimpleNamespace(
        channel="staging",
        target=target,
        version="1.5.0",
        no_sign=True,
        team_id=None,
        bundles="appimage",
        meeting_helpers=None,
        bundle_dir=bundle_dir,
    )


class ReleaseGateTests(unittest.TestCase):
    def test_dmg_budget_is_in_decimal_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "Test.dmg"
            with path.open("wb") as f:
                f.truncate(release_checks.MAX_DMG_BYTES)
                release_checks.check_size(path)
                f.truncate(release_checks.MAX_DMG_BYTES + 1)
                with self.assertRaises(ValueError):
                    release_checks.check_size(path)

    def test_only_versioned_archives_matching_the_build_can_be_promoted(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config = bundle.load_config("staging", "aarch64-apple-darwin")
            base = config["updater"]["endpoints"][0].removesuffix("/latest.json")
            archive = root / "Takeaway Staging.app.tar.gz"
            for path in (archive, bundle.zstd_archive_path(archive)):
                path.write_bytes(path.suffix.encode())
                path.with_name(path.name + ".sig").write_text("signature")
            feed = bundle.write_macos_update_feed(
                config, "aarch64-apple-darwin", "1.2.3", archive, root / "update",
                versioned=True,
            )

            def verify():
                release_checks.verify_archives(feed.parent, base, "1.2.3", "Takeaway-Staging")

            with mock.patch("urllib.request.build_opener") as opener:
                response = opener.return_value.open.return_value.__enter__.return_value
                response.status = 200
                response.read.side_effect = [b".gz", b"", b".zst", b""]
                verify()
                for chunks in ([b"wrong", b""], [b".gz", b"", b"wrong", b""]):
                    response.read.side_effect = chunks
                    with self.assertRaises(ValueError):
                        verify()
                response.status = 302
                with self.assertRaises(ValueError):
                    verify()
                response.status = 200
                feed.write_text(feed.read_text().replace("releases/1.2.3/", ""))
                with self.assertRaises(ValueError):
                    verify()

    def test_a_download_names_itself_in_a_user_agent(self):
        with tempfile.TemporaryDirectory() as tmp:
            local = Path(tmp) / "latest.json"
            local.write_bytes(b"{}")
            with mock.patch("urllib.request.build_opener") as opener:
                response = opener.return_value.open.return_value.__enter__.return_value
                response.status = 200
                response.read.side_effect = [b"{}", b""]
                release_checks.verify_download("https://downloads.example/latest.json", local)
                request = opener.return_value.open.call_args.args[0]
                self.assertEqual(request.get_header("User-agent"), "takeaway-release-check")


class OversizedDmgStopsPublishingTests(unittest.TestCase):
    """An oversized DMG must stop both publishers before anything is uploaded (the CI push run no longer builds one)."""

    def assert_upload_stops_on_an_oversized_dmg(self, channel, dmg_name):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            packaging = root / "apps/desktop-gpui/packaging"
            packaging.mkdir(parents=True)
            for name in (f"publish-{channel}.sh", "release_checks.py"):
                shutil.copy(Path(__file__).parent / name, packaging / name)
            cache = root / "cache"
            bundle = root / "apps/desktop-gpui/target/packaging.noindex/aarch64-apple-darwin/release/bundle"
            (bundle / "dmg").mkdir(parents=True)
            (bundle / "update").mkdir()
            cache.mkdir()
            (cache / "version").write_text("9.9.9")
            (bundle / "update/latest.json").write_text("{}")
            (bundle / "update/Takeaway-Staging.app.tar.zst").touch()
            with (bundle / "dmg" / dmg_name).open("wb") as f:
                f.truncate(release_checks.MAX_DMG_BYTES + 1)
            # Anything that would upload or sign is a stub that records its call.
            stubs = root / "stubs"
            stubs.mkdir()
            log = root / "calls.log"
            for tool in ("pnpm", "codesign", "xcrun", "spctl", "curl"):
                (stubs / tool).write_text(f'#!/bin/sh\necho "{tool} $@" >> "{log}"\n')
                (stubs / tool).chmod(0o755)
            result = subprocess.run(
                ["zsh", str(packaging / f"publish-{channel}.sh"), "upload"],
                env={**os.environ, "PATH": f"{stubs}:{os.environ['PATH']}", f"TAKEAWAY_{channel.upper()}_CACHE": str(cache),
                     f"{channel.upper()}_BUCKET": "bucket", f"{channel.upper()}_DOWNLOADS": "https://example.invalid"},
                capture_output=True, text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("oversized", result.stdout + result.stderr)
            self.assertFalse(log.exists(), "nothing may be signed-checked or uploaded: " + (log.read_text() if log.exists() else ""))

    def test_production_upload_stops_on_an_oversized_dmg_before_any_upload(self):
        self.assert_upload_stops_on_an_oversized_dmg("production", "Takeaway_9.9.9_aarch64.dmg")

    def test_staging_upload_stops_on_an_oversized_dmg_before_any_upload(self):
        self.assert_upload_stops_on_an_oversized_dmg("staging", "Takeaway Staging_9.9.9_aarch64.dmg")


class BuildStageSecretTests(unittest.TestCase):
    def test_no_secret_reaches_the_build_tools_of_either_channel(self):
        secrets = ("APPLE_ID", "APPLE_PASSWORD", "UPDATER_SIGNING_PRIVATE_KEY",
                   "CLOUDFLARE_API_TOKEN", "CLOUDFLARE_ACCOUNT_ID")
        for channel in ("staging", "production"):
            with self.subTest(channel), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                packaging = root / "apps/desktop-gpui/packaging"
                packaging.mkdir(parents=True)
                script = f"publish-{channel}.sh"
                shutil.copy(Path(__file__).parent / script, packaging / script)
                stubs = root / "stubs"
                stubs.mkdir()
                log = root / "calls.log"
                # cargo records the secrets it can see, then fails, which ends the stage there.
                seen = " ".join(f"${{{name}+{name}}}" for name in secrets)
                for tool, body in (
                    ("curl", 'case "$*" in *-sSI*) printf 404;; *%{http_code}*) printf \'\\n404\';; *) echo \'{"version":"1.0.0"}\';; esac'),
                    ("cargo", f'echo "cargo {seen}" >> "{log}"; exit 1'),
                ):
                    (stubs / tool).write_text(f"#!/bin/sh\n{body}\n")
                    (stubs / tool).chmod(0o755)
                result = subprocess.run(
                    ["zsh", str(packaging / script), "build"],
                    env={**os.environ, **{name: "dummy" for name in secrets},
                         "PATH": f"{stubs}:{os.environ['PATH']}", "APP_VERSION": "9.9.9",
                         f"TAKEAWAY_{channel.upper()}_CACHE": str(root / "cache"),
                         f"{channel.upper()}_DOWNLOADS": "https://example.invalid",
                         "TAKEAWAY_ISSUER_URL": "https://example.invalid", "TAKEAWAY_API_URL": "https://example.invalid",
                         "POSTHOG_API_KEY": "phc_dummy", "GITHUB_OUTPUT": ""},
                    capture_output=True, text=True,
                )
                self.assertTrue(log.exists(), result.stdout + result.stderr)
                self.assertEqual(log.read_text().split(), ["cargo"])


class VersionedFeedTests(unittest.TestCase):
    def test_stable_and_staging_builds_write_a_versioned_feed(self):
        # bundle_macos is too heavy to run here, so this pins the one expression that decides the feed layout.
        # If a channel stopped writing a versioned feed, both publishers' archive check would fail only at release time.
        source = inspect.getsource(bundle.bundle_macos)
        self.assertIn('versioned=args.channel in ("stable", "staging")', source)
        self.assertIn("write_macos_update_feed(", source)


class ConfigAndGeneratorTests(unittest.TestCase):
    def test_appimagetool_download_must_match_its_pinned_sha256(self):
        from unittest import mock

        with tempfile.TemporaryDirectory() as home:
            env = {"XDG_CACHE_HOME": home, "PATH": ""}
            cached = Path(home) / "takeaway" / f"appimagetool-{bundle.APPIMAGETOOL_VERSION}-x86_64.AppImage"
            cached.parent.mkdir(parents=True)
            # A cached copy with the wrong bytes is never trusted.
            cached.write_bytes(b"stale")
            fetched = []

            def fake_download(url, path):
                fetched.append(url)
                Path(path).write_bytes(b"not the pinned release")

            with mock.patch.object(bundle.urllib.request, "urlretrieve", fake_download):
                with self.assertRaises(SystemExit) as stopped:
                    bundle.find_or_fetch_appimagetool("x86_64", env=env)
            self.assertIn("pinned SHA-256", str(stopped.exception))
            self.assertEqual(len(fetched), 1)
            self.assertIn(f"/download/{bundle.APPIMAGETOOL_VERSION}/", fetched[0])
            self.assertFalse(cached.with_suffix(".tmp").exists())

    def test_load_config_merges_channel_and_target_configs(self):
        arm_stable = bundle.load_config("stable", "aarch64-apple-darwin")
        self.assertEqual(arm_stable["productName"], "Takeaway")
        self.assertEqual(arm_stable["mainBinaryName"], "takeaway")
        self.assertEqual(
            arm_stable["identifier"], "ai.theconveniencestore.takeaway.stable"
        )
        self.assertEqual(bundle.deep_link_schemes(arm_stable), ["takeaway"])
        self.assertEqual(
            arm_stable["updater"]["endpoints"],
            ["https://takeaway-downloads.theconveniencestore.ai/latest.json"],
        )
        # Every local speech model runs on Core ML; the 102 MB MLX shader library is never loaded.
        for channel in ("stable", "staging", "nightly"):
            for target in ("aarch64-apple-darwin", "x86_64-apple-darwin"):
                files = bundle.load_config(channel, target)["bundle"]["macOS"]["files"]
                self.assertFalse(
                    any("metallib" in path for path in files), (channel, target)
                )

        linux_stable = bundle.load_config("stable", "x86_64-unknown-linux-gnu")
        deb = linux_stable["bundle"]["linux"]["deb"]
        self.assertIn("libgtk-3-0", deb["depends"])

    def test_build_macos_info_plist_sets_version_schemes_and_omits_lsuielement(self):
        config = bundle.load_config("stable", "aarch64-apple-darwin")
        info = bundle.build_macos_info_plist(config, "2.1.0")
        self.assertEqual(
            info["CFBundleIdentifier"], "ai.theconveniencestore.takeaway.stable"
        )
        self.assertEqual(info["CFBundleExecutable"], "takeaway")
        self.assertEqual(info["CFBundleName"], "Takeaway")
        self.assertEqual(info["CFBundleDisplayName"], "Takeaway")
        self.assertEqual(info["CFBundleShortVersionString"], "2.1.0")
        self.assertEqual(info["CFBundleVersion"], "2.1.0")
        self.assertEqual(info["LSMinimumSystemVersion"], "15.0")
        self.assertEqual(
            info["CFBundleURLTypes"][0]["CFBundleURLSchemes"],
            ["takeaway"],
        )
        self.assertNotIn("LSUIElement", info)

    def test_render_linux_desktop_entry_and_deb_control(self):
        config = bundle.load_config("stable", "x86_64-unknown-linux-gnu")
        deb_desktop = bundle.render_linux_desktop_entry(config, "deb")
        self.assertIn("Exec=/usr/bin/takeaway %u\n", deb_desktop)
        self.assertIn("StartupWMClass=takeaway", deb_desktop)
        self.assertIn("MimeType=x-scheme-handler/takeaway;", deb_desktop)

        appimage_desktop = bundle.render_linux_desktop_entry(config, "appimage")
        self.assertIn("Exec=takeaway %u\n", appimage_desktop)
        self.assertNotIn("Exec=/usr/bin/takeaway", appimage_desktop)
        self.assertIn("StartupWMClass=takeaway", appimage_desktop)
        self.assertIn(
            "MimeType=x-scheme-handler/takeaway;",
            appimage_desktop,
        )

        with self.assertRaises(ValueError):
            bundle.render_linux_desktop_entry(config, "rpm")

        control = bundle.render_deb_control(config, "2.1.0", "amd64", 42000)
        self.assertIn("Package: takeaway\n", control)
        self.assertIn("Version: 2.1.0\n", control)
        self.assertIn("Architecture: amd64\n", control)
        self.assertNotIn("Provides:", control)
        self.assertIn(
            "Recommends: libvulkan1, mesa-vulkan-drivers | vulkan-icd\n", control
        )

    def test_render_nsis_script_handles_updater_flags_and_url_schemes(self):
        config = bundle.load_config("stable", "x86_64-pc-windows-msvc")
        script = bundle.render_nsis_script(
            config,
            "2.1.0",
            Path("/stage"),
            Path("/out/Takeaway_2.1.0_x64-setup.exe"),
            Path("/icons/icon.ico"),
        )
        for expected in (
            'Name "Takeaway"',
            'OutFile "/out/Takeaway_2.1.0_x64-setup.exe"',
            '${GetOptions} $R0 "/P" $R1',
            '${GetOptions} $R0 "/R" $R1',
            '${GetOptions} $R0 "/UPDATE" $R1',
            '${GetOptions} $R0 "/ARGS" $R1',
            'taskkill /F /IM "takeaway.exe"',
            'WriteRegStr HKCU "Software\\Classes\\takeaway" "URL Protocol" ""',
            'WriteUninstaller "$INSTDIR\\uninstall.exe"',
        ):
            self.assertIn(expected, script)

    def test_patch_bundle_type_marker_patches_once_and_preserves_prestamped_binary(
        self,
    ):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "app"
            binary.write_bytes(b"prefix__TAKEAWAY_BUNDLE_TYPE_VAR_UNKsuffix")
            self.assertTrue(bundle.patch_bundle_type_marker(binary, "nsis"))
            patched = binary.read_bytes()
            self.assertEqual(patched, b"prefix__TAKEAWAY_BUNDLE_TYPE_VAR_NSSsuffix")
            # Re-running on an already-stamped binary (e.g. Authenticode-signed Windows exe) is a no-op.
            self.assertFalse(bundle.patch_bundle_type_marker(binary, "nsis"))
            self.assertEqual(binary.read_bytes(), patched)

            missing = Path(tmp) / "missing"
            missing.write_bytes(b"no-marker-here")
            with self.assertRaises(SystemExit):
                bundle.patch_bundle_type_marker(missing, "deb")

    def test_sign_updater_artifact_uses_custom_signer_and_requires_non_empty_sig(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            artifact = root / "Takeaway.app.tar.gz"
            artifact.write_bytes(b"archive")
            signer = root / "fake-signer.py"
            signer.write_text(
                "#!/usr/bin/env python3\n"
                "import sys\n"
                "from pathlib import Path\n"
                "import os\n"
                "p = Path(sys.argv[1])\n"
                "p.with_name(p.name + '.sig').write_text(os.environ['UPDATER_RELEASE_VERSION'] + '\\n')\n"
            )
            signer.chmod(0o755)
            sig = bundle.sign_updater_artifact(
                artifact,
                version="1.2.3",
                env={**os.environ, "UPDATER_SIGNER": f"{sys.executable} {signer}"},
            )
            self.assertEqual(sig, artifact.with_name(artifact.name + ".sig"))
            self.assertEqual(sig.read_text(), "1.2.3\n")

    @unittest.skipUnless(shutil.which("zstd"), "zstd not installed")
    def test_the_update_archive_is_written_as_gzip_and_zstd_of_the_same_app(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app = root / "Takeaway.app"
            (app / "Contents").mkdir(parents=True)
            (app / "Contents" / "Info.plist").write_text("<plist/>")
            gz = root / "out" / "Takeaway.app.tar.gz"
            zst = bundle.create_macos_updater_tarball(app, gz)
            self.assertEqual(zst, root / "out" / "Takeaway.app.tar.zst")
            listing = lambda *cmd: subprocess.run(cmd, capture_output=True, check=True).stdout
            from_zst = subprocess.run(
                ["zstd", "-dc", "--long=27", str(zst)], capture_output=True, check=True
            ).stdout
            names = subprocess.run(
                ["tar", "-tf", "-"], input=from_zst, capture_output=True, check=True
            ).stdout
            self.assertEqual(names, listing("tar", "-tzf", str(gz)))

    # Dry run of a signed release. shortcut: needs updater-core's sign/verify binaries and an
    # unencrypted minisign (Ed25519) test key pair, so CI skips it; run it before changing the
    # feed or signing (minisign 2.x CLI keys use another format the updater rejects).
    @unittest.skipUnless(
        shutil.which("zstd")
        and os.environ.get("UPDATER_TOOLS_DIR")
        and os.environ.get("UPDATER_TEST_KEYS"),
        "needs zstd, UPDATER_TOOLS_DIR (sign/verify-updater-*) and UPDATER_TEST_KEYS",
    )
    def test_the_feed_lists_gzip_and_zstd_archives_that_both_verify(self):
        tools = Path(os.environ["UPDATER_TOOLS_DIR"])
        keys = Path(os.environ["UPDATER_TEST_KEYS"])
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            shutil.copy(keys / "key.pub", root / "key.pub")
            shutil.copy(keys / "key.sec", root / "key.sec")
            config = bundle.load_config("staging", "aarch64-apple-darwin")
            config["updater"]["pubkey"] = base64.b64encode(
                (root / "key.pub").read_bytes()
            ).decode()
            (root / "config.json").write_text(json.dumps(config))
            app = root / "Takeaway Staging.app"
            (app / "Contents").mkdir(parents=True)
            (app / "Contents" / "Info.plist").write_text("<plist/>")
            gz = root / "macos" / "Takeaway Staging.app.tar.gz"
            zst = bundle.create_macos_updater_tarball(app, gz)
            env = {
                **os.environ,
                "UPDATER_SIGNER": str(tools / "sign-updater-artifact"),
                "UPDATER_SIGNING_PRIVATE_KEY_PATH": str(root / "key.sec"),
            }
            for archive in (gz, zst):
                bundle.sign_updater_artifact(archive, version="1.2.3", env=env)
            feed = json.loads(
                bundle.write_macos_update_feed(
                    config, "aarch64-apple-darwin", "1.2.3", gz, root / "update"
                ).read_text()
            )
            self.assertEqual(
                set(feed["platforms"]), {"darwin-aarch64", "darwin-aarch64-zst"}
            )
            for key, entry in feed["platforms"].items():
                published = root / "update" / entry["url"].rsplit("/", 1)[-1]
                (root / "feed.sig").write_text(entry["signature"])
                subprocess.run(
                    [
                        tools / "verify-updater-signature",
                        published,
                        root / "feed.sig",
                        root / "config.json",
                    ],
                    check=True,
                )

    def test_entitlements_grant_only_what_the_app_and_recorder_use(self):
        app = plistlib.loads((bundle.PACKAGING / "Entitlements.plist").read_bytes())
        self.assertEqual(
            set(app),
            {
                "com.apple.security.device.audio-input",
                "com.apple.security.personal-information.calendars",
            },
        )
        helper = plistlib.loads((bundle.PACKAGING / bundle.HELPER_ENTITLEMENTS).read_bytes())
        self.assertEqual(helper, {"com.apple.security.device.audio-input": True})
        info = plistlib.loads((bundle.PACKAGING / "Info.plist").read_bytes())
        self.assertNotIn("NSContactsUsageDescription", info)

    def test_write_macos_update_feed_points_at_the_archive_beside_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root / "Takeaway Staging.app.tar.gz"
            archive.write_bytes(b"archive")
            archive.with_name(archive.name + ".sig").write_text("c2lnbmF0dXJl\n")
            config = bundle.load_config("staging", "aarch64-apple-darwin")
            feed_path = bundle.write_macos_update_feed(
                config, "aarch64-apple-darwin", "1.2.3", archive, root / "update"
            )
            self.assertEqual(feed_path, root / "update" / "latest.json")
            feed = json.loads(feed_path.read_text())
            self.assertEqual(feed["version"], "1.2.3")
            self.assertRegex(feed["pub_date"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
            self.assertEqual(
                feed["platforms"],
                {
                    "darwin-aarch64": {
                        "url": "https://takeaway-staging.theconveniencestore.ai/Takeaway-Staging.app.tar.gz",
                        "signature": "c2lnbmF0dXJl",
                    }
                },
            )
            self.assertEqual(
                (root / "update" / "Takeaway-Staging.app.tar.gz").read_bytes(),
                b"archive",
            )

            # With a signed zstd archive beside it, the feed adds a "-zst" key for newer builds
            # and leaves the gzip entry older builds read exactly as it was.
            zst = root / "Takeaway Staging.app.tar.zst"
            zst.write_bytes(b"zstd archive")
            zst.with_name(zst.name + ".sig").write_text("enN0ZA==\n")
            both = json.loads(
                bundle.write_macos_update_feed(
                    config, "aarch64-apple-darwin", "1.2.3", archive, root / "both"
                ).read_text()
            )["platforms"]
            self.assertEqual(
                both["darwin-aarch64-zst"],
                {
                    "url": "https://takeaway-staging.theconveniencestore.ai/Takeaway-Staging.app.tar.zst",
                    "signature": "enN0ZA==",
                },
            )
            self.assertEqual(both["darwin-aarch64"], feed["platforms"]["darwin-aarch64"])
            self.assertEqual(
                (root / "both" / "Takeaway-Staging.app.tar.zst").read_bytes(), b"zstd archive"
            )
            zst.unlink()

            stable = bundle.load_config("stable", "aarch64-apple-darwin")
            stable_feed = bundle.write_macos_update_feed(
                stable,
                "aarch64-apple-darwin",
                "1.2.3",
                archive,
                root / "stable",
                versioned=True,
            )
            self.assertEqual(stable_feed, root / "stable" / "latest.json")
            stable_platforms = json.loads(stable_feed.read_text())["platforms"]
            # The overwritten root archive would fail an update found before the next publish.
            self.assertEqual(
                stable_platforms["darwin-aarch64"]["url"],
                "https://takeaway-downloads.theconveniencestore.ai/releases/1.2.3/Takeaway.app.tar.gz",
            )
            self.assertTrue((root / "stable" / "Takeaway.app.tar.gz").is_file())

            nightly = bundle.load_config("nightly", "aarch64-apple-darwin")
            self.assertIsNone(
                bundle.write_macos_update_feed(
                    nightly, "aarch64-apple-darwin", "1.2.3", archive, root / "nightly"
                )
            )

    def test_notarize_macos_app_refuses_a_required_notarisation_without_credentials(
        self,
    ):
        app = Path("Takeaway.app")
        with self.assertRaisesRegex(SystemExit, "must be notarised"):
            bundle.notarize_macos_app(app, {"APPLE_ID": "a@example.com"}, required=True)
        # Ad-hoc and staging builds still bundle without Apple credentials.
        self.assertIsNone(bundle.notarize_macos_app(app, {}))

    def test_verify_macos_signature_reads_the_team_as_codesign_prints_it(self):
        config = bundle.load_config("stable", "aarch64-apple-darwin")
        entitlements = (
            bundle.PACKAGING / config["bundle"]["macOS"]["entitlements"]
        ).read_text()
        # codesign quotes a team that starts with a digit, not one that starts with a letter.
        for team, printed, ok in [
            ("SKPPFK72C6", "SKPPFK72C6", True),
            ("89PS65RKC6", '"89PS65RKC6"', True),
            ("SKPPFK72C6", "Q6L2SF6YDW", False),
        ]:
            outputs = {
                "--verify": SimpleNamespace(returncode=0, stderr=""),
                "-dvvv": SimpleNamespace(
                    stderr=f"Identifier={config['identifier']}\n"
                    "CodeDirectory v=20500 flags=0x10000(runtime)\n"
                    f"TeamIdentifier={team}\n"
                ),
                "--entitlements": SimpleNamespace(stdout=entitlements),
                "-r-": SimpleNamespace(
                    stdout=f'designated => identifier "{config["identifier"]}" and '
                    "anchor apple generic and "
                    "certificate 1[field.1.2.840.113635.100.6.2.6] /* exists */ and "
                    "certificate leaf[field.1.2.840.113635.100.6.1.13] /* exists */ and "
                    f"certificate leaf[subject.OU] = {printed}\n"
                ),
            }
            checks = bundle.Checks()
            with mock.patch.object(
                bundle,
                "run",
                side_effect=lambda *command: next(
                    out for flag, out in outputs.items() if flag in command
                ),
            ):
                bundle.verify_macos_signature(
                    config, SimpleNamespace(team_id=team), Path("Takeaway.app"), checks
                )
            with self.subTest(team=team, printed=printed):
                self.assertEqual(checks.failures == [], ok, checks.failures)

    def test_check_binary_keeps_release_secrets_from_the_app(self):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "takeaway"
            log = Path(tmp) / "env.json"
            binary.write_text(
                f"#!{sys.executable}\n# --print-package\n"
                "import json, os, sys\n"
                "open(os.environ['TEST_ENV_LOG'], 'w').write(json.dumps(sorted(os.environ)))\n"
                "sys.exit(1)\n"
            )
            binary.chmod(0o755)
            secrets = {name: "secret" for name in bundle.RELEASE_SECRETS}
            with mock.patch.dict(os.environ, {**secrets, "TEST_ENV_LOG": str(log)}):
                bundle.check_binary(binary, {}, make_args(Path(tmp)), bundle.Checks())
            seen = set(json.loads(log.read_text()))
            self.assertIn("TEST_ENV_LOG", seen)
            self.assertFalse(seen & bundle.RELEASE_SECRETS)

    def test_bundle_linux_shared_libs_copies_libthai_transitive_and_libkeyutils_while_skipping_host_libs(
        self,
    ):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sys_lib = root / "syslib"
            sys_lib.mkdir()
            appdir = root / "Takeaway.AppDir"
            exe = appdir / "usr/bin/takeaway"
            exe.parent.mkdir(parents=True)
            exe.write_bytes(b"elf")

            libs = {}
            for name in (
                "libpango-1.0.so.0",
                "libthai.so.0",
                "libdatrie.so.1",
                "libkrb5.so.3",
                "libkeyutils.so.1",
                "libc.so.6",
                "libwayland-client.so.0",
                "libpipewire-0.3.so.0",
                "libEGL.so.1",
            ):
                path = sys_lib / name
                path.write_bytes(name.encode())
                libs[name] = path

            deps = {
                exe.name: [
                    "libpango-1.0.so.0",
                    "libkrb5.so.3",
                    "libc.so.6",
                    "libwayland-client.so.0",
                    "libpipewire-0.3.so.0",
                    "libEGL.so.1",
                ],
                "libpango-1.0.so.0": ["libthai.so.0", "libc.so.6"],
                "libthai.so.0": ["libdatrie.so.1", "libc.so.6"],
                "libdatrie.so.1": ["libc.so.6"],
                "libkrb5.so.3": ["libkeyutils.so.1", "libc.so.6"],
                "libkeyutils.so.1": ["libc.so.6"],
            }

            def fake_run(cmd, capture_output=False, text=False, check=False):
                target_name = Path(cmd[1]).name
                lines = [
                    f"\t{dep} => {libs[dep]} (0x00007f0000000000)"
                    for dep in deps.get(target_name, [])
                ]
                return mock.Mock(returncode=0, stdout="\n".join(lines) + "\n")

            def fake_which(name):
                return "/usr/bin/ldd" if name == "ldd" else None

            with (
                mock.patch.object(bundle.shutil, "which", side_effect=fake_which),
                mock.patch.object(bundle.subprocess, "run", side_effect=fake_run),
            ):
                bundle.bundle_linux_shared_libs(appdir, [exe])

            bundled = {p.name for p in (appdir / "usr/lib").iterdir()}
            self.assertEqual(
                bundled,
                {
                    "libpango-1.0.so.0",
                    "libthai.so.0",
                    "libdatrie.so.1",
                    "libkrb5.so.3",
                    "libkeyutils.so.1",
                },
            )


class VerifyLinuxAppImageTests(unittest.TestCase):
    def test_host_arch_extract_verifies_appimage_and_preserves_artifact_mode(self):
        with tempfile.TemporaryDirectory() as tmp:
            bundle_dir = Path(tmp) / "bundle"
            appimage_dir = bundle_dir / "appimage"
            appimage_dir.mkdir(parents=True)
            appimage = appimage_dir / "Takeaway Staging_1.5.0_amd64.AppImage"
            write_self_extracting_appimage(
                appimage,
                product="Takeaway Staging",
                exe="takeaway-staging",
                channel="staging",
                version="1.5.0",
                bundle_type="AppImage",
            )
            before_mode = stat.S_IMODE(appimage.stat().st_mode)
            self.assertEqual(before_mode, 0o644)

            checks = bundle.Checks()
            seen_env = {}
            real_check_binary = bundle.check_binary

            def spy_check_binary(binary, expected, args, chk, extra_env=None):
                seen_env["extra_env"] = extra_env
                real_check_binary(binary, expected, args, chk, extra_env=extra_env)

            env_log = Path(tmp) / "env.json"
            with (
                mock.patch.dict(
                    os.environ,
                    {
                        "TAKEAWAY_NATIVE_RESOURCES": "/stale/resources",
                        "APPDIR": "/stale/appdir",
                        "APPIMAGE": "/stale/appimage",
                        "TEST_ENV_LOG": str(env_log),
                    },
                ),
                mock.patch.object(bundle, "can_run_linux_target", return_value=True),
                mock.patch.object(bundle, "check_binary", side_effect=spy_check_binary),
            ):
                bundle.verify_linux(
                    make_config(),
                    make_args(bundle_dir),
                    checks,
                )

            self.assertEqual(checks.failures, [])
            self.assertEqual(stat.S_IMODE(appimage.stat().st_mode), 0o644)
            self.assertIsNotNone(seen_env["extra_env"])
            self.assertTrue(seen_env["extra_env"]["APPDIR"].endswith("squashfs-root"))
            self.assertEqual(
                Path(seen_env["extra_env"]["APPIMAGE"]), appimage.resolve()
            )
            child_env = json.loads(env_log.read_text())
            self.assertEqual(child_env["APPDIR"], seen_env["extra_env"]["APPDIR"])
            self.assertEqual(child_env["APPIMAGE"], seen_env["extra_env"]["APPIMAGE"])
            self.assertIsNone(child_env["TAKEAWAY_NATIVE_RESOURCES"])

    def test_host_arch_reports_unpatched_marker_missing_sidecar_and_missing_resource(
        self,
    ):
        with tempfile.TemporaryDirectory() as tmp:
            bundle_dir = Path(tmp) / "bundle"
            appimage_dir = bundle_dir / "appimage"
            appimage_dir.mkdir(parents=True)
            appimage = appimage_dir / "Takeaway Staging_1.5.0_amd64.AppImage"
            write_self_extracting_appimage(
                appimage,
                product="Takeaway Staging",
                exe="takeaway-staging",
                channel="staging",
                version="1.5.0",
                bundle_type=None,
                include_sidecar=False,
                include_resource=False,
            )

            checks = bundle.Checks()
            with mock.patch.object(bundle, "can_run_linux_target", return_value=True):
                bundle.verify_linux(
                    make_config(),
                    make_args(bundle_dir),
                    checks,
                )

            joined = "\n".join(checks.failures)
            self.assertIn("package type", joined)
            self.assertIn("takeaway-cli", joined)
            self.assertIn("Missing /usr/lib/Takeaway Staging", joined)

    def test_cross_arch_unsquashfs_fallback_checks_offset_and_bundle_marker(self):
        for marker, expect_ok in [
            (b"__TAKEAWAY_BUNDLE_TYPE_VAR_APP", True),
            (b"__TAKEAWAY_BUNDLE_TYPE_VAR_UNK", False),
        ]:
            with self.subTest(marker=marker):
                with tempfile.TemporaryDirectory() as tmp:
                    tmp_path = Path(tmp)
                    bundle_dir = tmp_path / "bundle"
                    appimage_dir = bundle_dir / "appimage"
                    appimage_dir.mkdir(parents=True)
                    appimage = appimage_dir / "Takeaway Staging_1.5.0_aarch64.AppImage"

                    elf = bytearray(128)
                    elf[0:4] = b"\x7fELF"
                    elf[4] = 2
                    elf[5] = 1
                    struct.pack_into("<Q", elf, 40, 64)
                    struct.pack_into("<HH", elf, 58, 64, 1)
                    appimage.write_bytes(
                        bytes(elf) + b"hsqs_synthetic_squashfs_payload"
                    )

                    payload_dir = tmp_path / "payload"
                    write_fake_appdir_contents(
                        payload_dir,
                        product="Takeaway Staging",
                        exe="takeaway-staging",
                        channel="staging",
                        version="1.5.0",
                        bundle_type="AppImage",
                        marker=marker,
                    )

                    bin_dir = tmp_path / "fakebin"
                    bin_dir.mkdir()
                    offset_log = tmp_path / "seen_offset.txt"
                    fake_unsquashfs = bin_dir / "unsquashfs"
                    fake_unsquashfs.write_text(
                        f"""#!/usr/bin/env python3
import shutil, sys
from pathlib import Path
args = sys.argv[1:]
dest = Path(args[args.index("-d") + 1])
offset = args[args.index("-o") + 1]
Path({str(offset_log)!r}).write_text(offset)
if dest.exists():
    shutil.rmtree(dest)
shutil.copytree({str(payload_dir)!r}, dest)
"""
                    )
                    fake_unsquashfs.chmod(0o755)

                    checks = bundle.Checks()
                    with (
                        mock.patch.dict(
                            os.environ,
                            {"PATH": f"{bin_dir}:{os.environ.get('PATH', '')}"},
                        ),
                        mock.patch.object(
                            bundle, "can_run_linux_target", return_value=False
                        ),
                    ):
                        bundle.verify_linux(
                            make_config(),
                            make_args(bundle_dir, target="aarch64-unknown-linux-gnu"),
                            checks,
                        )

                    self.assertEqual(offset_log.read_text(), "128")
                    if expect_ok:
                        self.assertEqual(checks.failures, [])
                    else:
                        self.assertTrue(
                            any(
                                "__TAKEAWAY_BUNDLE_TYPE_VAR_APP" in failure
                                for failure in checks.failures
                            ),
                            checks.failures,
                        )

    def test_rejects_non_executable_or_directory_apprun(self):
        for label, kwargs, expected_fragment in [
            ("non_executable", {"apprun_mode": 0o644}, "not executable"),
            (
                "directory",
                {"apprun_is_dir": True},
                "Missing AppRun launcher file",
            ),
        ]:
            with self.subTest(case=label):
                with tempfile.TemporaryDirectory() as tmp:
                    bundle_dir = Path(tmp) / "bundle"
                    appimage_dir = bundle_dir / "appimage"
                    appimage_dir.mkdir(parents=True)
                    appimage = appimage_dir / "Takeaway Staging_1.5.0_amd64.AppImage"
                    write_self_extracting_appimage(
                        appimage,
                        product="Takeaway Staging",
                        exe="takeaway-staging",
                        channel="staging",
                        version="1.5.0",
                        bundle_type="AppImage",
                        **kwargs,
                    )

                    checks = bundle.Checks()
                    with mock.patch.object(
                        bundle, "can_run_linux_target", return_value=True
                    ):
                        bundle.verify_linux(
                            make_config(),
                            make_args(bundle_dir),
                            checks,
                        )

                    self.assertTrue(
                        any(
                            expected_fragment in failure for failure in checks.failures
                        ),
                        checks.failures,
                    )

    def test_verify_linux_enforces_deb_absolute_and_appimage_relative_desktop_exec(
        self,
    ):
        config = make_config()
        deb_desktop = bundle.render_linux_desktop_entry(config, "deb")
        appimage_desktop = bundle.render_linux_desktop_entry(config, "appimage")

        # AppImage must reject an absolute /usr/bin Exec line.
        with tempfile.TemporaryDirectory() as tmp:
            bundle_dir = Path(tmp) / "bundle"
            appimage_dir = bundle_dir / "appimage"
            appimage_dir.mkdir(parents=True)
            appimage = appimage_dir / "Takeaway Staging_1.5.0_amd64.AppImage"
            write_self_extracting_appimage(
                appimage,
                product="Takeaway Staging",
                exe="takeaway-staging",
                channel="staging",
                version="1.5.0",
                bundle_type="AppImage",
                desktop_entry=deb_desktop,
            )

            checks = bundle.Checks()
            with mock.patch.object(bundle, "can_run_linux_target", return_value=True):
                bundle.verify_linux(config, make_args(bundle_dir), checks)

            self.assertTrue(
                any(
                    "Exec=takeaway-staging %u" in failure for failure in checks.failures
                ),
                checks.failures,
            )

        # .deb must accept Exec=/usr/bin/<exe> %u and reject bare Exec=<exe> %u.
        for label, rendered_desktop, expect_ok in [
            ("deb_absolute_exec", deb_desktop, True),
            ("deb_relative_exec", appimage_desktop, False),
        ]:
            with self.subTest(case=label), tempfile.TemporaryDirectory() as tmp:
                tmp_path = Path(tmp)
                bundle_dir = tmp_path / "bundle"
                deb_dir = bundle_dir / "deb"
                deb_dir.mkdir(parents=True)
                (deb_dir / "Takeaway Staging_1.5.0_amd64.deb").write_bytes(b"deb")

                def fake_run(*command):
                    field_name = command[-1]
                    stdout = "1.5.0\n" if field_name == "Version" else "\n"
                    return mock.Mock(returncode=0, stdout=stdout, stderr="")

                def fake_extract(cmd, check=False):
                    root = Path(cmd[-1])
                    write_fake_appdir_contents(
                        root,
                        product="Takeaway Staging",
                        exe="takeaway-staging",
                        channel="staging",
                        version="1.5.0",
                        bundle_type="Deb",
                        marker=b"__TAKEAWAY_BUNDLE_TYPE_VAR_DEB",
                        desktop_entry=rendered_desktop,
                    )
                    return mock.Mock(returncode=0)

                args = make_args(bundle_dir)
                args.bundles = "deb"
                checks = bundle.Checks()
                with (
                    mock.patch.object(bundle, "run", side_effect=fake_run),
                    mock.patch.object(
                        bundle.subprocess, "run", side_effect=fake_extract
                    ),
                    mock.patch.object(bundle, "check_binary"),
                ):
                    bundle.verify_linux(config, args, checks)

                if expect_ok:
                    self.assertEqual(checks.failures, [])
                else:
                    self.assertTrue(
                        any(
                            "Exec=/usr/bin/takeaway-staging %u" in failure
                            for failure in checks.failures
                        ),
                        checks.failures,
                    )


class MacOsMeetingHelperBundlingTests(unittest.TestCase):
    TARGET = "aarch64-apple-darwin"

    def _stage_helpers(self, root: Path, *, include_capture: bool = True):
        helpers_dir = root / "meeting-helpers"
        helpers_dir.mkdir(parents=True, exist_ok=True)
        if include_capture:
            capture = helpers_dir / bundle.MEETING_CAPTURE_BIN
            capture.write_bytes(b"capture-bin")
            capture.chmod(0o755)
        return helpers_dir

    def test_clean_signed_macos_release_succeeds_without_meeting_helpers_opt_in(self):
        config = make_config()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plan = bundle.resolve_meeting_helpers(
                config,
                self.TARGET,
                no_sign=False,
                helpers_dir=None,
            )
            self.assertIsNone(plan["capture_bin"])
            self.assertEqual(plan["missing"], [])

            contents = root / "Contents"
            (contents / "MacOS").mkdir(parents=True)
            signed_default_args = SimpleNamespace(
                channel="staging",
                target=self.TARGET,
                version="1.5.0",
                no_sign=False,
                meeting_helpers=None,
            )
            ok = bundle.Checks()
            bundle.verify_macos_meeting_helpers(
                config, signed_default_args, contents, ok
            )
            self.assertEqual(ok.failures, [])

    def test_macos_direct_distribution_resolves_capture_helper_and_fails_closed_when_signed(
        self,
    ):
        config = make_config()
        with tempfile.TemporaryDirectory() as tmp:
            helpers_dir = self._stage_helpers(Path(tmp))
            plan = bundle.resolve_meeting_helpers(
                config,
                self.TARGET,
                no_sign=False,
                helpers_dir=helpers_dir,
            )
            self.assertEqual(
                plan["capture_bin"], helpers_dir / bundle.MEETING_CAPTURE_BIN
            )
            self.assertEqual(plan["missing"], [])

        with tempfile.TemporaryDirectory() as tmp:
            helpers_dir = self._stage_helpers(Path(tmp), include_capture=False)
            with self.assertRaises(SystemExit):
                bundle.resolve_meeting_helpers(
                    config,
                    self.TARGET,
                    no_sign=False,
                    helpers_dir=helpers_dir,
                )

    def test_macos_no_sign_tolerates_missing_capture_helper_and_skips_app_store(self):
        with tempfile.TemporaryDirectory() as tmp:
            helpers_dir = self._stage_helpers(Path(tmp), include_capture=False)
            plan = bundle.resolve_meeting_helpers(
                make_config(),
                self.TARGET,
                no_sign=True,
                helpers_dir=helpers_dir,
            )
            self.assertIsNone(plan["capture_bin"])

        with tempfile.TemporaryDirectory() as tmp:
            helpers_dir = self._stage_helpers(Path(tmp))
            app_store_config = {
                **make_config(),
                "identifier": bundle.APP_STORE_IDENTIFIER,
            }
            plan = bundle.resolve_meeting_helpers(
                app_store_config,
                self.TARGET,
                no_sign=False,
                helpers_dir=helpers_dir,
            )
            self.assertIsNone(plan["capture_bin"])

    def test_verify_macos_meeting_helpers_enforces_direct_vs_app_store_layout(self):
        with tempfile.TemporaryDirectory() as tmp:
            contents = Path(tmp) / "Contents"
            (contents / "MacOS").mkdir(parents=True)
            (contents / "MacOS/takeaway-meeting-capture").write_bytes(b"bin")

            signed_args = SimpleNamespace(
                channel="staging",
                target=self.TARGET,
                version="1.5.0",
                no_sign=False,
                meeting_helpers=Path(tmp) / "helpers",
            )
            ok = bundle.Checks()
            bundle.verify_macos_meeting_helpers(
                make_config(), signed_args, contents, ok
            )
            self.assertEqual(ok.failures, [])

            app_store_checks = bundle.Checks()
            bundle.verify_macos_meeting_helpers(
                {**make_config(), "identifier": bundle.APP_STORE_IDENTIFIER},
                signed_args,
                contents,
                app_store_checks,
            )
            self.assertEqual(len(app_store_checks.failures), 1)

    @unittest.skipUnless(
        sys.platform == "darwin" and shutil.which("cc"),
        "Requires macOS + cc for native Mach-O app bundle test",
    )
    def test_bundle_macos_end_to_end_layout_helpers_and_signing_order(self):
        host_arch = bundle.HOST_ARCH[os.uname().machine.lower()]
        target = f"{host_arch}-apple-darwin"
        config = bundle.load_config("staging", target)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # Compile a tiny real Mach-O executable that implements `--print-package`.
            src = root / "stub.c"
            src.write_text(
                r"""
#include <libgen.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
static const char MARKER[] = "__TAKEAWAY_BUNDLE_TYPE_VAR_UNK";
int main(int argc, char **argv) {
    if (argc < 2 || strcmp(argv[1], "--print-package") != 0) return 2;
    char resolved[PATH_MAX];
    if (!realpath(argv[0], resolved)) return 3;
    char macos[PATH_MAX], contents[PATH_MAX];
    strncpy(macos, resolved, sizeof(macos) - 1);
    macos[sizeof(macos) - 1] = '\0';
    char *slash = strrchr(macos, '/');
    if (slash) *slash = '\0';
    strncpy(contents, macos, sizeof(contents) - 1);
    contents[sizeof(contents) - 1] = '\0';
    slash = strrchr(contents, '/');
    if (slash) *slash = '\0';
    printf("{\"channel\":\"staging\",\"version\":\"1.5.0\",\"bundle_type\":\"App\","
           "\"resources\":\"%s/Resources\",\"executables\":\"%s\",\"marker\":\"%s\"}\n",
           contents, macos, MARKER);
    return 0;
}
"""
            )
            binary = root / "desktop-gpui"
            subprocess.run(["cc", "-O2", str(src), "-o", str(binary)], check=True)

            sidecars_dir = root / "sidecars"
            for sidecar in bundle.EXTERNAL_BIN["macos"]:
                path = sidecars_dir / f"{sidecar}-{target}"
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b"#!/bin/sh\nexit 0\n")
                path.chmod(0o755)

            helpers_dir = self._stage_helpers(root)
            release = root / "out" / target / "release"
            args = SimpleNamespace(
                channel="staging",
                target=target,
                version="1.5.0",
                binary=binary,
                no_sign=True,
                team_id=None,
                bundles="app,dmg",
                meeting_helpers=helpers_dir,
                bundle_dir=release / "bundle",
            )
            bundle.bundle_macos(
                config,
                args,
                release,
                {"app", "dmg"},
                sidecar_dirs=[sidecars_dir],
                env={**os.environ, "CI": "true"},
            )

            checks = bundle.Checks()
            bundle.verify_macos(config, args, checks)
            self.assertEqual(checks.failures, [])

            dmg_arch = "aarch64" if host_arch == "aarch64" else "x64"
            dmg = (
                release
                / "bundle"
                / "dmg"
                / f"{config['productName']}_1.5.0_{dmg_arch}.dmg"
            )
            self.assertTrue(dmg.is_file())

            app = release / "bundle" / "macos" / f"{config['productName']}.app"

            # Verify updater tarball has exactly one top-level `.app` entry (no `._*` AppleDouble).
            tarball = (
                release / "bundle" / "macos" / f"{config['productName']}.app.tar.gz"
            )
            with tarfile.open(tarball, "r:gz") as archive:
                top_levels = {
                    Path(m.name).parts[0] for m in archive.getmembers() if m.name
                }
            self.assertEqual(top_levels, {f"{config['productName']}.app"})

            # Verify signing mode signs capture helper with entitlements.
            signed_calls = []

            def spy_codesign(path, identity, entitlements=None):
                signed_calls.append((Path(path), identity, entitlements))

            args.no_sign = False
            with (
                mock.patch.object(bundle, "codesign_target", side_effect=spy_codesign),
                mock.patch.object(bundle, "notarize_macos_app"),
                mock.patch.object(
                    bundle,
                    "sign_updater_artifact",
                    side_effect=lambda p, env=None: p.with_name(
                        p.name + ".sig"
                    ).write_text("sig"),
                ),
            ):
                bundle.bundle_macos(
                    config,
                    args,
                    release,
                    {"app"},
                    sidecar_dirs=[sidecars_dir],
                    env={
                        **os.environ,
                        "APPLE_SIGNING_IDENTITY": "Developer ID Application: Test (ABCDE12345)",
                    },
                )

            signed_paths = [str(call[0]) for call in signed_calls]
            capture_calls = [
                c for c in signed_calls if c[0].name == bundle.MEETING_CAPTURE_BIN
            ]
            self.assertEqual(len(capture_calls), 1)
            self.assertIsNotNone(capture_calls[0][2])
            self.assertEqual(signed_calls[-1][0], app)
            self.assertIsNotNone(signed_calls[-1][2])

    def test_staged_dmg_size_mb_pads_payload_without_following_symlinks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            external = root / "external"
            external.mkdir()
            (external / "huge.bin").write_bytes(b"\x00" * (8 * 1024 * 1024))

            stage = root / "stage"
            stage.mkdir()
            (stage / "payload.bin").write_bytes(b"\x00" * (2 * 1024 * 1024))
            (stage / "Applications").symlink_to(external)

            self.assertEqual(bundle.staged_dmg_size_mb(stage), 66)


@unittest.skipUnless(
    sys.platform == "darwin"
    and shutil.which("cc")
    and shutil.which("nm")
    and shutil.which("strip"),
    "Requires macOS with cc, nm and strip",
)
class StripTests(unittest.TestCase):
    def test_strip_touches_only_the_copy_and_checks_the_limit(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "source.c"
            source.write_text(
                "__attribute__((noinline)) static int local_helper(int x) { return x + 1; }\n"
                "int main(void) { return local_helper(0); }\n"
            )
            binary = root / "binary"
            subprocess.run(["cc", "-O0", str(source), "-o", str(binary)], check=True)
            copy = root / "copy"
            shutil.copy2(binary, copy)
            source_symbols = executables.symbol_count(binary)
            self.assertGreater(executables.symbol_count(copy), 0)
            executables.strip_symbols(copy)
            self.assertEqual(executables.symbol_count(binary), source_symbols)
            self.assertLess(executables.symbol_count(copy), source_symbols)
            with mock.patch.object(
                executables, "symbol_count", side_effect=[1, executables.STRIP_SYMBOL_LIMIT + 1]
            ):
                with self.assertRaises(SystemExit):
                    executables.strip_symbols(copy)
            failed = subprocess.CompletedProcess(["strip"], 1, "", "boom")
            with mock.patch.object(
                executables, "symbol_count", return_value=1
            ), mock.patch.object(executables.subprocess, "run", return_value=failed):
                with self.assertRaises(SystemExit):
                    executables.strip_symbols(copy)


if __name__ == "__main__":
    unittest.main()
