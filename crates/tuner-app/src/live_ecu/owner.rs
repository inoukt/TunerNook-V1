use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::edit_review::{current_binding, EditCommand, EditOutcome};
use super::telemetry::Packet;
use super::transport::{
    AdapterInfo, Capabilities, EditCapability, End, LiveSession, ShadowObservation, Status,
    WorkspaceBinding,
};
use super::EditIntent;

const CONTACT_TIMEOUT_MS: u64 = 3_000;

pub(super) struct Link {
    pub(super) strategy: String,
    pub(super) adapter: AdapterInfo,
    pub(super) capabilities: Capabilities,
}

pub(super) enum PollEvent {
    Idle,
    Sample { packet: Packet, received_ms: u64 },
    Timeout,
    Malformed,
    Overrides(ShadowObservation),
}

pub(super) trait Adapter {
    fn open(&mut self, now: &dyn Fn() -> u64) -> Result<Link, String>;
    fn poll(&mut self, now: &dyn Fn() -> u64) -> Result<PollEvent, String>;
    fn sample_published(&mut self) {}
    fn close(&mut self);

    /// True only when independent ECU evidence verifies the firmware, profile and XDF.
    fn verified_edits(&self, _workspace: &WorkspaceBinding) -> bool {
        false
    }

    /// Resolve semantic cells in the adapter and independently recheck device identity.
    /// Keep uncertain transaction state across reconnects.
    fn edit(&mut self, _intent: EditIntent, _command: EditCommand) -> EditResult {
        Err("Live edits are unavailable for this adapter.".into())
    }
}

type EditResult = Result<EditOutcome, String>;
struct EditJob {
    intent: EditIntent,
    command: EditCommand,
    reply: mpsc::Sender<EditResult>,
}

struct Worker {
    stop: mpsc::Sender<()>,
    edits: mpsc::SyncSender<EditJob>,
    thread: JoinHandle<()>,
}

pub(super) struct Controller {
    epoch: Instant,
    pub(super) state: Arc<Mutex<LiveSession>>,
    worker: Option<Worker>,
}

impl Default for Controller {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
            state: Arc::new(Mutex::new(LiveSession::default())),
            worker: None,
        }
    }
}

impl Controller {
    pub(super) fn now(&self) -> u64 {
        elapsed_ms(self.epoch)
    }

    pub(super) fn ready(&mut self) -> bool {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.thread.is_finished())
        {
            if let Some(worker) = self.worker.take() {
                let _ = worker.thread.join();
            }
        }
        self.worker.is_none()
    }

    pub(super) fn connect<A: Adapter, F: FnOnce() -> Result<A, String> + Send + 'static>(
        &mut self,
        workspace: WorkspaceBinding,
        factory: F,
    ) -> Result<(), String> {
        if !self.ready() {
            return Err("Waiting for the previous adapter session to close.".into());
        }
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(|error| error.to_string())?;
        let id = random
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        self.state.lock().unwrap().begin(id, workspace, self.now());
        let (stop, stopped) = mpsc::channel();
        let (edits, edit_jobs) = mpsc::sync_channel(1);
        let state = Arc::clone(&self.state);
        let epoch = self.epoch;
        let worker = thread::Builder::new()
            .name("tuner-live-ecu".into())
            .spawn(move || {
                if stopped.try_recv() != Err(mpsc::TryRecvError::Empty) {
                    return;
                }
                match factory() {
                    Ok(mut adapter) => {
                        if stopped.try_recv() != Err(mpsc::TryRecvError::Empty) {
                            return;
                        }
                        if let Err(error) =
                            run_adapter(&mut adapter, &state, epoch, &stopped, &edit_jobs)
                        {
                            fail(&state, epoch, error);
                        }
                        adapter.close();
                    }
                    Err(error) => fail(&state, epoch, error),
                }
            });
        match worker {
            Ok(thread) => {
                self.worker = Some(Worker {
                    stop,
                    edits,
                    thread,
                })
            }
            Err(error) => {
                let mut state = self.state.lock().unwrap();
                state.finish(End::Disconnected, self.now());
                state.status = Status::Failed;
                return Err(error.to_string());
            }
        }
        Ok(())
    }

    pub(super) fn edit(
        &self,
        intent: &EditIntent,
        command: EditCommand,
    ) -> Result<mpsc::Receiver<EditResult>, String> {
        let worker = self
            .worker
            .as_ref()
            .ok_or("Connect a verified adapter first.")?;
        let (reply, result) = mpsc::channel();
        worker
            .edits
            .try_send(EditJob {
                intent: intent.clone(),
                command,
                reply,
            })
            .map_err(|_| "The live adapter is busy or disconnected.")?;
        Ok(result)
    }

    pub(super) fn disconnect(&mut self, end: End) {
        if let Some(worker) = &self.worker {
            let _ = worker.stop.send(());
        }
        self.state.lock().unwrap().finish(end, self.now());
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.stop.send(());
            let _ = worker.thread.join();
        }
    }
}

