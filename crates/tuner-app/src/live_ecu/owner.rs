use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::telemetry::Packet;
use super::transport::{
    AdapterInfo, Capabilities, End, LiveSession, ShadowObservation, Status, WorkspaceBinding,
};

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
}

pub(super) struct Controller {
    epoch: Instant,
    pub(super) state: Arc<Mutex<LiveSession>>,
    worker: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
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
            .is_some_and(|(_, worker)| worker.is_finished())
        {
            if let Some((_, worker)) = self.worker.take() {
                let _ = worker.join();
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
                        if let Err(error) = run_adapter(&mut adapter, &state, epoch, &stopped) {
                            fail(&state, epoch, error);
                        }
                        adapter.close();
                    }
                    Err(error) => fail(&state, epoch, error),
                }
            });
        match worker {
            Ok(worker) => self.worker = Some((stop, worker)),
            Err(error) => {
                let mut state = self.state.lock().unwrap();
                state.finish(End::Disconnected, self.now());
                state.status = Status::Failed;
                return Err(error.to_string());
            }
        }
        Ok(())
    }

    pub(super) fn disconnect(&mut self, end: End) {
        if let Some((stop, _)) = &self.worker {
            let _ = stop.send(());
        }
        self.state.lock().unwrap().finish(end, self.now());
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        if let Some((stop, worker)) = self.worker.take() {
            let _ = stop.send(());
            let _ = worker.join();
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
) -> Result<(), String> {
    let now = || elapsed_ms(epoch);
    let link = adapter.open(&now)?;
    {
        let mut state = state.lock().unwrap();
        state.strategy = Some(link.strategy);
        state.driver = Some(link.adapter);
        state.capabilities = link.capabilities;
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
        match stopped.recv_timeout(Duration::from_millis(5)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            _ => break,
        }
    }
    Ok(())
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
