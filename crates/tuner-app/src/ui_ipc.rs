use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::AgentTaskCommand;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub(crate) const UI_IPC_PROTOCOL: &str = "tuner-ui/v1";
const MAX_REQUEST_BYTES: usize = 1_000_000;
const MAX_CONNECTIONS: usize = 8;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LiveTraceRequest {
    pub window_ms: u64,
    pub sample_limit: usize,
    #[serde(default)]
    pub channels: Option<Vec<crate::live_ecu::Channel>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct UiIpcRequest {
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    pub action: String,
    #[serde(default)]
    pub agent_task: Option<AgentTaskCommand>,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub live_trace: Option<LiveTraceRequest>,
    #[serde(default)]
    pub live_edit: Option<crate::live_ecu::EditIntent>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub semantic_id: Option<String>,
    #[serde(default)]
    pub axis_index: Option<usize>,
    #[serde(default)]
    pub table_key: Option<String>,
    #[serde(default)]
    pub row: Option<usize>,
    #[serde(default)]
    pub column: Option<usize>,
    #[serde(default)]
    pub row_end: Option<usize>,
    #[serde(default)]
    pub column_end: Option<usize>,
    #[serde(default)]
    pub byte_offset: Option<usize>,
    #[serde(default)]
    pub byte_length: Option<usize>,
    #[serde(default)]
    pub hex: Option<String>,
    #[serde(default)]
    pub display_format: Option<String>,
    #[serde(default)]
    pub endianness: Option<String>,
    #[serde(default)]
    pub decimal_places: Option<u8>,
    #[serde(default)]
    pub map_rows: Option<u16>,
    #[serde(default)]
    pub map_columns: Option<u16>,
    #[serde(default)]
    pub map_rows_min: Option<u16>,
    #[serde(default)]
    pub map_rows_max: Option<u16>,
    #[serde(default)]
    pub map_columns_min: Option<u16>,
    #[serde(default)]
    pub map_columns_max: Option<u16>,
    #[serde(default)]
    pub scan_all: Option<bool>,
    #[serde(default)]
    pub map_start_address: Option<String>,
    #[serde(default)]
    pub map_end_address: Option<String>,
    #[serde(default)]
    pub minimum_score: Option<u8>,
    #[serde(default)]
    pub skip_mapped: Option<bool>,
    #[serde(default)]
    pub map_every_byte: Option<bool>,
    #[serde(default)]
    pub map_zoom_percent: Option<u16>,
    #[serde(default)]
    pub candidate_pane_width: Option<u16>,
    #[serde(default)]
    pub map_position: Option<[i32; 2]>,
    #[serde(default)]
    pub map_size: Option<[u32; 2]>,
    #[serde(default)]
    pub candidate_index: Option<usize>,
    #[serde(default)]
    pub map_axis_index: Option<usize>,
    #[serde(default)]
    pub axis_role: Option<String>,
    #[serde(default)]
    pub color_mode: Option<String>,
    #[serde(default)]
    pub color_range: Option<[f64; 2]>,
    #[serde(default)]
    pub color_range_scope: Option<String>,
    #[serde(default)]
    pub color_low: Option<[u8; 4]>,
    #[serde(default)]
    pub color_middle: Option<[u8; 4]>,
    #[serde(default)]
    pub color_high: Option<[u8; 4]>,
    #[serde(default)]
    pub forward: Option<bool>,
    #[serde(default)]
    pub edit_value: Option<String>,
    #[serde(default)]
    pub clamp: Option<String>,
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub formula: Option<String>,
    #[serde(default)]
    pub changed_only: Option<bool>,
    #[serde(default)]
    pub selected_semantic_ids: Option<Vec<String>>,
    #[serde(default)]
    pub window_id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<u64>,
    #[serde(default)]
    pub workspace_name: Option<String>,
}

#[cfg(test)]
impl UiIpcRequest {
    pub(crate) fn for_test(
        action: &str,
        semantic_id: &str,
        axis_index: Option<usize>,
        formula: Option<&str>,
    ) -> Self {
        Self {
            protocol: None,
            token: None,
            request_id: None,
            action: action.to_string(),
            agent_task: None,
            task_id: None,
            live_trace: None,
            live_edit: None,
            command: None,
            path: None,
            semantic_id: (!semantic_id.is_empty()).then(|| semantic_id.to_string()),
            axis_index,
            table_key: None,
            row: None,
            column: None,
            row_end: None,
            column_end: None,
            byte_offset: None,
            byte_length: None,
            hex: None,
            display_format: None,
            endianness: None,
            decimal_places: None,
            map_rows: None,
            map_columns: None,
            map_rows_min: None,
            map_rows_max: None,
            map_columns_min: None,
            map_columns_max: None,
            scan_all: None,
            map_start_address: None,
            map_end_address: None,
            minimum_score: None,
            skip_mapped: None,
            map_every_byte: None,
            map_zoom_percent: None,
            candidate_pane_width: None,
            map_position: None,
            map_size: None,
            candidate_index: None,
            map_axis_index: None,
            axis_role: None,
            color_mode: None,
            color_range: None,
            color_range_scope: None,
            color_low: None,
            color_middle: None,
            color_high: None,
            forward: None,
            edit_value: None,
            clamp: None,
            filter: None,
            query: None,
            formula: formula.map(str::to_string),
            changed_only: None,
            selected_semantic_ids: None,
            window_id: None,
            workspace_id: None,
            workspace_name: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct UiIpcEndpoint {
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub pid: u32,
    pub token: String,
    pub manifest_path: PathBuf,
}

#[derive(Debug, Serialize)]
pub(crate) struct UiIpcResponse {
    pub protocol: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub action: String,
    pub ok: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl UiIpcResponse {
    pub(crate) fn ok(
        request: &UiIpcRequest,
        message: impl Into<String>,
        data: Option<Value>,
    ) -> Self {
        Self {
            protocol: UI_IPC_PROTOCOL,
            request_id: request.request_id.clone(),
            action: request.action.clone(),
            ok: true,
            message: message.into(),
            data,
        }
    }

    pub(crate) fn error(
        request: Option<&UiIpcRequest>,
        action: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            protocol: UI_IPC_PROTOCOL,
            request_id: request.and_then(|request| request.request_id.clone()),
            action: action.into(),
            ok: false,
            message: message.into(),
            data: None,
        }
    }
}

pub(crate) struct UiIpcCall {
    pub request: UiIpcRequest,
    responder: Sender<UiIpcResponse>,
}

impl UiIpcCall {
    pub(crate) fn respond(self, response: UiIpcResponse) {
        let _ = self.responder.send(response);
    }
}

type WakeHook = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;

pub(crate) struct UiIpcServer {
    endpoint: UiIpcEndpoint,
    receiver: Receiver<UiIpcCall>,
    stop: Arc<AtomicBool>,
    wake: WakeHook,
    accept_thread: Option<JoinHandle<()>>,
}

impl UiIpcServer {
    pub(crate) fn start(endpoint_path: PathBuf) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let token = make_token()?;
        let endpoint = UiIpcEndpoint {
            protocol: UI_IPC_PROTOCOL.to_string(),
            host: "127.0.0.1".to_string(),
            port,
            pid: process::id(),
            token: token.clone(),
            manifest_path: endpoint_path,
        };
        write_endpoint(&endpoint)?;

        let (sender, receiver) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let wake: WakeHook = Arc::new(Mutex::new(None));
        let accept_stop = Arc::clone(&stop);
        let accept_wake = Arc::clone(&wake);
        let accept_token = token;
        let accept_thread = match thread::Builder::new()
            .name("tunernook-ui-ipc".to_string())
            .spawn(move || accept_loop(listener, sender, accept_token, accept_stop, accept_wake))
        {
            Ok(thread) => thread,
            Err(error) => {
                let _ = remove_endpoint_if_owned(&endpoint);
                return Err(error);
            }
        };

        Ok(Self {
            endpoint,
            receiver,
            stop,
            wake,
            accept_thread: Some(accept_thread),
        })
    }

    pub(crate) fn set_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.wake.lock() {
            *guard = Some(waker);
        }
    }

    pub(crate) fn try_recv(&self) -> Option<UiIpcCall> {
        self.receiver.try_recv().ok()
    }

    #[cfg(test)]
    pub(crate) fn endpoint(&self) -> &UiIpcEndpoint {
        &self.endpoint
    }

    pub(crate) fn public_summary(&self) -> Value {
        json!({
            "protocol": self.endpoint.protocol,
            "host": self.endpoint.host,
            "port": self.endpoint.port,
            "pid": self.endpoint.pid,
            "manifest_path": self.endpoint.manifest_path,
        })
    }
}

impl Drop for UiIpcServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
        let _ = remove_endpoint_if_owned(&self.endpoint);
    }
}