fn elapsed_ms(epoch: Instant) -> u64 {
    epoch.elapsed().as_millis() as u64
}

fn run_adapter(
    adapter: &mut impl Adapter,
    state: &Mutex<LiveSession>,
    epoch: Instant,
    stopped: &mpsc::Receiver<()>,
    edit_jobs: &mpsc::Receiver<EditJob>,
) -> Result<(), String> {
    let now = || elapsed_ms(epoch);
    let link = adapter.open(&now)?;
    {
        let mut state = state.lock().unwrap();
        state.strategy = Some(link.strategy);
        state.driver = Some(link.adapter);
        state.capabilities = link.capabilities;
        state.capabilities.live_edit = if adapter.verified_edits(&state.workspace) {
            EditCapability::Verified
        } else {
            EditCapability::Unavailable
        };
    }
    let mut last_sample_ms = now();
    while stopped.try_recv() == Err(mpsc::TryRecvError::Empty) {
        if now().saturating_sub(last_sample_ms) >= CONTACT_TIMEOUT_MS {
            return Err("No new ECU telemetry for 3 seconds.".into());
        }
        let event = adapter.poll(&now)?;
        if let Some(received_ms) = publish_event(state, event) {
            last_sample_ms = received_ms;
            adapter.sample_published();
        }
        if let Ok(job) = edit_jobs.try_recv() {
            let result = edit_on_worker(adapter, state, &now, job.intent, job.command);
            let _ = job.reply.send(result);
        }
        match stopped.recv_timeout(Duration::from_millis(5)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            _ => break,
        }
    }
    Ok(())
}

fn edit_on_worker(
    adapter: &mut impl Adapter,
    state: &Mutex<LiveSession>,
    now: &dyn Fn() -> u64,
    intent: EditIntent,
    command: EditCommand,
) -> EditResult {
    // Serialize disconnect and identity changes with the adapter operation.
    let state = state.lock().unwrap();
    let snapshot = state
        .snapshot(now())
        .ok_or("The live session disconnected.")?;
    if snapshot.session_id != intent.session_id
        || current_binding(&snapshot).is_none_or(|(hash, slot)| {
            intent.profile_sha256 != hash || intent.map_slot != Some(slot)
        })
    {
        return Err("The ECU session, profile or live map slot changed.".into());
    }
    if snapshot.capabilities.live_edit != EditCapability::Verified
        || !adapter.verified_edits(&snapshot.workspace)
    {
        return Err("Live edits require a verified ECU adapter and firmware binding.".into());
    }
    if command.mutates() && state.capture().is_some_and(|capture| capture.end.is_none()) {
        return Err("Stop recording before changing the live overlay.".into());
    }
    adapter.edit(intent, command)
}

pub(super) fn publish_event(state: &Mutex<LiveSession>, event: PollEvent) -> Option<u64> {
    let mut state = state.lock().unwrap();
    if !matches!(state.status, Status::Connecting | Status::Streaming) {
        return None;
    }
    match event {
        PollEvent::Sample {
            packet,
            received_ms,
        } => {
            if state.publish(packet, received_ms) {
                return Some(received_ms);
            }
        }
        PollEvent::Overrides(observation) => state.overrides = Some(observation),
        PollEvent::Timeout => state.timed_out(),
        PollEvent::Malformed => state.stats.malformed_frames += 1,
        PollEvent::Idle => {}
    }
    None
}

fn fail(state: &Mutex<LiveSession>, epoch: Instant, error: String) {
    let mut state = state.lock().unwrap();
    if state.status != Status::Disconnected {
        state.finish(End::Disconnected, elapsed_ms(epoch));
        state.status = Status::Failed;
        state.message = Some(error);
    }
}
