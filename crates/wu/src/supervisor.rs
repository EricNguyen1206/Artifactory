use crate::registry::Route;

pub(crate) fn restart(shell_failed: bool, service_alive: bool) -> Route {
    if shell_failed || !service_alive {
        Route::Rust
    } else {
        Route::Experimental
    }
}

#[cfg(not(any(
    all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"),
    all(target_os = "macos", target_arch = "aarch64")
)))]
pub(crate) fn probe() -> anyhow::Result<()> {
    anyhow::bail!("The isolated About probe requires Linux x64 GNU or macOS arm64")
}

#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub(crate) use pilot::{probe, runtime};

#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod pilot {
    use std::{
        fs::File,
        io::Read,
        os::{fd::OwnedFd, unix::net::UnixStream},
        path::Path,
        process::{Child, Command, ExitStatus, Stdio},
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{Context as _, Result, ensure};
    use uuid::Uuid;

    use super::{Route, restart};
    use crate::authority::WindowAuthority;
    use crate::channel::{
        Ack, AckFor, Envelope, Feature, HANDSHAKE_TIMEOUT, Hello, Message, Scope, read_frame,
        write_frame,
    };

    struct PilotService {
        _lock: File,
        workspace: Uuid,
        window: WindowAuthority,
    }

    impl PilotService {
        fn acquire(directory: &Path) -> Result<Self> {
            let lock = File::open(directory)?;
            lock.try_lock()
                .context("Cannot lock isolated About profile")?;
            let workspace = Uuid::new_v4();
            Ok(Self {
                _lock: lock,
                workspace,
                window: WindowAuthority::new(workspace, 1)?,
            })
        }

        fn accept(&mut self, mut bytes: &[u8]) -> Result<Scope> {
            let response = read_frame(&mut bytes)?;
            response.validate_for_worker(self.window.scope(), true, true)?;
            ensure!(
                bytes.is_empty()
                    && response.message
                        == Message::Ack(Ack {
                            for_message: AckFor::Hello
                        }),
                "Expected one About handshake acknowledgement"
            );
            self.window.acknowledge(self.workspace, response.scope())?;
            Ok(self.window.scope())
        }

        fn handshake(&mut self, shell: &mut Child, output: UnixStream) -> Result<()> {
            let mut input = shell.stdin.take().context("Missing shell input")?;
            write_frame(
                &mut input,
                &Envelope::new(
                    self.window.scope(),
                    Message::Hello(Hello {
                        feature: Feature::About,
                    }),
                ),
            )?;
            drop(input);
            let status = wait_until(shell, Instant::now() + HANDSHAKE_TIMEOUT)?;
            ensure!(status.success(), "About shell exited with {status}");
            // The only legal reply is a small ACK. Never wait on an inherited writer.
            output.set_nonblocking(true)?;
            let mut bytes = Vec::new();
            output.take(1025).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= 1024, "Excess About response");
            // The one-shot shell has exited. Consume its transcript without exposing a live lease.
            let lease = self.accept(&bytes)?;
            self.window.disconnect(lease);
            Ok(())
        }
    }

    fn wait_until(shell: &mut Child, deadline: Instant) -> Result<ExitStatus> {
        loop {
            if let Some(status) = shell.try_wait()? {
                return Ok(status);
            }
            ensure!(Instant::now() < deadline, "About shell timeout");
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub(crate) fn runtime() -> Result<(std::path::PathBuf, std::path::PathBuf)> {
        if option_env!("WU_BUNDLE_C") == Some("1") {
            let executable = std::env::current_exe()?;
            let root = executable
                .parent()
                .and_then(Path::parent)
                .context("Missing Wu application directory")?;
            let directory = root.join("ui/gpui-native");
            return Ok((directory.join("bun"), directory));
        }
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ui/gpui-native")
            .canonicalize()?;
        Ok(("bun".into(), directory))
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "The standalone probe runs before GPUI and requires unchanged private stdio"
    )]
    pub(crate) fn probe() -> Result<()> {
        let (bun, directory) = runtime()?;
        let mut service = PilotService::acquire(&directory)?;
        let (output, writer) = UnixStream::pair()?;
        let mut shell = Command::new(bun)
            .current_dir(directory)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").context("Missing PATH")?)
            .args(["--no-env-file", "--no-install", "src/shell.tsx"])
            .stdin(Stdio::piped())
            .stdout(Stdio::from(OwnedFd::from(writer)))
            .spawn()
            .context("Cannot launch isolated About shell")?;
        let result = service.handshake(&mut shell, output);
        if restart(result.is_err(), true) == Route::Rust && shell.try_wait()?.is_none() {
            shell.kill().context("Cannot stop About shell")?;
            wait_until(&mut shell, Instant::now() + HANDSHAKE_TIMEOUT)?;
        }
        result?;
        eprintln!("About handshake confirmed. Rust retains all windows.");
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn gpui_c_supervisor_lock_and_ack() -> Result<()> {
            let directory = Path::new(env!("CARGO_MANIFEST_DIR"));
            let mut service = PilotService::acquire(directory)?;
            assert!(PilotService::acquire(directory).is_err());
            let mut bytes = Vec::new();
            let expected = service.window.scope();
            for scope in [(0, 2, 1), expected] {
                bytes.clear();
                write_frame(
                    &mut bytes,
                    &Envelope::new(
                        scope,
                        Message::Ack(Ack {
                            for_message: AckFor::Hello,
                        }),
                    ),
                )?;
                let mut trailing = bytes.clone();
                trailing.push(0);
                assert!(service.accept(&trailing).is_err());
                assert_eq!(service.accept(&bytes).is_ok(), scope == expected);
            }
            let lease = service.window.scope();
            assert_eq!(lease.1, 2);
            assert!(service.accept(&bytes).is_err());
            thread::scope(|threads| -> Result<()> {
                let lock = &service._lock;
                let (progress, updates) = std::sync::mpsc::channel();
                let (resume, paused) = std::sync::mpsc::channel();
                let job = threads.spawn(move || -> Result<()> {
                    progress.send(lock.metadata()?.is_dir())?;
                    paused.recv_timeout(HANDSHAKE_TIMEOUT)?;
                    progress.send(lock.metadata()?.is_dir())?;
                    Ok(())
                });
                assert!(updates.recv_timeout(HANDSHAKE_TIMEOUT)?);
                service.window.disconnect(lease);
                assert_eq!(service.window.scope().1, 3);
                assert!(PilotService::acquire(directory).is_err());
                resume.send(())?;
                assert!(updates.recv_timeout(HANDSHAKE_TIMEOUT)?);
                job.join()
                    .map_err(|_| anyhow::anyhow!("Pilot job panicked"))?
            })?;
            drop(service);
            PilotService::acquire(directory)?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpui_c_supervisor() {
        assert_eq!(restart(true, true), Route::Rust);
        assert_eq!(restart(false, false), Route::Rust);
        assert_eq!(restart(true, false), Route::Rust);
        assert_eq!(restart(false, true), Route::Experimental);
    }
}
