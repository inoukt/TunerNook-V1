use std::mem;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use tuner_j2534_helper::{classify, Driver, Reply, Request, Response};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

const ISO15765: u32 = 6;
const FRAME_PAD: u32 = 0x40;
const REQUEST_ID: u32 = 0x7e0;
const REPLY_ID: u32 = 0x7e8;
const FLOW_CONTROL_FILTER: u32 = 3;
const CLEAR_RX_BUFFER: u32 = 8;
const ERR_TIMEOUT: i32 = 9;
const ERR_BUFFER_EMPTY: i32 = 16;

#[repr(C)]
struct Message {
    protocol: u32,
    rx_status: u32,
    tx_flags: u32,
    timestamp: u32,
    data_size: u32,
    extra_data_index: u32,
    data: [u8; 4128],
}

const _: () = assert!(mem::size_of::<Message>() == 4152);

impl Message {
    fn tx(id: u32, payload: &[u8]) -> Self {
        let mut data = [0; 4128];
        data[0..4].copy_from_slice(&id.to_be_bytes());
        data[4..4 + payload.len()].copy_from_slice(payload);
        Self {
            protocol: ISO15765,
            rx_status: 0,
            tx_flags: FRAME_PAD,
            timestamp: 0,
            data_size: (4 + payload.len()) as u32,
            extra_data_index: 0,
            data,
        }
    }

    fn received(&self) -> Option<&[u8]> {
        let data = self.data.get(..self.data_size as usize)?;
        if self.protocol != ISO15765
            || self.rx_status & 0x03 != 0
            || !data.starts_with(&REPLY_ID.to_be_bytes())
            || data.len() <= 4
        {
            return None;
        }
        Some(&data[4..])
    }
}

type OpenFn = unsafe extern "system" fn(*const (), *mut u32) -> i32;
type CloseFn = unsafe extern "system" fn(u32) -> i32;
type ConnectFn = unsafe extern "system" fn(u32, u32, u32, u32, *mut u32) -> i32;
type MessagesFn = unsafe extern "system" fn(u32, *mut Message, *mut u32, u32) -> i32;
type FilterFn =
    unsafe extern "system" fn(u32, u32, *mut Message, *mut Message, *mut Message, *mut u32) -> i32;
type ReadVersionFn = unsafe extern "system" fn(u32, *mut u8, *mut u8, *mut u8) -> i32;
type IoctlFn = unsafe extern "system" fn(u32, u32, *const (), *mut ()) -> i32;

struct Library(HMODULE);