fn make_token() -> io::Result<String> {
    use std::fmt::Write as _;

    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    let mut token = String::with_capacity(64);
    for byte in bytes {
        write!(token, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(token)
}

fn normalized_request_line(line: &str) -> &str {
    line.strip_prefix('\u{feff}').unwrap_or(line)
}

fn read_request_frame<'a>(
    reader: &mut impl BufRead,
    buffer: &'a mut Vec<u8>,
) -> io::Result<Option<&'a str>> {
    buffer.clear();
    // Allow a UTF-8 BOM and CRLF, plus one byte to detect an oversized frame.
    const READ_LIMIT: u64 = MAX_REQUEST_BYTES as u64 + 6;
    let read = reader.take(READ_LIMIT).read_until(b'\n', buffer)?;
    if read == 0 {
        return Ok(None);
    }
    let mut payload = buffer.as_slice();
    if let Some(without_lf) = payload.strip_suffix(b"\n") {
        payload = without_lf.strip_suffix(b"\r").unwrap_or(without_lf);
    }
    let size = payload
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(payload)
        .len();
    if size > MAX_REQUEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Request exceeds the {MAX_REQUEST_BYTES}-byte limit."),
        ));
    }
    let text = std::str::from_utf8(payload)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(Some(normalized_request_line(text)))
}

