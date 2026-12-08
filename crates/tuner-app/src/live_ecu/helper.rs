#[cfg(windows)]
mod pipe {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::mpsc::{self, Receiver};
    use std::time::{Duration, Instant};

    use tuner_j2534_helper::{Reply, Request};

    use super::super::medg981::Diagnostic;

    pub(in crate::live_ecu) struct Helper {
        child: Child,
        input: Option<ChildStdin>,
        replies: Receiver<Result<Reply, String>>,
        failed: bool,
    }

    impl Helper {
        pub(in crate::live_ecu) fn spawn() -> Result<Self, String> {
            let path = std::env::current_exe()
                .map_err(|error| error.to_string())?
                .with_file_name("tuner-j2534-helper.exe");
            let mut child = Command::new(&path)
                .arg("--stdio")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .spawn()
                .map_err(|error| {
                    format!(
                        "Could not start Windows x86 helper at {}: {error}",
                        path.display()
                    )
                })?;
            let input = child.stdin.take();
            let mut reader = BufReader::new(child.stdout.take().expect("piped child output"));
            let (send, replies) = mpsc::sync_channel(1);
            std::thread::spawn(move || {
                let mut line = Vec::new();
                loop {
                    line.clear();
                    let reply = match reader.by_ref().take(4096).read_until(b'\n', &mut line) {
                        Ok(0) => return,
                        Ok(_) if line.last() == Some(&b'\n') => serde_json::from_slice(&line)
                            .map_err(|_| "Invalid helper reply.".to_string()),
                        Ok(_) => Err("Helper reply exceeded its framing limit.".into()),
                        Err(error) => Err(format!("Could not read the helper reply: {error}")),
                    };
                    let failed = reply.is_err();
                    if send.send(reply).is_err() || failed {
                        break;
                    }
                }
            });
            Ok(Self {
                child,
                input,
                replies,
                failed: false,
            })
        }
    }

    impl Diagnostic for Helper {
        fn request(&mut self, request: Request) -> Result<Reply, String> {
            if self.failed {
                return Err("OpenPort helper is no longer responding.".into());
            }
            let result = (|| {
                let input = self
                    .input
                    .as_mut()
                    .ok_or_else(|| "Helper input closed.".to_string())?;
                serde_json::to_writer(&mut *input, &request).map_err(|error| error.to_string())?;
                input
                    .write_all(b"\n")
                    .and_then(|()| input.flush())
                    .map_err(|error| error.to_string())?;
                self.replies
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| {
                        "OpenPort helper exited or exceeded its response deadline.".to_string()
                    })?
            })();
            self.failed = result.is_err();
            result
        }
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            self.input = None;
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                match self.child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                    Err(_) => break,
                }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(windows)]
pub(super) use pipe::Helper;

#[cfg(not(windows))]
pub(super) struct Helper;

#[cfg(not(windows))]
impl Helper {
    pub(super) fn spawn() -> Result<Self, String> {
        Err("OpenPort requires Windows and the Windows x86 J2534 helper.".into())
    }
}

#[cfg(not(windows))]
impl super::medg981::Diagnostic for Helper {
    fn request(
        &mut self,
        _request: tuner_j2534_helper::Request,
    ) -> Result<tuner_j2534_helper::Reply, String> {
        unreachable!("The OpenPort helper cannot run outside Windows")
    }
}
