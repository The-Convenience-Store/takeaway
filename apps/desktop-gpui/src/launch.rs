//! Launch arguments, and whose data this run uses.
//!
//! A sandbox run keeps an isolated profile directory. A channel run uses the installed app's
//! data for the channel CD compiled in, so an update keeps it. The channel
//! is compiled in rather than read at runtime so a stray environment variable can't point a
//! development build at real data.

use std::{ffi::OsString, path::PathBuf};

use takeaway_desktop_identity::{Channel, Locations};

use crate::platform::deeplinks::SCHEMES;

/// Set by CD for packaged builds; unset builds, including `cargo run` and tests, are sandboxed.
pub const COMPILED_CHANNEL: Option<&str> = option_env!("TAKEAWAY_CHANNEL");

const SANDBOX_DIRECTORY: &str = ".takeaway-sandbox";
const CRASH_REPORTER_SERVER_ARG: &str = "--crash-reporter-server";
const PRINT_PACKAGE_ARG: &str = "--print-package";
// `bundle.py verify` runs only a binary that holds the flag's literal bytes; a plain match arm
// compiles to integer compares in release builds and drops them.
#[used]
static PRINT_PACKAGE_ARG_BYTES: &str = PRINT_PACKAGE_ARG;

pub const HELP: &str = "Takeaway\nUsage: desktop-gpui [--profile DIRECTORY]\nDefault: $HOME/.takeaway-sandbox/library.sqlite\nUse only an isolated profile or a backup copy, never a live profile.";

#[derive(Debug, PartialEq)]
pub enum Launch {
    Help,
    /// A relaunch with `--crash-reporter-server` serves crash dumps; this
    /// app has no such helper, so that process exits without starting a second app.
    CrashReporter,
    /// `--print-package`: prints [`crate::platform::package::report`] for the bundle check.
    Package,
    Run {
        mode: Mode,
        urls: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    /// An isolated profile directory with this app's own layout.
    Sandbox(PathBuf),
    /// The data for this channel, in place.
    Channel(Channel),
}

/// Where this run keeps its data, for the views and services.
#[derive(Clone, Debug)]
pub struct Storage {
    /// The channel whose data this is; `None` for a sandbox profile.
    pub channel: Option<Channel>,
    /// Settings, models and this app's own files.
    pub root: PathBuf,
    /// Where `app.db` lives (`Locations::database_dir`); nightly keeps it in stable's folder.
    pub database_dir: PathBuf,
    /// Where a sandbox records that its profile moved. Channel data never moves.
    pub pointer: Option<PathBuf>,
}

impl Storage {
    /// The channel's data in place.
    pub fn channel(channel: Channel, locations: &Locations) -> Self {
        Self {
            channel: Some(channel),
            root: locations.base.clone(),
            database_dir: locations.database_dir.clone(),
            pointer: None,
        }
    }

    /// Notes, recordings and attachments. A channel run keeps them in its data folder itself; a
    /// sandbox profile keeps them in `vault`.
    pub fn vault(&self) -> PathBuf {
        match self.channel {
            Some(_) => self.root.clone(),
            None => self.root.join("vault"),
        }
    }
}

/// Accepts every argument the app is launched with: the login item's `--background` and
/// deep-link URLs on Windows and Linux. Unknown arguments are logged and ignored, so a relaunch never fails.
pub fn parse(
    args: impl IntoIterator<Item = OsString>,
    compiled_channel: Option<&str>,
    is_debug: bool,
    home: Option<PathBuf>,
) -> anyhow::Result<Launch> {
    let args: Vec<OsString> = args.into_iter().collect();
    if args.iter().any(|arg| {
        arg.to_str()
            .is_some_and(|arg| arg.starts_with(CRASH_REPORTER_SERVER_ARG))
    }) {
        return Ok(Launch::CrashReporter);
    }

    let mut profile = None;
    let mut urls = Vec::new();
    // Windows substitutes a link into the command line as raw text, so a quote in it splits off
    // more arguments. Nothing after a link or `--` is read as a flag.
    let mut links_only = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let Some(text) = arg.to_str() else {
            tracing::warn!(argument = ?arg, "ignoring a launch argument that is not UTF-8");
            continue;
        };
        if links_only || text == "--" || is_deep_link(text) {
            links_only = true;
            if is_deep_link(text) {
                urls.push(text.to_owned());
            } else if text != "--" {
                tracing::warn!(argument = text, "ignoring an argument after a link");
            }
            continue;
        }
        match text {
            "--help" => return Ok(Launch::Help),
            text if text == std::hint::black_box(PRINT_PACKAGE_ARG_BYTES) => {
                return Ok(Launch::Package);
            }
            "--profile" => {
                let directory = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--profile requires a directory"))?;
                profile = Some(PathBuf::from(directory));
            }
            // The app starts normally at login too; the flag only marks the login item.
            "--background" => {}
            text => tracing::warn!(argument = text, "ignoring an unknown launch argument"),
        }
    }

