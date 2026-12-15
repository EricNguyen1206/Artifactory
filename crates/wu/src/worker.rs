#[cfg(unix)]
use crate::channel::HANDSHAKE_TIMEOUT;
use crate::{
    channel::{AboutView, Envelope, Message, Scope, read_frame, write_frame},
    registry::{Route, route},
};
use anyhow::{Context as _, Result, ensure};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};
#[cfg(unix)]
use std::{
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

pub(crate) fn on_exit(dirty_start: bool, worker_failed: bool) -> Route {
    route("about", !dirty_start, !worker_failed)
}

pub(crate) struct Snapshot {
    pub(crate) view: AboutView,
    marker: PathBuf,
}

impl Snapshot {
    pub(crate) fn finish(self) -> Result<()> {
        fs::remove_file(&self.marker)?;
        sync_parent(&self.marker)
    }
}

fn sync_parent(marker: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(marker.parent().context("Missing profile directory")?)?.sync_all()?;
    Ok(())
}

// Call on a background executor. The marker must outlive the child until the UI detaches.
pub(crate) fn snapshot(
    profile: &Path,
    package: &Path,
    scope: Scope,
    enabled: bool,
    compatible: bool,
    view: AboutView,
) -> Result<Snapshot> {
    ensure!(
        route("about", enabled, compatible) == Route::Experimental,
        "Rust About selected"
    );
    let path = std::env::var_os("PATH").context("Bun search path unavailable")?;
    let marker = profile.join("gpui-native-about.pending");
    ensure!(
        on_exit(marker.try_exists()?, false) == Route::Experimental,
        "Unclean About session, use Rust"
    );
    ensure!(cfg!(unix), "About worker requires Unix sockets");
    let mut file = File::create_new(&marker)?;
    file.write_all(b"about-v1\n")?;
    file.sync_all()?;
    sync_parent(&marker)?;

    let mut command = Command::new("bun");
    command
        .current_dir(package)
        .env_clear()
        .env("PATH", path)
        .args(["--no-env-file", "--no-install", "src/worker.ts"])
        .args([
            scope.0.to_string(),
            scope.1.to_string(),
            scope.2.to_string(),
        ]);
    let view = supervise(command, scope, view)
        .with_context(|| format!("About scope {scope:?} failed, use Rust"))?;
    Ok(Snapshot { view, marker })
}

#[cfg(not(unix))]
fn supervise(_: Command, _: Scope, _: AboutView) -> Result<AboutView> {
    anyhow::bail!("About worker requires Unix sockets")
}

#[cfg(unix)]
struct Endpoint {
    stream: std::os::unix::net::UnixStream,
    deadline: Instant,
}

#[cfg(unix)]
impl Endpoint {
    fn pair(deadline: Instant) -> std::io::Result<(Self, Stdio)> {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};
        let (stream, peer) = UnixStream::pair()?;
        stream.set_nonblocking(true)?;
        Ok((Self { stream, deadline }, Stdio::from(OwnedFd::from(peer))))
    }

    fn transfer(
        &mut self,
        mut operation: impl FnMut(&mut std::os::unix::net::UnixStream) -> std::io::Result<usize>,
    ) -> std::io::Result<usize> {
        while Instant::now() < self.deadline {
            match operation(&mut self.stream) {
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5))
                }
                result => return result,
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "About worker timed out",
        ))
    }
}

#[cfg(unix)]
impl Read for Endpoint {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.transfer(|stream| stream.read(buffer))
    }
}