fn write_endpoint(endpoint: &UiIpcEndpoint) -> io::Result<()> {
    if let Some(parent) = endpoint.manifest_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let contents = serde_json::to_vec_pretty(endpoint).map_err(io::Error::other)?;
    // Replace the directory entry instead of opening the old destination.
    let staged = endpoint
        .manifest_path
        .with_file_name(format!(".tunernook-endpoint-{}.tmp", make_token()?));
    let mut file = create_private_file(&staged)?;
    let written = file.write_all(&contents);
    drop(file);
    let result = written.and_then(|()| fs::rename(&staged, &endpoint.manifest_path));
    if result.is_err() {
        let _ = fs::remove_file(staged);
    }
    result
}

#[cfg(unix)]
fn create_private_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
fn create_private_file(path: &Path) -> io::Result<File> {
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle},
    };
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::{LocalFree, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{
            CreateFileW, GetVolumeInformationByHandleW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL,
        },
        System::SystemServices::FILE_PERSISTENT_ACLS,
    };

    let full_path = fs::canonicalize(path.parent().unwrap_or_else(|| Path::new(".")))?.join(
        path.file_name()
            .expect("staged endpoint must have a file name"),
    );
    let wide_path: Vec<u16> = full_path.as_os_str().encode_wide().collect();
    if wide_path.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains NUL",
        ));
    }
    let wide_path: Vec<u16> = wide_path.into_iter().chain([0]).collect();
    // A protected DACL grants full access only to the file owner.
    let dacl: Vec<u16> = "D:P(A;;FA;;;OW)".encode_utf16().chain([0]).collect();
    let mut descriptor = null_mut();
    // SAFETY: Both strings are NUL-terminated, the descriptor and security
    // attributes outlive CreateFileW, and each resource has a single owner.
    let file = unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            dacl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let security = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let handle = CreateFileW(
            wide_path.as_ptr(),
            GENERIC_WRITE,
            0,
            &security,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        let result = if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(File::from_raw_handle(handle))
        };
        LocalFree(descriptor);
        result
    }?;
    let mut flags = 0;
    // SAFETY: The file stays open; only the flags output pointer is non-null.
    let status = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    };
    if status == 0 || flags & FILE_PERSISTENT_ACLS == 0 {
        let error = if status == 0 {
            io::Error::last_os_error()
        } else {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "NookLink requires a filesystem that preserves Windows ACLs",
            )
        };
        drop(file);
        let _ = fs::remove_file(full_path);
        return Err(error);
    }
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn create_private_file(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Cannot create a private NookLink endpoint on this platform.",
    ))
}

fn remove_endpoint_if_owned(endpoint: &UiIpcEndpoint) -> io::Result<()> {
    let owned = fs::symlink_metadata(&endpoint.manifest_path)
        .ok()
        .filter(|metadata| metadata.file_type().is_file())
        .and_then(|_| fs::read_to_string(&endpoint.manifest_path).ok())
        .and_then(|contents| serde_json::from_str::<UiIpcEndpoint>(&contents).ok())
        .is_some_and(|current| current.token == endpoint.token && current.pid == endpoint.pid);
    if owned {
        fs::remove_file(&endpoint.manifest_path)?;
    }
    Ok(())
}

