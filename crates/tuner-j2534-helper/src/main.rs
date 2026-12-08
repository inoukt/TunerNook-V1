use std::io::{self, BufRead, Write};

use tuner_j2534_helper::{Reply, Request};

#[cfg(all(windows, target_arch = "x86"))]
mod openport;

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref() {
        Some(arg) if arg == "--version" && args.next().is_none() => {
            println!(
                "tuner-j2534-helper {} {}",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::ARCH
            );
            return Ok(());
        }
        Some(arg) if arg == "--stdio" && args.next().is_none() => {}
        _ => return Err(io::Error::other("Expected --stdio or --version")),
    }

    let mut io = Device::default();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        // A valid command is always shorter than 128 bytes.
        if std::io::Read::take(&mut input, 256).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if line.last() != Some(&b'\n') {
            return Err(io::Error::other("Invalid helper request framing"));
        }
        let (reply, close) = match serde_json::from_slice::<Request>(&line) {
            Ok(request) => (io.request(request), request == Request::Close),
            Err(_) => (
                Reply::Error {
                    message: "Invalid helper request".into(),
                },
                false,
            ),
        };
        serde_json::to_writer(&mut output, &reply)?;
        output.write_all(b"\n")?;
        output.flush()?;
        if close {
            return Ok(());
        }
    }
}

#[cfg(all(windows, target_arch = "x86"))]
#[derive(Default)]
struct Device(Option<openport::OpenPort>);

#[cfg(all(windows, target_arch = "x86"))]
impl Device {
    fn request(&mut self, request: Request) -> Reply {
        let result = match request {
            Request::Open if self.0.is_none() => {
                openport::OpenPort::open().map(|(adapter, driver)| {
                    self.0 = Some(adapter);
                    Reply::Opened { driver }
                })
            }
            Request::Open => Err("Driver already open".into()),
            Request::Close => {
                self.0 = None;
                Ok(Reply::Ok)
            }
            Request::KeepAlive | Request::Read { .. } => self
                .0
                .as_ref()
                .ok_or_else(|| "Driver is not open".to_string())
                .and_then(|device| device.request(request)),
        };
        if result.is_err() && matches!(request, Request::Read { .. } | Request::KeepAlive) {
            self.0 = None;
        }
        result.unwrap_or_else(|message| Reply::Error { message })
    }
}

#[cfg(not(all(windows, target_arch = "x86")))]
#[derive(Default)]
struct Device;

#[cfg(not(all(windows, target_arch = "x86")))]
impl Device {
    fn request(&mut self, request: Request) -> Reply {
        match request {
            Request::Close => Reply::Ok,
            _ => Reply::Error {
                message: "OpenPort requires the Windows x86 build.".into(),
            },
        }
    }
}
