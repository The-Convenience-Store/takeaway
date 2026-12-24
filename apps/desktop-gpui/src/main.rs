use std::path::PathBuf;

use desktop_gpui::launch::{self, Launch, Mode, Storage};
use desktop_gpui::{application::ApplicationView, workspace::assets::Assets};
use desktop_gpui::{
    native_events::{MenuState, NativeEvents},
    platform::{
        package::{self, AppIds},
        windows::WindowIdentity,
    },
    ui::theme::UiFonts,
};
use desktop_runtime::{Profile, RuntimeHandle, Startup};
use futures::StreamExt;
use gpui::AppContext;
use takeaway_desktop_identity::Locations;
use tracing_subscriber::prelude::*;

fn main() -> anyhow::Result<()> {
    let (mode, urls) = match launch::parse(
        std::env::args_os().skip(1),
        launch::COMPILED_CHANNEL,
        cfg!(debug_assertions),
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from),
    )? {
        Launch::Help => {
            println!("{}", launch::HELP);
            return Ok(());
        }
        Launch::CrashReporter => return Ok(()),
        Launch::Package => {
            println!("{}", package::report());
            return Ok(());
        }
        Launch::Run { mode, urls } => (mode, urls),
    };
    // Before an update can replace it: a deb update leaves `/proc/self/exe` deleted.
    desktop_gpui::platform::windows::remember_launch(
        package::launch_executable().ok(),
        launch::relaunch_args(std::env::args_os().skip(1)),
    );
    let (storage, database, login_profile) = match mode {
        Mode::Sandbox(launch_profile) => {
            let pointer = launch_profile.with_extension("storage.json");
            let profile = if pointer.exists() {
                let path: PathBuf = serde_json::from_slice(&std::fs::read(&pointer)?)?;
                anyhow::ensure!(
                    path.is_absolute() && path.is_dir(),
                    "Stored native profile location is not available"
                );
                path
            } else {
                launch_profile.clone()
            };
            let database = profile.join("library.sqlite");
            let storage = Storage {
                channel: None,
                root: profile.clone(),
                database_dir: profile,
                pointer: Some(pointer),
            };
            (storage, database, launch_profile)
        }
        Mode::Channel(channel) => {
            let locations = Locations::resolve(channel.identifier())
                .ok_or_else(|| anyhow::anyhow!("The application data directory is unavailable"))?;
            let storage = Storage::channel(channel, &locations);
            let root = storage.root.clone();
            (storage, locations.database(), root)
        }
    };
    if storage.channel.is_some() {
        let (telemetry, crash) = desktop_gpui::telemetry::load_startup_consent(&database);
        desktop_gpui::telemetry::set_telemetry_enabled(telemetry);
        desktop_gpui::telemetry::set_crash_reporting_enabled(crash);
    }
    desktop_gpui::telemetry::init_error_reports(storage.channel, database.parent());
    let fmt_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                // No colour codes: the recent log that Report a problem shows is written here.
                .with_ansi(false)
                .with_writer(desktop_gpui::telemetry::redacting_stderr())
                .with_filter(fmt_filter),
        )
        .init();
    desktop_gpui::telemetry::init_analytics(storage.channel, &storage.root);
    desktop_gpui::platform::assets::start(&storage.root);
    let events = NativeEvents::default();
    // Before the runtime takes the profile, which the running instance holds.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let Some(instance) = desktop_gpui::platform::single_instance::claim(&storage.root, &urls, {
        let events = events.clone();
        move |urls| events.relaunched(urls)
    })?
    else {
        return Ok(());
    };
    #[cfg(target_os = "windows")]
    {
        desktop_gpui::platform::updater::hold_executable_lock();
        desktop_gpui::platform::updater::cleanup_stale_installers();
    }
    events.open_urls(urls);
    let startup = match storage.channel {
        Some(channel) => Startup::channel(storage.vault(), channel.identifier()),
        None => Startup::default(),
    };
    let (runtime, ready) = RuntimeHandle::start_with(Profile { database }, startup)?;
    let zoom = desktop_gpui::zoom::Zoom::load(storage.root.join("zoom.json"));
    let application = launch::keep_profile_on_restart(
        zoom.application().with_assets(Assets),
        std::env::args_os().skip(1),
    );
    events.install(&application);
    // A `--profile` run of a channel build leaves the installed app's link handler alone.
    if let Some(channel) = storage.channel {
        desktop_gpui::platform::deeplinks::register_handler(channel);
    }
    application.run(move |cx| {
        let ids = AppIds::current();
        cx.set_app_identity(ids.app_user_model_id, ids.name);
        cx.set_global(zoom);
        cx.set_global(desktop_gpui::i18n::LocaleState::default());
        UiFonts::init(cx);
        use desktop_gpui::platform::system_settings::{Installed, NativeSettings};
        match NativeSettings::for_profile(storage.channel, &login_profile) {
            Ok(native) => cx.set_global(Installed(std::sync::Arc::new(native))),
            Err(error) => tracing::warn!(%error, "native setting side effects are unavailable"),
        }
        desktop_gpui::meeting::automation::NativePlatform::install(cx);
        cx.set_global(desktop_gpui::platform::device_auth::Installed(
            std::sync::Arc::new(desktop_gpui::platform::device_auth::NativeDeviceAuth),
        ));
        match desktop_gpui::meeting::schedule::apps::DetectMeetingApps::spawn() {
            Ok(apps) => cx.set_global(desktop_gpui::meeting::schedule::apps::InstalledMeetingApps(
                std::sync::Arc::new(apps),
            )),
            Err(error) => tracing::warn!(%error, "meeting app automation is unavailable"),
        }
        let (mut handles, errors) = events.attach(cx);
        for error in errors {
            tracing::warn!("{error}");
        }
        let result = cx.open_window(
            WindowIdentity::Main
                .options(None, cx)
                .expect("valid default window"),
            move |window, cx| {
                // For measuring cold launch from outside: `open --env TAKEAWAY_LAUNCH_TRACE=1`.
                if std::env::var_os("TAKEAWAY_LAUNCH_TRACE").is_some() {
                    window.on_next_frame(|_, _| {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default();
                        eprintln!("takeaway-first-frame-ms {}", now.as_millis());
                    });
                }
                let root =
                    cx.new(|cx| ApplicationView::new(runtime.clone(), ready, storage, window, cx));
                let root_weak = root.downgrade();
                // Closing the main window hides it; the app keeps running.
                window.on_window_should_close(cx, move |window, cx| {
                    let _ = root_weak.update(cx, |root, cx| root.close_main(window, cx));
                    false
                });
                root
            },
        );
        match result {
            Ok(main) => {
                cx.spawn(async move |cx| {
                    let mut wake = desktop_gpui::platform::wake::receiver();
                    let mut animating = true;
                    loop {
                        // The recording icon animates, and Linux pumps GTK for the tray here;
                        // otherwise sleep until a wake, with a slow fallback for anything that
                        // changes without one.
                        let period = if animating { 100 } else { 1_000 };
                        let timer = cx
                            .background_executor()
                            .timer(std::time::Duration::from_millis(period));
                        match wake.as_mut().filter(|_| !animating) {
                            Some(wake) => {
                                futures::future::select(timer, wake.next()).await;
                            }
                            None => timer.await,
                        }
                        if let Some(wake) = &mut wake {
                            desktop_gpui::platform::wake::clear(wake);
                        }
                        let done = cx.update(|cx| {
                            let Ok((tray, update)) = main.update(cx, |view, _, cx| {
                                view.native_tick(cx);
                                (view.tray_model(cx), view.update_menu())
                            }) else {
                                return true;
                            };
                            let locale = desktop_gpui::i18n::current_locale(cx);
                            let fullscreen = cx
                                .active_window()
                                .and_then(|window| {
                                    window
                                        .update(cx, |_, window, _| window.is_fullscreen())
                                        .ok()
                                })
                                .unwrap_or(false);
                            handles.set_update_menu(update.clone());
                            events.sync_menus(
                                &mut handles,
                                MenuState {
                                    update: (update.label_for(locale).into(), update.enabled()),
                                    fullscreen,
                                    locale,
                                },
                                cx,
                            );
                            events.poll(&mut handles, &tray, main, cx);
                            // shortcut: Linux keeps 100 ms while a tray exists; wire glib to
                            // wake() if idle CPU on Linux matters.
                            animating = matches!(
                                tray.icon,
                                desktop_gpui::platform::tray::TrayIcon::Recording(_)
                            ) || (cfg!(target_os = "linux") && handles.tray.is_some());
                            false
                        });
                        if done {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => {
                tracing::error!(%error, "native window could not open");
                desktop_gpui::platform::terminate::drained();
                cx.quit();
            }
        }
        cx.activate(true);
    });
    // The replacement serves this profile's launches next.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    drop(instance);
    #[cfg(target_os = "windows")]
    desktop_gpui::platform::updater::release_executable_lock();
    desktop_gpui::platform::windows::run_requested_restart()?;
    Ok(())
}