    let mode = match (profile, compiled_channel) {
        (Some(profile), _) => Mode::Sandbox(profile),
        (None, Some(name)) => {
            let channel = Channel::from_name(name)
                .ok_or_else(|| anyhow::anyhow!("This build names an unknown channel: {name}"))?;
            anyhow::ensure!(
                channel.matches_build(is_debug),
                "A {} build can't open the {name} channel's data. Pass --profile DIRECTORY.",
                if is_debug { "debug" } else { "release" },
            );
            Mode::Channel(channel)
        }
        (None, None) => Mode::Sandbox(
            home.ok_or_else(|| anyhow::anyhow!("No home directory; pass --profile DIRECTORY"))?
                .join(SANDBOX_DIRECTORY),
        ),
    };
    Ok(Launch::Run { mode, urls })
}

/// This launch's arguments for the process that replaces it. Its links were already handled,
/// so a restart drops them instead of opening them again.
pub fn relaunch_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    args.into_iter()
        .take_while(|arg| {
            !arg.to_str()
                .is_some_and(|arg| arg == "--" || is_deep_link(arg))
        })
        .collect()
}

fn is_deep_link(argument: &str) -> bool {
    argument
        .split_once(':')
        .is_some_and(|(scheme, _)| SCHEMES.contains(&scheme))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    fn run(values: &[&str], channel: Option<&str>, is_debug: bool) -> anyhow::Result<Launch> {
        parse(
            args(values),
            channel,
            is_debug,
            Some(PathBuf::from("/home/user")),
        )
    }

    fn sandbox(path: &str) -> Launch {
        Launch::Run {
            mode: Mode::Sandbox(PathBuf::from(path)),
            urls: vec![],
        }
    }

    #[test]
    fn unconfigured_builds_run_in_the_sandbox() {
        assert_eq!(
            run(&[], None, false).unwrap(),
            sandbox("/home/user/.takeaway-sandbox")
        );
        assert!(parse(args(&[]), None, true, None).is_err());
    }

    #[test]
    fn a_profile_always_runs_in_the_sandbox() {
        // Even over a compiled-in channel.
        assert_eq!(
            run(&["--profile", "/tmp/p"], Some("stable"), false).unwrap(),
            sandbox("/tmp/p")
        );
        assert!(run(&["--profile"], None, true).is_err());
    }

    #[test]
    fn channel_builds_use_their_channel_only_on_the_matching_build_kind() {
        let channel = |channel| Launch::Run {
            mode: Mode::Channel(channel),
            urls: vec![],
        };
        assert_eq!(
            run(&[], Some("stable"), false).unwrap(),
            channel(Channel::Stable)
        );
        assert_eq!(
            run(&[], Some("nightly"), false).unwrap(),
            channel(Channel::Nightly)
        );
        assert_eq!(
            run(&[], Some("staging"), true).unwrap(),
            channel(Channel::Staging)
        );
        assert_eq!(run(&[], Some("dev"), true).unwrap(), channel(Channel::Dev));

        for (name, is_debug) in [("stable", true), ("nightly", true), ("dev", false)] {
            assert!(run(&[], Some(name), is_debug).is_err(), "{name} {is_debug}");
        }
        assert!(run(&[], Some("beta"), false).is_err());
    }

    #[test]
    fn unknown_arguments_are_ignored_and_links_are_kept() {
        assert_eq!(
            run(
                &[
                    "--background",
                    "-psn_0_12345",
                    "--unknown",
                    "takeaway://onboarding-demo/complete",
                    "C:\\Users\\me",
                    "mailto:me@example.com",
                ],
                Some("stable"),
                false,
            )
            .unwrap(),
            Launch::Run {
                mode: Mode::Channel(Channel::Stable),
                urls: vec!["takeaway://onboarding-demo/complete".into()],
            }
        );
        assert_eq!(
            run(&["--background", "--help"], None, true).unwrap(),
            Launch::Help
        );
    }

    #[test]
    fn a_link_never_becomes_a_flag() {
        // How Windows splits `"<exe>" "%1"` for the link `takeaway://x" --profile "\\attacker\share`.
        for values in [
            &["takeaway://x", "--profile", "\\\\attacker\\share"][..],
            &["--", "takeaway://x", "--profile", "\\\\attacker\\share"][..],
            &["--", "--profile", "/tmp/p", "takeaway://x"][..],
        ] {
            assert_eq!(
                run(values, Some("stable"), false).unwrap(),
                Launch::Run {
                    mode: Mode::Channel(Channel::Stable),
                    urls: vec!["takeaway://x".into()],
                },
                "{values:?}"
            );
        }
    }

    #[test]
    fn a_restart_does_not_open_the_launch_link_again() {
        assert_eq!(
            relaunch_args(args(&[
                "--profile",
                "/tmp/p",
                "--background",
                "takeaway://onboarding-demo/complete",
                "--profile",
                "/tmp/attacker",
            ])),
            args(&["--profile", "/tmp/p", "--background"])
        );
    }

    #[test]
    fn a_crash_reporter_relaunch_exits() {
        for argument in [
            "--crash-reporter-server",
            "--crash-reporter-server=/tmp/socket",
        ] {
            assert_eq!(
                run(&["--help", argument], Some("stable"), true).unwrap(),
                Launch::CrashReporter
            );
        }
    }

    #[test]
    fn print_package_flag_stays_in_binary_for_bundle_verification() {
        let flag = ["--print", "package"].join("-");
        assert_eq!(
            run(&[&flag], Some("staging"), false).unwrap(),
            Launch::Package
        );
        let binary = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        assert!(
            binary
                .windows(flag.len())
                .any(|window| window == flag.as_bytes()),
            "compiled binary must retain {flag} bytes for bundle.py verify"
        );
    }

    /// The global base (settings, models) and vault base (notes, recordings,
    /// attachments) are both the settings base; nightly's differs from the database folder.
    #[test]
    fn channel_files_live_in_the_channel_base() {
        let data = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        for channel in [
            Channel::Dev,
            Channel::Staging,
            Channel::Nightly,
            Channel::Stable,
        ] {
            let is_debug = channel == Channel::Dev;
            let base = takeaway_storage::global::compute_default_base_in(
                data.path(),
                channel.identifier(),
                is_debug,
            );
            let locations =
                Locations::resolve_in(data.path(), local.path(), channel.identifier(), is_debug);
            let storage = Storage::channel(channel, &locations);
            assert_eq!(storage.root, base, "{channel:?}");
            assert_eq!(storage.database_dir, locations.database_dir, "{channel:?}");
            assert_eq!(storage.vault(), base, "{channel:?}");
            assert_eq!(storage.pointer, None);
        }
        let sandbox = Storage {
            channel: None,
            root: PathBuf::from("/profile"),
            database_dir: PathBuf::from("/profile"),
            pointer: None,
        };
        assert_eq!(sandbox.vault(), PathBuf::from("/profile/vault"));
    }
}