#[cfg(unix)]
impl Write for Endpoint {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.transfer(|stream| stream.write(buffer))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

#[cfg(unix)]
fn wait_until(
    child: &mut std::process::Child,
    deadline: Instant,
) -> Result<std::process::ExitStatus> {
    loop {
        ensure!(Instant::now() < deadline, "About worker timed out");
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "The GPUI background task and standalone probe spawn directly with private socket stdio and supervise the child synchronously"
)]
fn supervise(mut command: Command, scope: Scope, view: AboutView) -> Result<AboutView> {
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let (input, stdin) = Endpoint::pair(deadline)?;
    let (output, stdout) = Endpoint::pair(deadline)?;
    let mut child = command
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()?;
    // Command retains the child's socket ends, preventing EOF until dropped.
    drop(command);
    let result = (|| {
        let view = exchange(input, output, scope, view)?;
        let status = wait_until(&mut child, deadline)?;
        ensure!(status.success(), "About worker exited with {status}");
        Ok(view)
    })();
    if result.is_err() && child.try_wait()?.is_none() {
        child.kill().context("Terminate About worker")?;
        wait_until(&mut child, Instant::now() + HANDSHAKE_TIMEOUT).context("Reap About worker")?;
    }
    result
}

fn exchange(
    mut input: impl Write,
    mut output: impl Read,
    scope: Scope,
    view: AboutView,
) -> Result<AboutView> {
    let hello = read_frame(&mut output)?;
    hello.validate_for_worker(scope, true, true)?;
    ensure!(
        matches!(hello.message, Message::Hello(_)),
        "Expected About handshake"
    );
    let command = Envelope::new(scope, Message::Command(view));
    write_frame(&mut input, &command)?;
    drop(input);
    let response = read_frame(&mut output)?;
    response.validate_for_worker(scope, true, true)?;
    let Message::Mutation(view) = response.message else {
        anyhow::bail!("Expected About mutation")
    };
    ensure!(
        matches!(command.message, Message::Command(expected) if expected == view),
        "Unexpected About content"
    );
    ensure!(
        output.read(&mut [0])? == 0,
        "Unexpected trailing worker output"
    );
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::{AboutIcon, Feature, Hello};

    fn fixture() -> AboutView {
        AboutView {
            headline: "Wu".into(),
            version: "1".into(),
            commit: None,
            icon_id: AboutIcon::Wu,
        }
    }

    #[test]
    fn gpui_b_worker() {
        assert_eq!(on_exit(true, false), Route::Rust);
        assert_eq!(on_exit(false, true), Route::Rust);
    }

    #[test]
    fn gpui_b_worker_dirty_start() -> Result<()> {
        let profile = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&profile)?;
        let marker = profile.join("gpui-native-about.pending");
        fs::write(&marker, b"prior")?;
        let result = snapshot(&profile, &profile, (1, 2, 3), true, true, fixture());
        assert!(matches!(result, Err(error) if error.to_string().contains("Unclean")));
        assert_eq!(fs::read(&marker)?, b"prior");
        Snapshot {
            view: fixture(),
            marker,
        }
        .finish()?;
        fs::remove_dir(profile)?;
        Ok(())
    }

    #[test]
    fn gpui_b_worker_validates_snapshot() -> Result<()> {
        let scope = (1, 2, 3);
        let mut frames = Vec::new();
        write_frame(
            &mut frames,
            &Envelope::new(
                scope,
                Message::Hello(Hello {
                    feature: Feature::About,
                }),
            ),
        )?;
        write_frame(
            &mut frames,
            &Envelope::new(scope, Message::Mutation(fixture())),
        )?;
        let run = |view| exchange(std::io::sink(), frames.as_slice(), scope, view);
        assert_eq!(run(fixture())?, fixture());
        assert!(
            run(AboutView {
                version: "2".into(),
                ..fixture()
            })
            .is_err()
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn gpui_b_worker_held_writer() -> Result<()> {
        let (mut output, _held_writer) =
            Endpoint::pair(Instant::now() + Duration::from_millis(20))?;
        assert!(
            matches!(output.read(&mut [0]), Err(error) if error.kind() == std::io::ErrorKind::TimedOut)
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn gpui_b_worker_deadline() {
        let mut command = Command::new("sleep");
        command.arg("10");
        assert!(
            matches!(supervise(command,(1,2,3),fixture()), Err(error) if error.root_cause().to_string().contains("timed out"))
        );
    }
}
