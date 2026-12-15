use crate::channel::{AboutIcon, AboutView};
use crate::registry::{Route, route};
use gpui::{App, ClipboardItem, Global};
use release_channel::ReleaseChannel;
use wu_shell::AboutDetails;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy)]
enum Pilot {
    Open,
    Failed,
}
impl Global for Pilot {}

pub(crate) fn about_route(ready: bool, mixed: bool) -> Route {
    route("about", ready, mixed)
}

fn fallback(icon: &[u8], cx: &mut App) {
    cx.set_global(Pilot::Failed);
    wu_shell::open_about_with_status(
        VERSION,
        icon,
        Some("Experimental About unavailable. Opened in Rust.".into()),
        cx,
    );
}

pub(crate) fn open(icon: &'static [u8], cx: &mut App) {
    if std::env::var_os("WU_GPUI_NATIVE_C_ABOUT").as_deref() != Some("1".as_ref()) {
        return wu_shell::open_about_window(VERSION, icon, cx);
    }
    match cx.try_global::<Pilot>().copied() {
        Some(Pilot::Open) => return,
        Some(Pilot::Failed) => return fallback(icon, cx),
        None => {}
    }
    cx.set_global(Pilot::Open);
    let owner = cx.active_window();
    let details = AboutDetails::new(VERSION, cx);
    let view = AboutView {
        headline: details.message.to_string(),
        version: details.full_version.to_string(),
        commit: details.commit.as_ref().map(ToString::to_string),
        icon_id: AboutIcon::Wu,
    };
    let dev = matches!(ReleaseChannel::global(cx), ReleaseChannel::Dev);
    cx.spawn(async move |cx| {
        let result = smol::unblock(move || run(view, dev)).await;
        cx.update(|cx| match result {
            Ok(copy) => {
                cx.remove_global::<Pilot>();
                if copy {
                    cx.write_to_clipboard(ClipboardItem::new_string(details.clipboard_text()));
                }
                if let Some(owner) = owner {
                    if let Err(error) = owner.update(cx, |_, window, _| window.activate_window()) {
                        log::warn!("About owner closed: {error}");
                    }
                }
            }
            Err(error) => {
                log::warn!("About pilot unavailable: {error:#}");
                fallback(icon, cx);
            }
        });
    })
    .detach();
}

#[cfg(not(any(
    all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"),
    all(target_os = "macos", target_arch = "aarch64")
)))]
fn run(_: AboutView, _: bool) -> anyhow::Result<bool> {
    anyhow::bail!("About pilot requires Linux x64 GNU or macOS arm64")
}

#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"),
    all(target_os = "macos", target_arch = "aarch64")
))]
#[expect(
    clippy::disallowed_methods,
    reason = "smol::unblock isolates blocking spawn and wait, preserving pre_exec and private stdio"
)]
fn run(view: AboutView, dev: bool) -> anyhow::Result<bool> {
    use crate::channel::{
        Ack, AckFor, Envelope, HANDSHAKE_TIMEOUT, Message, read_frame, write_frame,
    };
    use anyhow::{Context as _, ensure};
    use std::{
        io::{self, Read},
        os::{fd::OwnedFd, unix::net::UnixStream},
        path::Path,
        process::{Command, Stdio},
        time::Instant,
    };

    struct Startup(UnixStream, Instant);
    impl Read for Startup {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            let remaining = self
                .1
                .checked_duration_since(Instant::now())
                .ok_or(io::ErrorKind::TimedOut)?;
            self.0.set_read_timeout(Some(remaining))?;
            self.0.read(bytes)
        }
    }

    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../ui/gpui-native")
        .canonicalize()?;
    let (output, writer) = UnixStream::pair()?;
    let mut command = Command::new("bun");
    command
        .current_dir(directory)
        .env_clear()
        .args([
            "--no-env-file",
            "--no-install",
            "src/shell.tsx",
            if dev { "--about-dev" } else { "--about" },
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::from(OwnedFd::from(writer)));
    for key in [
        "PATH",
        "HOME",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "XAUTHORITY",
        "LANG",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    #[cfg(target_os = "linux")]
    let parent = std::process::id();
    // Linux ties the death signal to the spawning thread, which waits for this window.
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    drop(command);
    let result = (|| -> anyhow::Result<bool> {
        let mut startup = Startup(output, Instant::now() + HANDSHAKE_TIMEOUT);
        let scope = (u64::from(child.id()), 1, 1);
        let mut input = child.stdin.take().context("Missing About input")?;
        write_frame(&mut input, &Envelope::new(scope, Message::Mutation(view)))?;
        let response = read_frame(&mut startup)?;
        response.validate_for_worker(scope, true, true)?;
        let mixed = response.message
            == Message::Ack(Ack {
                for_message: AckFor::Mutation,
            });
        ensure!(
            about_route(Instant::now() < startup.1, mixed) == Route::Experimental,
            "Missing About control acknowledgement"
        );
        let status = child.wait()?;
        drop(input);
        startup.0.set_nonblocking(true)?;
        ensure!(startup.0.read(&mut [0])? == 0, "Unexpected About output");
        match status.code() {
            Some(20) => Ok(false),
            Some(21) => Ok(true),
            _ => anyhow::bail!("Unexpected About exit {status}"),
        }
    })();
    if result.is_err() && child.try_wait()?.is_none() {
        child.kill()?;
        child.wait()?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpui_c_about() {
        assert_eq!(about_route(true, false), Route::Rust);
        assert_eq!(about_route(true, true), Route::Experimental);
        assert_eq!(about_route(false, true), Route::Rust);
        let mut details = AboutDetails {
            message: "Wu Dev 1 (debug)".into(),
            full_version: "1".into(),
            commit: None,
        };
        assert_eq!(details.clipboard_text(), "Wu Dev 1 (debug)\nVersion: 1");
        details.commit = Some("abc".into());
        assert_eq!(
            details.clipboard_text(),
            "Wu Dev 1 (debug)\nCommit: abc\nVersion: 1"
        );
    }
}