impl Library {
    fn load() -> Result<Self, String> {
        let mut path = vec![0; 32768];
        let len = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
        if len == 0 || len >= path.len() {
            return Err("Could not locate the Windows system directory.".into());
        }
        path.truncate(len);
        path.extend("\\op20pt32.dll\0".encode_utf16());
        // This is the system directory used by the x86 process, including WOW64 redirection.
        let handle = unsafe {
            LoadLibraryExW(
                path.as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if handle.is_null() {
            return Err(format!(
                "Could not load op20pt32.dll: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self(handle))
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

struct Api {
    _library: Library,
    open: OpenFn,
    close: CloseFn,
    connect: ConnectFn,
    disconnect: CloseFn,
    write: MessagesFn,
    read: MessagesFn,
    filter: FilterFn,
    version: ReadVersionFn,
    ioctl: IoctlFn,
}

impl Api {
    fn load() -> Result<Self, String> {
        let library = Library::load()?;
        // The exports use Windows stdcall and the SAE J2534-1 fixed-width layouts above.
        macro_rules! export {
            ($name:literal, $ty:ty) => {{
                let name = concat!($name, "\0");
                let function = unsafe { GetProcAddress(library.0, name.as_ptr()) }
                    .ok_or_else(|| format!("OpenPort driver is missing {}.", $name))?;
                unsafe { mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(function) }
            }};
        }
        Ok(Self {
            open: export!("PassThruOpen", OpenFn),
            close: export!("PassThruClose", CloseFn),
            connect: export!("PassThruConnect", ConnectFn),
            disconnect: export!("PassThruDisconnect", CloseFn),
            write: export!("PassThruWriteMsgs", MessagesFn),
            read: export!("PassThruReadMsgs", MessagesFn),
            filter: export!("PassThruStartMsgFilter", FilterFn),
            version: export!("PassThruReadVersion", ReadVersionFn),
            ioctl: export!("PassThruIoctl", IoctlFn),
            _library: library,
        })
    }
}

pub struct OpenPort {
    api: Api,
    device: u32,
    channel: Option<u32>,
    app_session_requested: bool,
}

impl OpenPort {
    pub fn open() -> Result<(Self, Driver), String> {
        let api = Api::load()?;
        let mut device = 0;
        checked(unsafe { (api.open)(null(), &mut device) }, "PassThruOpen")?;
        let mut adapter = Self {
            api,
            device,
            channel: None,
            app_session_requested: false,
        };
        let mut channel = 0;
        checked(
            unsafe { (adapter.api.connect)(device, ISO15765, 0, 500_000, &mut channel) },
            "PassThruConnect",
        )?;
        adapter.channel = Some(channel);
        let mut filter = 0;
        let mut mask = Message::tx(u32::MAX, &[]);
        let mut reply = Message::tx(REPLY_ID, &[]);
        let mut flow_control = Message::tx(REQUEST_ID, &[]);
        checked(
            unsafe {
                (adapter.api.filter)(
                    channel,
                    FLOW_CONTROL_FILTER,
                    &mut mask,
                    &mut reply,
                    &mut flow_control,
                    &mut filter,
                )
            },
            "PassThruStartMsgFilter",
        )?;

        let driver = adapter.driver()?;
        adapter.app_session_requested = true;
        match adapter.exchange(&[0x10, 0x03])? {
            Reply::Data { .. } => Ok((adapter, driver)),
            _ => Err("ECU did not confirm extended diagnostics session.".into()),
        }
    }

    fn driver(&self) -> Result<Driver, String> {
        let mut firmware = [0; 256];
        let mut dll = [0; 256];
        let mut api = [0; 256];
        checked(
            unsafe {
                (self.api.version)(
                    self.device,
                    firmware.as_mut_ptr(),
                    dll.as_mut_ptr(),
                    api.as_mut_ptr(),
                )
            },
            "PassThruReadVersion",
        )?;
        let label = |bytes: [u8; 256]| {
            let end = bytes
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(bytes.len());
            String::from_utf8_lossy(&bytes[..end]).trim().to_string()
        };
        Ok(Driver {
            firmware: label(firmware),
            dll: label(dll),
            api: label(api),
        })
    }

    pub fn request(&self, request: Request) -> Result<Reply, String> {
        let payload = match request {
            Request::Read { item } => item.payload(),
            Request::KeepAlive => vec![0x3e, 0],
            _ => return Err("Unsupported adapter command".into()),
        };
        self.exchange(&payload)
    }

    fn exchange(&self, payload: &[u8]) -> Result<Reply, String> {
        let channel = self
            .channel
            .ok_or_else(|| "Adapter channel is closed".to_string())?;
        checked(
            unsafe { (self.api.ioctl)(channel, CLEAR_RX_BUFFER, null(), null_mut()) },
            "PassThruIoctl(CLEAR_RX_BUFFER)",
        )?;
        let mut message = Message::tx(REQUEST_ID, payload);
        let mut count = 1;
        checked(
            unsafe { (self.api.write)(channel, &mut message, &mut count, 100) },
            "PassThruWriteMsgs",
        )?;
        if count != 1 {
            return Err("OpenPort did not send the diagnostic request.".into());
        }
        let started = Instant::now();
        let mut deadline = started + Duration::from_millis(250);
        let mut pending = false;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            if remaining.is_zero() {
                break;
            }
            let mut received = Message::tx(0, &[]);
            count = 1;
            let timeout = remaining.as_millis().clamp(1, 50) as u32;
            let code = unsafe { (self.api.read)(channel, &mut received, &mut count, timeout) };
            if matches!(code, ERR_TIMEOUT | ERR_BUFFER_EMPTY) {
                continue;
            }
            checked(code, "PassThruReadMsgs")?;
            if count == 0 {
                continue;
            }
            let Some(body) = received.received() else {
                continue;
            };
            match classify(payload, body) {
                Response::Pending => {
                    pending = true;
                    deadline = started + Duration::from_millis(1_500);
                }
                Response::Negative(code) => return Ok(Reply::Unavailable { code }),
                Response::Positive(bytes) => {
                    let length = match payload {
                        [0x23, 0x14, .., len] => *len as usize + 1,
                        [0x01, _] => 3,
                        _ => bytes.len(),
                    };
                    if bytes.len() == length {
                        let offset = if payload[0] == 0x01 { 2 } else { 1 };
                        return Ok(Reply::Data {
                            bytes: bytes[offset..].to_vec(),
                        });
                    }
                }
                Response::Unrelated => {}
            }
        }
        if pending {
            return Err("ECU response remained pending past the diagnostic deadline.".into());
        }
        Ok(Reply::Timeout)
    }
}

impl Drop for OpenPort {
    fn drop(&mut self) {
        if let Some(channel) = self.channel {
            if self.app_session_requested {
                let _ = self.exchange(&[0x10, 0x01]);
            }
            unsafe { (self.api.disconnect)(channel) };
        }
        unsafe { (self.api.close)(self.device) };
    }
}

fn checked(code: i32, operation: &str) -> Result<(), String> {
    if code == 0 {
        Ok(())
    } else {
        Err(format!("{operation} failed (J2534 status 0x{code:02x})."))
    }
}