struct ConnectionSlot(Arc<AtomicUsize>);

impl ConnectionSlot {
    fn acquire(count: &Arc<AtomicUsize>) -> Option<Self> {
        count
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |active| {
                (active < MAX_CONNECTIONS).then_some(active + 1)
            })
            .ok()?;
        Some(Self(Arc::clone(count)))
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn accept_loop(
    listener: TcpListener,
    sender: Sender<UiIpcCall>,
    token: String,
    stop: Arc<AtomicBool>,
    wake: WakeHook,
) {
    let connection_count = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                let Some(slot) = ConnectionSlot::acquire(&connection_count) else {
                    continue;
                };
                let connection_sender = sender.clone();
                let connection_token = token.clone();
                let connection_stop = Arc::clone(&stop);
                let connection_wake = Arc::clone(&wake);
                let _ = thread::Builder::new()
                    .name("tunernook-ui-ipc-client".to_string())
                    .spawn(move || {
                        let _slot = slot;
                        serve_connection(
                            stream,
                            connection_sender,
                            connection_token,
                            connection_stop,
                            connection_wake,
                        )
                    });
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }
}

fn serve_connection(
    stream: TcpStream,
    sender: Sender<UiIpcCall>,
    token: String,
    stop: Arc<AtomicBool>,
    wake: WakeHook,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(RESPONSE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(RESPONSE_TIMEOUT));
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();

    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let request_line = match read_request_frame(&mut reader, &mut line) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) => {
                let response = UiIpcResponse::error(
                    None,
                    "request",
                    format!("Could not read JSONL request: {error}"),
                );
                let _ = write_response(reader.get_mut(), &response);
                break;
            }
        };
        let response = match parse_request(request_line) {
            Ok(request) => authenticate_and_enqueue(request, &sender, &token, &stop, &wake),
            Err(error) => {
                UiIpcResponse::error(None, "request", format!("Invalid JSONL request: {error}"))
            }
        };
        let write_result = write_response(reader.get_mut(), &response);
        if write_result.is_err() {
            break;
        }
    }
}

fn parse_request(line: &str) -> serde_json::Result<UiIpcRequest> {
    let value: Value = serde_json::from_str(line)?;
    if let Some(fields) = value.as_object() {
        let payload_field = match fields.get("action").and_then(Value::as_str).map(str::trim) {
            Some("live_telemetry") => Some("live_trace"),
            Some("live_edit_proposal") => Some("live_edit"),
            _ => None,
        };
        if let Some(payload_field) = payload_field {
            if fields.keys().any(|field| {
                !matches!(
                    field.as_str(),
                    "protocol" | "token" | "request_id" | "action" | "task_id"
                ) && field != payload_field
            }) {
                return Err(serde::de::Error::custom(
                    "Live ECU actions accept only a task ID and their typed payload.",
                ));
            }
        }
    }
    serde_json::from_value(value)
}

fn authenticate_and_enqueue(
    request: UiIpcRequest,
    sender: &Sender<UiIpcCall>,
    token: &str,
    stop: &Arc<AtomicBool>,
    wake: &WakeHook,
) -> UiIpcResponse {
    if request.protocol.as_deref() != Some(UI_IPC_PROTOCOL) {
        return UiIpcResponse::error(
            Some(&request),
            request.action.clone(),
            format!("Unsupported protocol; expected {UI_IPC_PROTOCOL}."),
        );
    }
    if request.token.as_deref() != Some(token) {
        return UiIpcResponse::error(
            Some(&request),
            request.action.clone(),
            "Invalid local UI-control token.",
        );
    }
    let action = request.action.clone();
    let (responder, receiver) = mpsc::channel();
    if sender.send(UiIpcCall { request, responder }).is_err() {
        return UiIpcResponse::error(None, action, "The TunerNook UI is no longer available.");
    }
    if let Ok(guard) = wake.lock() {
        if let Some(waker) = guard.as_ref() {
            waker();
        }
    }
    let started = Instant::now();
    loop {
        if stop.load(Ordering::Acquire) {
            return UiIpcResponse::error(None, action, "The TunerNook UI is shutting down.");
        }
        if started.elapsed() >= RESPONSE_TIMEOUT {
            return UiIpcResponse::error(
                None,
                action,
                "Timed out waiting for the TunerNook UI thread to respond.",
            );
        }
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(response) => return response,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return UiIpcResponse::error(None, action, "The UI request was cancelled.");
            }
        }
    }
}

