use collections::HashMap;
use futures::channel::oneshot;
use gpui::{App, PromptButton, PromptLevel, Window};
use i18n::t;
use std::{io, path::Path};

pub const LAUNCH_ERROR: &str = "Wu failed to launch";

pub fn launch_error_details(errors: HashMap<io::ErrorKind, Vec<&Path>>) -> String {
    errors
        .into_iter()
        .filter_map(|(kind, paths)| {
            #[allow(unused_mut)] // for non-unix platforms
            let mut error_kind_details = match paths.as_slice() {
                [] => return None,
                [path] => format!("{kind} when creating directory {path:?}"),
                _ => format!("{kind} when creating directories {paths:?}"),
            };

            #[cfg(unix)]
            {
                if kind == io::ErrorKind::PermissionDenied {
                    error_kind_details.push_str("\n\nConsider using chown and chmod tools for altering the directories permissions if your user has corresponding rights.\
                        \nFor example, `sudo chown $(whoami):staff ~/.config` and `chmod +uwrx ~/.config`");
                }
            }

            Some(error_kind_details)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn launch_error(details: &str, window: &mut Window, cx: &mut App) -> oneshot::Receiver<usize> {
    window.prompt(
        PromptLevel::Critical,
        LAUNCH_ERROR,
        Some(details),
        &["Exit"],
        cx,
    )
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn file_watcher_error(
    error: impl std::fmt::Display,
    window: &mut Window,
    cx: &mut App,
) -> oneshot::Receiver<usize> {
    let message = t!(
        "inotify_init returned {error}\n\nThis may be due to system-wide limits on inotify instances. For troubleshooting see: https://zed.dev/docs/linux",
        error = error
    );
    window.prompt(
        PromptLevel::Critical,
        &t!("Could not start inotify"),
        Some(message.as_str()),
        &[PromptButton::new(t!("Troubleshoot and Quit"))],
        cx,
    )
}

#[cfg(target_os = "windows")]
pub fn file_watcher_error(
    error: impl std::fmt::Display,
    window: &mut Window,
    cx: &mut App,
) -> oneshot::Receiver<usize> {
    let message = t!(
        "ReadDirectoryChangesW initialization failed: {error}\n\nThis may occur on network filesystems and WSL paths. For troubleshooting see: https://zed.dev/docs/windows",
        error = error
    );
    window.prompt(
        PromptLevel::Critical,
        &t!("Could not start ReadDirectoryChangesW"),
        Some(message.as_str()),
        &[PromptButton::new(t!("Troubleshoot and Quit"))],
        cx,
    )
}

pub fn software_gpu_warning(
    graphics_api: &str,
    device_name: &str,
    docs_url: &str,
    window: &mut Window,
    cx: &mut App,
) -> oneshot::Receiver<usize> {
    let message = t!(
        "Wu uses {graphics_api} for rendering and requires a compatible GPU.\n\nCurrently you are using a software emulated GPU ({device_name}) which\nwill result in awful performance.\n\nFor troubleshooting see: {docs_url}\nSet ZED_ALLOW_EMULATED_GPU=1 env var to permanently override.",
        graphics_api = graphics_api,
        device_name = device_name,
        docs_url = docs_url
    );
    window.prompt(
        PromptLevel::Critical,
        &t!("Unsupported GPU"),
        Some(message.as_str()),
        &[
            PromptButton::new(t!("Skip")),
            PromptButton::new(t!("Troubleshoot and Quit")),
        ],
        cx,
    )
}

pub fn confirm_quit(window: &mut Window, cx: &mut App) -> oneshot::Receiver<usize> {
    window.prompt(
        PromptLevel::Info,
        &t!("Are you sure you want to quit?"),
        None,
        &[
            PromptButton::ok(t!("Quit")),
            PromptButton::cancel(t!("Cancel")),
        ],
        cx,
    )
}

#[test]
fn launch_errors_group_directories_and_skip_empty_groups() {
    let mut errors = HashMap::default();
    errors.insert(io::ErrorKind::PermissionDenied, vec![]);
    errors.insert(
        io::ErrorKind::NotFound,
        vec![Path::new("config"), Path::new("data")],
    );
    let kind = io::ErrorKind::NotFound;
    assert_eq!(
        launch_error_details(errors),
        format!("{kind} when creating directories [\"config\", \"data\"]")
    );
}