fn write_response(writer: &mut TcpStream, response: &UiIpcResponse) -> io::Result<()> {
    let mut payload = serde_json::to_vec(response).map_err(io::Error::other)?;
    payload.push(b'\n');
    writer.write_all(&payload)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentTaskCommand;
    use std::net::TcpStream;
    use std::thread;

    #[test]
    fn parses_agent_task_start_without_affecting_legacy_requests() {
        let request: UiIpcRequest = serde_json::from_str(
            r#"{"action":"agent_task","agent_task":{"kind":"start","capability":"diagnostics","goal":"check mappings"}}"#,
        ).unwrap();
        assert!(matches!(
            request.agent_task,
            Some(AgentTaskCommand::Start { .. })
        ));
        assert!(serde_json::from_str::<UiIpcRequest>(r#"{"action":"ping"}"#).is_ok());
    }

    #[test]
    fn parses_task_id_for_raw_byte_reads() {
        let request: UiIpcRequest = serde_json::from_str(
            r#"{"action":"read_bin_bytes","task_id":"task-1","byte_offset":0,"byte_length":1}"#,
        )
        .unwrap();
        assert_eq!(request.task_id.as_deref(), Some("task-1"));
    }

    #[test]
    fn live_ecu_wire_action_rejects_unrelated_top_level_parameters() {
        let valid = r#"{"protocol":"tuner-ui/v1","token":"synthetic","action":"live_telemetry","task_id":"id","live_trace":{"window_ms":1000,"sample_limit":0}}"#;
        assert!(parse_request(valid).is_ok());
        for extra in [
            r#""path":"trace.json""#,
            r#""byte_offset":22"#,
            r#""raw_address":23"#,
        ] {
            let envelope = &valid[..valid.len() - 1];
            let invalid = format!("{envelope},{extra}}}");
            assert!(serde_json::from_str::<UiIpcRequest>(&invalid).is_ok());
            assert!(parse_request(&invalid).is_err());
        }
    }

    #[test]
    fn local_server_authenticates_and_round_trips_a_request() {
        let manifest = std::env::temp_dir().join(format!(
            "tunernook-ui-ipc-test-{}-{}.json",
            process::id(),
            make_token().unwrap()
        ));
        let server = UiIpcServer::start(manifest.clone()).unwrap();
        let endpoint = server.endpoint().clone();
        let mut stream = loop {
            match TcpStream::connect((endpoint.host.as_str(), endpoint.port)) {
                Ok(stream) => break stream,
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        };
        let request = json!({
            "protocol": UI_IPC_PROTOCOL,
            "token": endpoint.token,
            "request_id": "test-1",
            "action": "ping"
        });
        writeln!(stream, "{request}").unwrap();
        stream.flush().unwrap();

        let call = loop {
            if let Some(call) = server.try_recv() {
                break call;
            }
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(call.request.action, "ping");
        call.respond(UiIpcResponse::ok(
            &UiIpcRequest {
                protocol: Some(UI_IPC_PROTOCOL.to_string()),
                token: None,
                request_id: Some("test-1".to_string()),
                action: "ping".to_string(),
                agent_task: None,
                task_id: None,
                live_trace: None,
                live_edit: None,
                command: None,
                path: None,
                semantic_id: None,
                axis_index: None,
                table_key: None,
                row: None,
                column: None,
                row_end: None,
                column_end: None,
                byte_offset: None,
                byte_length: None,
                hex: None,
                display_format: None,
                endianness: None,
                decimal_places: None,
                map_rows: None,
                map_columns: None,
                map_rows_min: None,
                map_rows_max: None,
                map_columns_min: None,
                map_columns_max: None,
                scan_all: None,
                map_start_address: None,
                map_end_address: None,
                minimum_score: None,
                skip_mapped: None,
                map_every_byte: None,
                map_zoom_percent: None,
                candidate_pane_width: None,
                map_position: None,
                map_size: None,
                candidate_index: None,
                map_axis_index: None,
                axis_role: None,
                color_mode: None,
                color_range: None,
                color_range_scope: None,
                color_low: None,
                color_middle: None,
                color_high: None,
                forward: None,
                edit_value: None,
                clamp: None,
                filter: None,
                query: None,
                formula: None,
                changed_only: None,
                selected_semantic_ids: None,
                window_id: None,
                workspace_id: None,
                workspace_name: None,
            },
            "pong",
            None,
        ));

        let mut response_line = String::new();
        BufReader::new(stream)
            .read_line(&mut response_line)
            .unwrap();
        let response: Value = serde_json::from_str(&response_line).unwrap();
        assert_eq!(response["ok"], true);
        assert_eq!(response["message"], "pong");
        drop(server);
        assert!(!manifest.exists());
    }

    #[test]
    fn request_frame_stops_at_the_limit_without_reading_the_rest() {
        let mut source = io::Cursor::new(vec![b' '; MAX_REQUEST_BYTES + 32]);
        let mut buffer = Vec::new();
        let result = read_request_frame(&mut source, &mut buffer);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(source.position() <= (MAX_REQUEST_BYTES + 6) as u64);
    }

    #[test]
    fn request_frame_accepts_bom_and_crlf_at_payload_limit() {
        let mut bytes = b"\xef\xbb\xbf".to_vec();
        bytes.extend(std::iter::repeat_n(b' ', MAX_REQUEST_BYTES));
        bytes.extend_from_slice(b"\r\nx\n");
        let mut source = io::Cursor::new(bytes);
        let mut buffer = Vec::new();
        assert_eq!(
            read_request_frame(&mut source, &mut buffer)
                .unwrap()
                .unwrap()
                .len(),
            MAX_REQUEST_BYTES
        );
        assert_eq!(
            read_request_frame(&mut source, &mut buffer).unwrap(),
            Some("x")
        );
        assert_eq!(read_request_frame(&mut source, &mut buffer).unwrap(), None);
    }

    #[test]
    fn connection_slots_are_bounded_and_released() {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut slots = (0..MAX_CONNECTIONS)
            .map(|_| ConnectionSlot::acquire(&count).expect("available slot"))
            .collect::<Vec<_>>();
        assert!(ConnectionSlot::acquire(&count).is_none());
        drop(slots.pop());
        assert!(ConnectionSlot::acquire(&count).is_some());
    }

    #[test]
    fn endpoint_manifest_replaces_the_path_without_rewriting_a_linked_file() {
        let dir =
            std::env::temp_dir().join(format!("tunernook-manifest-{}", make_token().unwrap()));
        fs::create_dir(&dir).unwrap();
        let original = dir.join("original");
        let manifest = dir.join("endpoint.json");
        fs::write(&original, b"untouched").unwrap();
        fs::hard_link(&original, &manifest).unwrap();
        let server = UiIpcServer::start(manifest.clone()).unwrap();
        let preserved = fs::read(&original).unwrap();
        let endpoint = fs::read(&manifest).unwrap();
        #[cfg(windows)]
        assert_private_windows_manifest(&manifest);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&manifest).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        drop(server);
        fs::remove_file(original).unwrap();
        fs::remove_dir(dir).unwrap();
        assert_eq!(preserved, b"untouched");
        let endpoint: UiIpcEndpoint = serde_json::from_slice(&endpoint).unwrap();
        assert_eq!(endpoint.token.len(), 64);
        assert!(endpoint.token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[cfg(windows)]
    fn assert_private_windows_manifest(path: &Path) {
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::null_mut;
        use windows_sys::Win32::{
            Foundation::LocalFree,
            Security::{
                Authorization::{
                    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
                    SDDL_REVISION_1, SE_FILE_OBJECT,
                },
                DACL_SECURITY_INFORMATION,
            },
        };

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut descriptor = null_mut();
        let mut text = null_mut();
        let mut len = 0;
        // SAFETY: The path is NUL-terminated, output pointers are valid, and
        // successful calls return allocations that are freed with LocalFree.
        let sddl = unsafe {
            let status = GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            );
            assert_eq!(status, 0);
            let converted = ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                &mut len,
            );
            LocalFree(descriptor);
            assert_ne!(converted, 0);
            let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, len as usize));
            LocalFree(text.cast());
            value
        };
        assert_eq!(sddl.trim_end_matches('\0'), "D:P(A;;FA;;;OW)");
    }

    #[test]
    fn jsonl_parser_accepts_a_windows_utf8_bom() {
        let request: UiIpcRequest =
            serde_json::from_str(normalized_request_line("{\"action\":\"ping\"}"))
                .expect("plain JSON should parse");
        assert_eq!(request.action, "ping");
        let bom_request: UiIpcRequest =
            serde_json::from_str(normalized_request_line("\u{feff}{\"action\":\"ping\"}"))
                .expect("the normalized JSONL line should parse");
        assert_eq!(bom_request.action, "ping");
    }
}
