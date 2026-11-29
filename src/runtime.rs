use crate::{
    discovery::{self, Discovery, Peer},
    geometry::{Layout, Monitor},
    identity::Identity,
    pairing::{self, Binding, Offer},
    protocol::{self, Message, VERSION},
    session::{self, Feedback, HubCommand, HubSignals, PeerConnection},
    store::{Store, TrustedPeer, validate_name},
    tls,
};
use anyhow::{Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, broadcast, mpsc, oneshot, watch},
    task::JoinSet,
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use zeroize::Zeroizing;

pub enum Command {
    StopSharing,
    OfferPin,
    CancelPin,
    Enable,
    Probe,
    Monitor(String),
    Pair {
        address: String,
        pin: Zeroizing<String>,
        expected: Option<String>,
    },
    Connect {
        address: String,
        expected: Option<String>,
    },
    Disconnect(String),
    Revoke(String),
    Layout {
        fingerprint: String,
        layout: Layout,
    },
    SetClipboardSync {
        fingerprint: String,
        enabled: bool,
    },
    SetName(String),
    SetHideTray(bool),
    SetHandoffSettings(crate::store::HandoffSettings),
    MarkAutostartPrompted,
    TakeControl,
}
pub enum Event {
    Show,
    Name(String),
    HandoffSettings(crate::store::HandoffSettings),
    Preferences {
        hide_tray: bool,
        autostart_prompted: bool,
    },
    Status(String),
    Backend(String),
    Monitors(Vec<Monitor>),
    SelectedMonitor(Option<String>),
    Peers(Vec<Peer>),
    Trusted(BTreeMap<String, TrustedPeer>),
    Connections(Vec<PeerConnection>),
    Connecting(Vec<String>),
    Pin {
        value: Zeroizing<String>,
        deadline: Instant,
    },
    PinClosed,
    Confirm {
        fingerprint: String,
        name: String,
        deadline: Instant,
        reply: oneshot::Sender<bool>,
    },
    Listening(u16),
    Enabled(bool),
    Feedback(Feedback),
    Exited(Option<String>),
}
type RepaintSlot = Arc<std::sync::Mutex<Option<Box<dyn Fn() + Send + Sync>>>>;

#[derive(Clone, Serialize, Deserialize)]
struct Endpoint {
    port: u16,
    #[serde(with = "zeroizing_string")]
    token: Zeroizing<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
enum WireCommand {
    Show,
    OfferPin,
    CancelPin,
    Enable,
    Probe,
    Monitor(String),
    Pair {
        address: String,
        #[serde(with = "zeroizing_string")]
        pin: Zeroizing<String>,
        expected: Option<String>,
    },
    Connect {
        address: String,
        expected: Option<String>,
    },
    Disconnect(String),
    Revoke(String),
    Layout {
        fingerprint: String,
        layout: Layout,
    },
    SetClipboardSync {
        fingerprint: String,
        enabled: bool,
    },
    SetName(String),
    SetHideTray(bool),
    SetHandoffSettings(crate::store::HandoffSettings),
    MarkAutostartPrompted,
    TakeControl,
    StopSharing,
    ConfirmResponse {
        id: u64,
        answer: bool,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
enum WireEvent {
    Show,
    Name(String),
    HandoffSettings(crate::store::HandoffSettings),
    Preferences {
        hide_tray: bool,
        autostart_prompted: bool,
    },
    Status(String),
    Backend(String),
    Monitors(Vec<Monitor>),
    SelectedMonitor(Option<String>),
    Peers(Vec<Peer>),
    Trusted(BTreeMap<String, TrustedPeer>),
    Connections(Vec<PeerConnection>),
    Connecting(Vec<String>),
    Pin {
        #[serde(with = "zeroizing_string")]
        value: Zeroizing<String>,
        remaining_ms: u64,
    },
    PinClosed,
    Confirm {
        id: u64,
        fingerprint: String,
        name: String,
        remaining_ms: u64,
    },
    Listening(u16),
    Enabled(bool),
    Feedback(Feedback),
    Exited(Option<String>),
}

impl WireCommand {
    fn from_command(command: Command) -> Option<Self> {
        Some(match command {
            Command::StopSharing => Self::StopSharing,
            Command::OfferPin => Self::OfferPin,
            Command::CancelPin => Self::CancelPin,
            Command::Enable => Self::Enable,
            Command::Probe => Self::Probe,
            Command::Monitor(id) => Self::Monitor(id),
            Command::Pair {
                address,
                pin,
                expected,
            } => Self::Pair {
                address,
                pin,
                expected,
            },
            Command::Connect { address, expected } => Self::Connect { address, expected },
            Command::Disconnect(fp) => Self::Disconnect(fp),
            Command::Revoke(fp) => Self::Revoke(fp),
            Command::Layout {
                fingerprint,
                layout,
            } => Self::Layout {
                fingerprint,
                layout,
            },
            Command::SetClipboardSync {
                fingerprint,
                enabled,
            } => Self::SetClipboardSync {
                fingerprint,
                enabled,
            },
            Command::SetName(name) => Self::SetName(name),
            Command::SetHideTray(hide) => Self::SetHideTray(hide),
            Command::SetHandoffSettings(settings) => Self::SetHandoffSettings(settings),
            Command::MarkAutostartPrompted => Self::MarkAutostartPrompted,
            Command::TakeControl => Self::TakeControl,
        })
    }
}

mod zeroizing_string {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use zeroize::Zeroizing;

    pub fn serialize<S>(value: &Zeroizing<String>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        value.as_str().serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Zeroizing<String>, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer).map(Zeroizing::new)
    }
}

impl WireEvent {
    fn cache_key(&self) -> Option<String> {
        Some(match self {
            Self::Show | Self::Exited(_) | Self::Confirm { .. } => return None,
            Self::Name(_) => "name".into(),
            Self::HandoffSettings(_) => "handoff".into(),
            Self::Preferences { .. } => "preferences".into(),
            Self::Status(_) => "status".into(),
            Self::Backend(_) => "backend".into(),
            Self::Monitors(_) => "monitors".into(),
            Self::SelectedMonitor(_) => "selected-monitor".into(),
            Self::Peers(_) => "peers".into(),
            Self::Trusted(_) => "trusted".into(),
            Self::Connections(_) => "connections".into(),
            Self::Connecting(_) => "connecting".into(),
            Self::Pin { .. } | Self::PinClosed => "pin".into(),
            Self::Listening(_) => "listening".into(),
            Self::Enabled(_) => "enabled".into(),
            Self::Feedback(_) => "feedback".into(),
        })
    }
}

pub struct Worker {
    pub commands: mpsc::Sender<Command>,
    pub events: mpsc::Receiver<Event>,
    pub fingerprint: String,
    pub directory: PathBuf,
    repaint: RepaintSlot,
    _state_lock: Option<std::fs::File>,
    _ui_lock: Option<std::fs::File>,
    stop: watch::Sender<u64>,
    quit: watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
    remote: bool,
}
impl Worker {
    pub fn start(
        directory: PathBuf,
        name: String,
        port: u16,
        auto_connect: Option<String>,
    ) -> Result<Self> {
        validate_name(&name)?;
        let state_lock = crate::identity::lock_directory(&directory)?;
        let identity = Arc::new(Identity::load_or_create(&directory)?);
        let fingerprint = identity.fingerprint.clone();
        let store = Store::load(&directory)?;
        if let Some(fp) = &auto_connect {
            crate::store::validate_fingerprint(fp)?;
            ensure!(
                store.trusted(fp),
                "Auto-connect peer must already be paired"
            );
        }
        let (commands, rx) = mpsc::channel(32);
        let (tx, events) = mpsc::channel(128);
        let (stop, _) = watch::channel(0);
        let (quit, quit_rx) = watch::channel(false);
        let repaint: RepaintSlot = Arc::new(std::sync::Mutex::new(None));
        let repaint_thread = repaint.clone();
        let identity_thread = identity.clone();
        let stop_thread = stop.clone();
        let worker_directory = directory.clone();
        let thread = std::thread::Builder::new()
            .name("ravel-network".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => {
                        let local = tokio::task::LocalSet::new();
                        let event_tx = tx.clone();
                        let result = runtime.block_on(local.run_until(work(
                            directory,
                            name,
                            port,
                            identity_thread,
                            store,
                            rx,
                            tx,
                            repaint_thread,
                            stop_thread,
                            quit_rx,
                            auto_connect,
                        )));
                        if let Err(e) = &result {
                            let _ =
                                event_tx.try_send(Event::Status(format!("Service stopped: {e}")));
                        }
                        let _ =
                            event_tx.try_send(Event::Exited(result.err().map(|e| e.to_string())));
                    }
                    Err(e) => {
                        let _ = tx.try_send(Event::Exited(Some(format!(
                            "Cannot start network worker: {e}"
                        ))));
                    }
                }
            })?;
        Ok(Self {
            commands,
            events,
            fingerprint,
            directory: worker_directory,
            repaint,
            _state_lock: Some(state_lock),
            _ui_lock: None,
            stop,
            quit,
            thread: Some(thread),
            remote: false,
        })
    }
    pub fn connect(directory: PathBuf) -> Result<Self> {
        let ui_lock = crate::identity::lock_named(&directory, "gui.lock", "Ravel GUI")?;
        let fingerprint = crate::identity::fingerprint_from_disk(&directory)?;
        let endpoint_path = directory.join("daemon.json");
        let endpoint: Endpoint =
            serde_json::from_slice(&crate::identity::read_private(&endpoint_path)?)?;
        let (commands, command_rx) = mpsc::channel(32);
        let (event_tx, events) = mpsc::channel(128);
        let repaint: RepaintSlot = Arc::new(Mutex::new(None));
        let repaint_thread = repaint.clone();
        let endpoint_thread = endpoint.clone();
        let quit = watch::channel(false).0;
        let quit_thread = quit.subscribe();
        let thread = std::thread::Builder::new()
            .name("ravel-ui-client".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let result = runtime.map_err(anyhow::Error::from).and_then(|runtime| {
                    runtime.block_on(remote_events(
                        endpoint_thread,
                        command_rx,
                        event_tx.clone(),
                        repaint_thread,
                        quit_thread,
                    ))
                });
                if let Err(error) = result {
                    let _ = event_tx.try_send(Event::Exited(Some(format!(
                        "Daemon connection ended: {error:#}"
                    ))));
                }
            })?;
        let (stop, _) = watch::channel(0);
        Ok(Self {
            commands,
            events,
            fingerprint,
            directory,
            repaint,
            _state_lock: None,
            _ui_lock: Some(ui_lock),
            stop,
            quit,
            thread: Some(thread),
            remote: true,
        })
    }
    pub fn set_repaint(&self, callback: impl Fn() + Send + Sync + 'static) {
        *self.repaint.lock().unwrap() = Some(Box::new(callback));
    }
    pub fn stop(&self) {
        if self.remote {
            let _ = self.commands.try_send(Command::StopSharing);
            return;
        }
        self.stop
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }
    pub fn command(&self, command: Command) -> Result<()> {
        self.commands
            .try_send(command)
            .map_err(|_| anyhow!("Application busy; try again"))
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if self.remote {
            let _ = self.quit.send(true);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            return;
        }
        self.stop();
        let _ = self.quit.send(true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn remote_events(
    endpoint: Endpoint,
    mut commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<Event>,
    repaint: RepaintSlot,
    mut quit: watch::Receiver<bool>,
) -> Result<()> {
    let stream = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, endpoint.port)).await?;
    let (read, mut write) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    let auth = Zeroizing::new(serde_json::to_vec(endpoint.token.as_str())?);
    write.write_all(&auth).await?;
    write.write_all(b"\n").await?;
    let (reply_tx, mut replies) = mpsc::channel::<WireCommand>(16);
    let mut line = Zeroizing::new(String::new());
    let mut seen_confirmations = BTreeSet::new();
    loop {
        tokio::select! {
            biased;
            command = commands.recv() => {
                let Some(command) = command else { break; };
                if let Some(command) = WireCommand::from_command(command) {
                    write_wire(&mut write, &command).await?;
                }
            }
            reply = replies.recv() => {
                if let Some(reply) = reply { write_wire(&mut write, &reply).await?; }
            }
            _ = quit.changed() => break,
            result = reader.read_line(&mut line) => {
                if result? == 0 { break; }
                let message: WireEvent = serde_json::from_str(line.trim_end())?;
                line.clear();
                if let WireEvent::Confirm { id, .. } = &message
                    && !seen_confirmations.insert(*id)
                {
                    continue;
                }
                let event = match message {
                    WireEvent::Show => Event::Show,
                    WireEvent::Name(v) => Event::Name(v),
                    WireEvent::HandoffSettings(v) => Event::HandoffSettings(v),
                    WireEvent::Preferences { hide_tray, autostart_prompted } => Event::Preferences { hide_tray, autostart_prompted },
                    WireEvent::Status(v) => Event::Status(v),
                    WireEvent::Backend(v) => Event::Backend(v),
                    WireEvent::Monitors(v) => Event::Monitors(v),
                    WireEvent::SelectedMonitor(v) => Event::SelectedMonitor(v),
                    WireEvent::Peers(v) => Event::Peers(v),
                    WireEvent::Trusted(v) => Event::Trusted(v),
                    WireEvent::Connections(v) => Event::Connections(v),
                    WireEvent::Connecting(v) => Event::Connecting(v),
                    WireEvent::Pin { value, remaining_ms } => Event::Pin { value, deadline: Instant::now() + Duration::from_millis(remaining_ms) },
                    WireEvent::PinClosed => Event::PinClosed,
                    WireEvent::Confirm { id, fingerprint, name, remaining_ms } => {
                        let (reply, answer) = oneshot::channel();
                        let sender = reply_tx.clone();
                        tokio::spawn(async move {
                            if let Ok(answer) = answer.await {
                                let _ = sender.send(WireCommand::ConfirmResponse { id, answer }).await;
                            }
                        });
                        Event::Confirm { fingerprint, name, deadline: Instant::now() + Duration::from_millis(remaining_ms), reply }
                    }
                    WireEvent::Listening(v) => Event::Listening(v),
                    WireEvent::Enabled(v) => Event::Enabled(v),
                    WireEvent::Feedback(v) => Event::Feedback(v),
                    WireEvent::Exited(v) => Event::Exited(v),
                };
                events.send(event).await.map_err(|_| anyhow!("GUI event receiver closed"))?;
                if let Some(callback) = repaint.lock().unwrap().as_ref() { callback(); }
            }
        }
    }
    Ok(())
}

async fn write_wire<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    message: &impl Serialize,
) -> Result<()> {
    let bytes = Zeroizing::new(serde_json::to_vec(message)?);
    writer.write_all(&bytes).await?;
    writer.write_all(b"\n").await?;
    Ok(())
}

struct ServerRequest(WireCommand);

pub async fn serve(worker: Worker, directory: PathBuf) -> Result<()> {
    let (states, _) = std::sync::mpsc::channel();
    let (_actions, actions_rx) = mpsc::channel(1);
    serve_with_tray(worker, directory, states, actions_rx).await
}

pub(crate) async fn serve_with_tray(
    mut worker: Worker,
    directory: PathBuf,
    tray: std::sync::mpsc::Sender<crate::tray::State>,
    mut tray_actions: mpsc::Receiver<crate::tray::Action>,
) -> Result<()> {
    let mut tray_state = crate::tray::State::default();
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = Endpoint {
        port: listener.local_addr()?.port(),
        token: Zeroizing::new(hex::encode(rand::random::<[u8; 32]>())),
    };
    let endpoint_path = directory.join("daemon.json");
    let endpoint_bytes = Zeroizing::new(serde_json::to_vec(&endpoint)?);
    crate::identity::atomic_private(&endpoint_path, &endpoint_bytes, true)?;
    let (events_tx, _) = broadcast::channel::<WireEvent>(256);
    let (requests_tx, mut requests_rx) = mpsc::channel::<ServerRequest>(32);
    let client_limit = Arc::new(Semaphore::new(8));
    let snapshots = Arc::new(Mutex::new(BTreeMap::<String, WireEvent>::new()));
    let pending = Arc::new(Mutex::new(BTreeMap::<u64, oneshot::Sender<bool>>::new()));
    let mut next_confirmation = 1u64;
    let mut cleanup = tokio::time::interval(Duration::from_secs(1));
    let mut result = Ok(());
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let Ok(permit) = client_limit.clone().try_acquire_owned() else { continue; };
                        let token = endpoint.token.clone();
                        let requests = requests_tx.clone();
                        let events = events_tx.subscribe();
                        let snapshots = snapshots.clone();
                        tokio::spawn(async move { let _permit = permit; let _ = serve_client(stream, token, requests, events, snapshots).await; });
                    }
                    Err(error) => { result = Err(error.into()); break; }
                }
            }
            event = worker.events.recv() => {
                let Some(event) = event else { break; };
                match &event {
                    Event::Connections(peers) => tray_state.connections = peers.len(),
                    Event::Enabled(enabled) => tray_state.enabled = *enabled,
                    Event::Preferences { hide_tray, .. } => tray_state.hidden = *hide_tray,
                    _ => {}
                }
                let _ = tray.send(tray_state);
                let exited = matches!(&event, Event::Exited(_));
                if let Some(wire) = wire_event(event, &mut next_confirmation, &pending) {
                    if let Some(key) = wire.cache_key() {
                        snapshots.lock().unwrap().insert(key, wire.clone());
                    } else if let WireEvent::Confirm { id, .. } = &wire {
                        snapshots.lock().unwrap().insert(format!("confirm-{id}"), wire.clone());
                    }
                    let _ = events_tx.send(wire);
                }
                if exited { break; }
            }
            request = requests_rx.recv() => {
                let Some(ServerRequest(command)) = request else { continue; };
                match command {
                    WireCommand::Show => { let _ = events_tx.send(WireEvent::Show); }
                    WireCommand::ConfirmResponse { id, answer } => {
                        if let Some(reply) = pending.lock().unwrap().remove(&id) { let _ = reply.send(answer); }
                        snapshots.lock().unwrap().remove(&format!("confirm-{id}"));
                    }
                    WireCommand::StopSharing => worker.stop(),
                    command => if let Some(command) = worker_command(command)
                        && let Err(error) = worker.command(command) {
                            let wire = WireEvent::Status(error.to_string());
                            snapshots.lock().unwrap().insert("status".into(), wire.clone());
                            let _ = events_tx.send(wire);
                    }
                }
            }
            Some(action) = tray_actions.recv() => {
                use crate::tray::Action;
                match action {
                    Action::Open => {
                        if let Err(error) = open_gui(&directory) {
                            eprintln!("[ravel] Cannot open GUI: {error}");
                        }
                    }
                    Action::ToggleSharing if tray_state.enabled => worker.stop(),
                    Action::ToggleSharing => { let _ = worker.command(Command::Enable); }
                    Action::Hide => { let _ = worker.command(Command::SetHideTray(true)); }
                    Action::Quit => break,
                }
            }
            _ = cleanup.tick() => {
                let mut pending = pending.lock().unwrap();
                let expired: Vec<_> = pending.iter().filter_map(|(id, reply)| reply.is_closed().then_some(*id)).collect();
                for id in expired {
                    pending.remove(&id);
                    snapshots.lock().unwrap().remove(&format!("confirm-{id}"));
                }
            }
        }
    }
    let _ = std::fs::remove_file(endpoint_path);
    drop(worker);
    result
}

fn open_gui(directory: &std::path::Path) -> Result<()> {
    // --gui acquires the existing GUI lock and uses authenticated daemon IPC.
    // A second GUI invocation restores the existing window through request_show.
    std::process::Command::new(std::env::current_exe()?)
        .arg("--gui")
        .arg("--state-dir")
        .arg(directory)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}

fn wire_event(
    event: Event,
    next_confirmation: &mut u64,
    pending: &Mutex<BTreeMap<u64, oneshot::Sender<bool>>>,
) -> Option<WireEvent> {
    Some(match event {
        Event::Show => WireEvent::Show,
        Event::Name(v) => WireEvent::Name(v),
        Event::HandoffSettings(v) => WireEvent::HandoffSettings(v),
        Event::Preferences {
            hide_tray,
            autostart_prompted,
        } => WireEvent::Preferences {
            hide_tray,
            autostart_prompted,
        },
        Event::Status(v) => WireEvent::Status(v),
        Event::Backend(v) => WireEvent::Backend(v),
        Event::Monitors(v) => WireEvent::Monitors(v),
        Event::SelectedMonitor(v) => WireEvent::SelectedMonitor(v),
        Event::Peers(v) => WireEvent::Peers(v),
        Event::Trusted(v) => WireEvent::Trusted(v),
        Event::Connections(v) => WireEvent::Connections(v),
        Event::Connecting(v) => WireEvent::Connecting(v),
        Event::Pin { value, deadline } => WireEvent::Pin {
            value,
            remaining_ms: deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(u64::MAX as u128) as u64,
        },
        Event::PinClosed => WireEvent::PinClosed,
        Event::Confirm {
            fingerprint,
            name,
            deadline,
            reply,
        } => {
            let id = *next_confirmation;
            *next_confirmation = next_confirmation.wrapping_add(1).max(1);
            pending.lock().unwrap().insert(id, reply);
            WireEvent::Confirm {
                id,
                fingerprint,
                name,
                remaining_ms: deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(u64::MAX as u128) as u64,
            }
        }
        Event::Listening(v) => WireEvent::Listening(v),
        Event::Enabled(v) => WireEvent::Enabled(v),
        Event::Feedback(v) => WireEvent::Feedback(v),
        Event::Exited(v) => WireEvent::Exited(v),
    })
}

async fn serve_client(
    stream: TcpStream,
    token: Zeroizing<String>,
    requests: mpsc::Sender<ServerRequest>,
    mut events: broadcast::Receiver<WireEvent>,
    snapshots: Arc<Mutex<BTreeMap<String, WireEvent>>>,
) -> Result<()> {
    let (read, mut write) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    let mut line = Zeroizing::new(String::new());
    ensure!(
        tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line)).await?? > 0,
        "Missing daemon authentication"
    );
    let supplied = Zeroizing::new(serde_json::from_str::<String>(line.trim_end())?);
    ensure!(
        supplied.as_str() == token.as_str(),
        "Invalid daemon authentication"
    );
    let initial_events: Vec<_> = snapshots.lock().unwrap().values().cloned().collect();
    for event in &initial_events {
        write_wire(&mut write, event).await?;
    }
    line.clear();
    loop {
        tokio::select! {
            read = reader.read_line(&mut line) => {
                if read? == 0 { break; }
                let command: WireCommand = serde_json::from_str(line.trim_end())?;
                line.clear();
                if requests.send(ServerRequest(command)).await.is_err() { break; }
            }
            event = events.recv() => match event {
                Ok(event) => write_wire(&mut write, &event).await?,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let latest: Vec<_> = snapshots.lock().unwrap().values().cloned().collect();
                    for event in latest { write_wire(&mut write, &event).await?; }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }
    Ok(())
}

fn worker_command(command: WireCommand) -> Option<Command> {
    Some(match command {
        WireCommand::OfferPin => Command::OfferPin,
        WireCommand::CancelPin => Command::CancelPin,
        WireCommand::Enable => Command::Enable,
        WireCommand::Probe => Command::Probe,
        WireCommand::Monitor(id) => Command::Monitor(id),
        WireCommand::Pair {
            address,
            pin,
            expected,
        } => Command::Pair {
            address,
            pin,
            expected,
        },
        WireCommand::Connect { address, expected } => Command::Connect { address, expected },
        WireCommand::Disconnect(fp) => Command::Disconnect(fp),
        WireCommand::Revoke(fp) => Command::Revoke(fp),
        WireCommand::Layout {
            fingerprint,
            layout,
        } => Command::Layout {
            fingerprint,
            layout,
        },
        WireCommand::SetClipboardSync {
            fingerprint,
            enabled,
        } => Command::SetClipboardSync {
            fingerprint,
            enabled,
        },
        WireCommand::SetName(name) => Command::SetName(name),
        WireCommand::SetHideTray(hide) => Command::SetHideTray(hide),
        WireCommand::SetHandoffSettings(settings) => Command::SetHandoffSettings(settings),
        WireCommand::MarkAutostartPrompted => Command::MarkAutostartPrompted,
        WireCommand::TakeControl => Command::TakeControl,
        WireCommand::Show | WireCommand::StopSharing | WireCommand::ConfirmResponse { .. } => {
            return None;
        }
    })
}
struct Context {
    identity: Arc<Identity>,
    store: Rc<RefCell<Store>>,
    allowed_peer: Option<String>,
    offer: RefCell<Option<Offer>>,
    events: mpsc::Sender<Event>,
    repaint: RepaintSlot,
    name: RefCell<String>,
    stop: watch::Sender<u64>,
    take_control: watch::Sender<u64>,
    enabled: Cell<bool>,
    hub: mpsc::Sender<HubCommand>,
    connected: RefCell<BTreeSet<String>>,
    handshakes: Arc<Semaphore>,
}
impl Context {
    fn send_event(&self, event: Event) {
        if std::env::var("RAVEL_DEBUG").as_deref() == Ok("1") {
            match &event {
                Event::Status(message) | Event::Backend(message) => eprintln!("[ravel] {message}"),
                Event::Connections(peers) => {
                    eprintln!("[ravel] connected peers: {}", peers.len());
                    for peer in peers {
                        eprintln!("[ravel] peer {}: {:?}", peer.name, peer.controller);
                    }
                }
                Event::Feedback(Feedback::Handoff { progress, incoming }) => {
                    eprintln!(
                        "[ravel] handoff: {:.0}% incoming={incoming}",
                        progress * 100.
                    );
                }
                _ => {}
            }
        }
        let _ = self.events.try_send(event);
        if let Some(cb) = self.repaint.lock().unwrap().as_ref() {
            cb();
        }
    }
    fn status(&self, message: impl Into<String>) {
        self.send_event(Event::Status(message.into()));
    }
    fn trusted_update(&self) {
        self.send_event(Event::Trusted(self.store.borrow().peers()));
    }
    fn disable(&self) {
        self.enabled.set(false);
        self.offer.borrow_mut().take();
        self.send_event(Event::Enabled(false));
        self.send_event(Event::PinClosed);
    }
}
#[derive(Clone)]
struct Target {
    address: String,
    expected: Option<String>,
    learned: Rc<RefCell<Option<String>>>,
}
impl Target {
    fn new(address: String, expected: Option<String>) -> Self {
        Self {
            address,
            expected,
            learned: Rc::new(RefCell::new(None)),
        }
    }
    fn expected(&self) -> Option<String> {
        self.expected
            .clone()
            .or_else(|| self.learned.borrow().clone())
    }
}

fn emit_connecting(ctx: &Context, desired: &BTreeMap<String, Target>) {
    let list: Vec<String> = desired
        .iter()
        .map(|(k, t)| t.expected().unwrap_or_else(|| k.clone()))
        .collect();
    ctx.send_event(Event::Connecting(list));
}

#[allow(clippy::too_many_arguments)]
async fn work(
    directory: PathBuf,
    name: String,
    port: u16,
    identity: Arc<Identity>,
    store: Store,
    mut commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<Event>,
    repaint: RepaintSlot,
    stop: watch::Sender<u64>,
    mut quit: watch::Receiver<bool>,
    auto_connect: Option<String>,
) -> Result<()> {
    let has_trusted = !store.peers().is_empty();
    let initial_enabled = auto_connect.is_some() || has_trusted;
    let initial_hide_tray = store.hide_tray();
    let initial_autostart_prompted = store.autostart_prompted();
    let (hub_tx, hub_rx) = mpsc::channel(64);
    let ctx = Rc::new(Context {
        identity,
        store: Rc::new(RefCell::new(store)),
        allowed_peer: auto_connect.clone(),
        offer: RefCell::new(None),
        events,
        repaint,
        name: RefCell::new(name),
        stop,
        take_control: watch::channel(0).0,
        enabled: Cell::new(initial_enabled),
        hub: hub_tx,
        connected: RefCell::new(BTreeSet::new()),
        handshakes: Arc::new(Semaphore::new(8)),
    });
    let listener = TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).await?;
    let port = listener.local_addr()?.port();
    let server = tls::server(&ctx.identity)?;
    ctx.trusted_update();
    ctx.send_event(Event::HandoffSettings(
        ctx.store.borrow().handoff_settings(),
    ));
    ctx.send_event(Event::Preferences {
        hide_tray: initial_hide_tray,
        autostart_prompted: initial_autostart_prompted,
    });
    ctx.send_event(Event::SelectedMonitor(
        ctx.store.borrow().monitor().map(str::to_owned),
    ));
    ctx.send_event(Event::Listening(port));
    if initial_enabled {
        ctx.send_event(Event::Enabled(true));
        ctx.status("Ready for paired devices on the LAN");
    } else {
        ctx.status("Sharing stopped. Pair devices, then allow sharing on the receiving device.");
    }
    let (discovery_tx, mut discovery_rx) = mpsc::channel(8);
    let mut discovery_task = None;
    match Discovery::new(&ctx.name.borrow(), &ctx.identity.fingerprint, port) {
        Ok(discovery) => {
            let events = ctx.events.clone();
            let fp = ctx.identity.fingerprint.clone();
            let updates = discovery_tx.clone();
            discovery_task = Some(tokio::task::spawn_local(async move {
                if let Err(e) = discovery.run(fp, updates).await {
                    let _ = events.try_send(Event::Status(format!(
                        "Discovery unavailable; manual address still works: {e}"
                    )));
                }
            }));
        }
        Err(e) => ctx.status(format!(
            "Discovery unavailable; manual address still works: {e}"
        )),
    }
    let mut tasks = JoinSet::new();
    let (status_tx, mut status_rx) = mpsc::channel(32);
    let (feedback_tx, mut feedback_rx) = mpsc::channel(64);
    let (conns_tx, mut conns_rx) = mpsc::channel::<Vec<PeerConnection>>(32);
    let (monitors_tx, mut monitors_rx) = mpsc::channel::<(Vec<Monitor>, String)>(16);
    let (trusted_tx, mut trusted_rx) = mpsc::channel(16);
    let ctx_forward = ctx.clone();
    tasks.spawn_local(async move {
        loop {
            tokio::select! {
                Some(status) = status_rx.recv() => {
                    ctx_forward.send_event(Event::Status(status));
                }
                Some(feedback) = feedback_rx.recv() => {
                    ctx_forward.send_event(Event::Feedback(feedback));
                }
                Some(conns) = conns_rx.recv() => {
                    *ctx_forward.connected.borrow_mut() = conns.iter().map(|c| c.fingerprint.clone()).collect();
                    ctx_forward.send_event(Event::Connections(conns));
                }
                Some((monitors, backend)) = monitors_rx.recv() => {
                    if !monitors.is_empty() {
                        match refresh_selected_monitor(&mut ctx_forward.store.borrow_mut(), &monitors) {
                            Ok(Some(fallback)) => ctx_forward.send_event(Event::SelectedMonitor(Some(fallback))),
                            Ok(None) => {}
                            Err(error) => ctx_forward.status(format!("Could not save active monitor: {error}")),
                        }
                        ctx_forward.send_event(Event::Monitors(monitors));
                    }
                    ctx_forward.send_event(Event::Backend(backend));
                }
                Some(()) = trusted_rx.recv() => {
                    ctx_forward.trusted_update();
                }
                else => break,
            }
        }
    });
    let hub_signals = HubSignals {
        stop: ctx.stop.subscribe(),
        stop_request: ctx.stop.clone(),
        take_control: ctx.take_control.subscribe(),
        store: ctx.store.clone(),
        status: status_tx,
        feedback: feedback_tx,
        connections: conns_tx,
        monitors: monitors_tx,
        trusted_changed: trusted_tx,
    };
    let ctx_hub = ctx.clone();
    tasks.spawn_local(async move {
        if let Err(e) = session::run_hub(hub_rx, hub_signals).await {
            ctx_hub.status(format!("Control hub stopped: {e}"));
        }
    });

    let mut peers: Vec<Peer> = vec![];
    // The lower fingerprint initiates so two auto-connect peers cannot race for duplicate sockets.
    let mut desired: BTreeMap<String, Target> = BTreeMap::new();
    if let Some(fp) = auto_connect {
        if ctx.identity.fingerprint.as_str() < fp.as_str() {
            desired.insert(fp.clone(), Target::new(String::new(), Some(fp)));
        }
    } else {
        for fp in ctx.store.borrow().peers().into_keys() {
            if ctx.identity.fingerprint.as_str() < fp.as_str() {
                desired.insert(fp.clone(), Target::new(String::new(), Some(fp)));
            }
        }
    }
    emit_connecting(&ctx, &desired);
    let pairing_outbound = Rc::new(Cell::new(false));
    let dialing: Rc<RefCell<BTreeSet<String>>> = Rc::new(RefCell::new(BTreeSet::new()));
    let mut stopped = ctx.stop.subscribe();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut reconnect = tokio::time::interval(Duration::from_secs(3));
    loop {
        tokio::select! {
            biased;
            _=quit.changed()=>break,
            _=stopped.changed()=>{
                desired.clear();
                emit_connecting(&ctx, &desired);
                ctx.disable();
                ctx.status("Sharing stopped — all control connections released");
            },
            Some(result)=tasks.join_next()=>{if let Err(e)=result{ctx.status(format!("Connection task failed: {e}"));}},
            Some(command)=commands.recv()=>{
                let result:Result<()>=match command {
                    Command::StopSharing=>{ctx.stop.send_modify(|epoch|*epoch=epoch.wrapping_add(1));Ok(())},
                    Command::OfferPin=>{let offer=Offer::new(Instant::now());ctx.send_event(Event::Pin{value:Zeroizing::new(offer.display_pin()),deadline:offer.deadline});*ctx.offer.borrow_mut()=Some(offer);Ok(())},
                    Command::CancelPin=>{ctx.offer.borrow_mut().take();ctx.send_event(Event::PinClosed);Ok(())},
                    Command::Enable=>{
                        ctx.enabled.set(true);
                        ctx.send_event(Event::Enabled(true));
                        if desired.is_empty() {
                            for fp in ctx.store.borrow().peers().into_keys() {
                                if ctx.identity.fingerprint.as_str() < fp.as_str() {
                                    desired.insert(fp.clone(), Target::new(String::new(), Some(fp)));
                                }
                            }
                            emit_connecting(&ctx, &desired);
                        }
                        reconnect.reset_immediately();
                        ctx.status("Sharing allowed for trusted devices");
                        Ok(())
                    },
                    Command::Probe=>{let _=ctx.hub.try_send(HubCommand::Probe);Ok(())},
                    Command::Monitor(id)=>{let result=ctx.store.borrow_mut().set_monitor(id.clone());if result.is_ok(){ctx.send_event(Event::SelectedMonitor(Some(id)));ctx.status("Handoff monitor saved for the next connection");}result},
                    Command::Pair{address,pin,expected}=>{let context=ctx.clone();let flag=pairing_outbound.clone();if flag.replace(true){Err(anyhow!("A pairing attempt is already in progress"))}else{tasks.spawn_local(async move{let result=outgoing(context.clone(),Target::new(address,expected),Some(pin)).await;flag.set(false);if let Err(e)=result{context.status(format!("Pairing failed: {e}"));}});Ok(())}},
                    Command::Connect{address,expected}=>{
                        ctx.enabled.set(true);
                        ctx.send_event(Event::Enabled(true));
                        let key = expected.clone().unwrap_or_else(|| address.clone());
                        desired.insert(key, Target::new(address, expected));
                        emit_connecting(&ctx, &desired);
                        reconnect.reset_immediately();
                        Ok(())
                    },
                    Command::Disconnect(fp)=>{
                        desired.remove(&fp);
                        desired.retain(|_, t| t.expected().as_deref() != Some(fp.as_str()));
                        emit_connecting(&ctx, &desired);
                        let _ = ctx.hub.try_send(HubCommand::Disconnect(fp));
                        Ok(())
                    },
                    Command::Revoke(fp)=>{
                        desired.remove(&fp);
                        desired.retain(|_, t| t.expected().as_deref() != Some(fp.as_str()));
                        emit_connecting(&ctx, &desired);
                        let _ = ctx.hub.try_send(HubCommand::Disconnect(fp.clone()));
                        let result=ctx.store.borrow_mut().revoke(&fp);
                        ctx.trusted_update();
                        result
                    },
                    Command::Layout{fingerprint,layout}=>{
                        let result=ctx.store.borrow_mut().set_layout(&fingerprint,layout);
                        if result.is_ok() {
                            ctx.trusted_update();
                            let _ = ctx.hub.try_send(HubCommand::UpdateLayout { fingerprint, layout });
                        }
                        result
                    },
                    Command::SetClipboardSync { fingerprint, enabled } => {
                        let result = ctx.store.borrow_mut().set_clipboard_sync(&fingerprint, enabled);
                        if result.is_ok() {
                            ctx.trusted_update();
                            let _ = ctx.hub.try_send(HubCommand::RefreshClipboard);
                        }
                        result
                    },
                    Command::SetName(name)=>{
                        let result=ctx.store.borrow_mut().set_name(name.clone());
                        if result.is_ok(){
                            *ctx.name.borrow_mut()=name.clone();
                            ctx.send_event(Event::Name(name.clone()));
                            if let Some(task)=discovery_task.take(){task.abort();let _=task.await;}
                            match Discovery::new(&name,&ctx.identity.fingerprint,port){
                                Ok(discovery)=>{
                                    let events=ctx.events.clone();let fp=ctx.identity.fingerprint.clone();let updates=discovery_tx.clone();
                                    discovery_task=Some(tokio::task::spawn_local(async move{
                                        if let Err(e)=discovery.run(fp,updates).await{let _=events.try_send(Event::Status(format!("Discovery unavailable; manual address still works: {e}")));}
                                    }));
                                },
                                Err(e)=>ctx.status(format!("Name saved, but discovery is unavailable: {e}")),
                            }
                        }
                        result
                    },
                    Command::SetHandoffSettings(settings)=>{
                        let result = ctx.store.borrow_mut().set_handoff_settings(settings);
                        if result.is_ok() {
                            ctx.send_event(Event::HandoffSettings(settings));
                            ctx.status("Handoff settings saved; apply to the next edge push");
                        }
                        result
                    },
                    Command::SetHideTray(hide)=>{
                        let result = ctx.store.borrow_mut().set_hide_tray(hide);
                        if result.is_ok() {
                            let autostart_prompted = ctx.store.borrow().autostart_prompted();
                            ctx.send_event(Event::Preferences { hide_tray: hide, autostart_prompted });
                        }
                        result
                    },
                    Command::MarkAutostartPrompted=>{
                        let result = ctx.store.borrow_mut().set_autostart_prompted(true);
                        if result.is_ok() {
                            let hide_tray = ctx.store.borrow().hide_tray();
                            ctx.send_event(Event::Preferences { hide_tray, autostart_prompted: true });
                        }
                        result
                    },
                    Command::TakeControl=>{ctx.take_control.send_modify(|epoch|*epoch=epoch.wrapping_add(1));Ok(())},
                };if let Err(e)=result{ctx.status(e.to_string());}
            },
            Some(found)=discovery_rx.recv()=>{peers=found;ctx.send_event(Event::Peers(peers.clone()));},
            accepted=listener.accept()=>{
                let (stream,address)=accepted?;
                // Reject public-interface sockets even if the source address is private.
                if !discovery::lan_ip(address.ip()) || !discovery::lan_ip(stream.local_addr()?.ip()){continue;}
                let Ok(permit)=ctx.handshakes.clone().try_acquire_owned() else{continue;};
                let context=ctx.clone();let server=server.clone();
                tasks.spawn_local(async move{let _permit=permit;let result=incoming(context.clone(),stream,server).await;if let Err(e)=result{context.status(format!("Incoming connection ended: {e}"));}});
            },
            _=tick.tick()=>{
                if directory.join("show.request").try_exists()? {
                    std::fs::remove_file(directory.join("show.request"))?;
                    ctx.send_event(Event::Show);
                }
                if directory.join("shutdown.request").try_exists()? {
                    std::fs::remove_file(directory.join("shutdown.request"))?;
                    break;
                }
                if directory.join("stop.request").try_exists()?{let _=std::fs::remove_file(directory.join("stop.request"));ctx.stop.send_modify(|e|*e=e.wrapping_add(1));}
                if ctx.offer.borrow().as_ref().is_some_and(|o|Instant::now()>=o.deadline){ctx.offer.borrow_mut().take();ctx.send_event(Event::PinClosed);}
            },
            _=reconnect.tick()=>{
                if !ctx.enabled.get() {
                    continue;
                }
                let keys: Vec<String> = desired.keys().cloned().collect();
                let mut changed = false;
                for key in keys {
                    let Some(mut target) = desired.get(&key).cloned() else {
                        continue;
                    };
                    target.expected = target.expected();
                    if let Some(fp) = &target.expected {
                        if !ctx.store.borrow().trusted(fp) {
                            desired.remove(&key);
                            changed = true;
                            continue;
                        }
                        if ctx.connected.borrow().contains(fp) || dialing.borrow().contains(fp) {
                            continue;
                        }
                        if let Some(peer) = peers.iter().find(|p| &p.fingerprint == fp)
                            && let Some(address) = peer.addresses.first()
                        {
                            target.address = address.to_string();
                            if let Some(entry) = desired.get_mut(&key) {
                                entry.address = target.address.clone();
                            }
                        }
                    } else if dialing.borrow().contains(&key) {
                        continue;
                    }
                    if target.address.is_empty() {
                        continue;
                    }
                    let dial_key = target.expected.clone().unwrap_or_else(|| key.clone());
                    dialing.borrow_mut().insert(dial_key.clone());
                    let context = ctx.clone();
                    let active_dialing = dialing.clone();
                    tasks.spawn_local(async move {
                        let result = outgoing(context.clone(), target, None).await;
                        active_dialing.borrow_mut().remove(&dial_key);
                        if let Err(e) = result {
                            context.status(format!("Disconnected; retrying while sharing is allowed: {e}"));
                        }
                    });
                }
                if changed {
                    emit_connecting(&ctx, &desired);
                }
            }
        }
    }
    ctx.disable();
    ctx.stop.send_modify(|e| *e = e.wrapping_add(1));
    let _ = ctx.hub.try_send(HubCommand::Shutdown);
    if let Some(task) = discovery_task {
        task.abort();
    }
    // Sessions handle stop themselves so releases execute before tasks are dropped.
    let _ = tokio::time::timeout(Duration::from_secs(6), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    Ok(())
}

fn refresh_selected_monitor(store: &mut Store, monitors: &[Monitor]) -> Result<Option<String>> {
    let Some(selected) = store.monitor() else {
        return Ok(None);
    };
    if monitors.iter().any(|monitor| monitor.id == selected) {
        return Ok(None);
    }
    let Some(fallback) = monitors.first() else {
        return Ok(None);
    };
    store.set_monitor(fallback.id.clone())?;
    Ok(Some(fallback.id.clone()))
}

async fn connect(address: &str) -> Result<TcpStream> {
    let addresses = discovery::resolve(address).await?;
    for address in addresses.into_iter().take(8) {
        if let Ok(Ok(stream)) =
            tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(address)).await
        {
            stream.set_nodelay(true)?;
            return Ok(stream);
        }
    }
    bail!("Cannot reach LAN peer")
}
async fn outgoing(ctx: Rc<Context>, target: Target, pin: Option<Zeroizing<String>>) -> Result<()> {
    let mut stop = ctx.stop.subscribe();
    let pairing = pin.is_some();
    let auth = async {
        let stream = connect(&target.address).await?;
        let config = tls::client(&ctx.identity, target.expected())?;
        let stream = TlsConnector::from(config)
            .connect(
                rustls::pki_types::ServerName::try_from("ravel.local")?,
                stream,
            )
            .await?;
        authorize(ctx.clone(), TlsStream::Client(stream), true, pin).await
    };
    let result = tokio::select! {_=stop.changed()=>return Ok(()),r=tokio::time::timeout(Duration::from_secs(if pairing{310}else{15}),auth)=>r??};
    if let Some((stream, fp)) = result {
        *target.learned.borrow_mut() = Some(fp.clone());
        control(&ctx, stream, fp, true)?;
    }
    Ok(())
}
async fn incoming(
    ctx: Rc<Context>,
    stream: TcpStream,
    config: Arc<rustls::ServerConfig>,
) -> Result<()> {
    stream.set_nodelay(true)?;
    let mut stop = ctx.stop.subscribe();
    let auth = async {
        let stream = tokio::time::timeout(
            Duration::from_secs(5),
            TlsAcceptor::from(config).accept(stream),
        )
        .await??;
        authorize(ctx.clone(), TlsStream::Server(stream), false, None).await
    };
    let result = tokio::select! {_=stop.changed()=>return Ok(()),r=tokio::time::timeout(Duration::from_secs(310),auth)=>r??};
    if let Some((stream, fp)) = result {
        control(&ctx, stream, fp, false)?;
    }
    Ok(())
}
async fn authorize(
    ctx: Rc<Context>,
    mut stream: TlsStream<TcpStream>,
    initiator: bool,
    pin: Option<Zeroizing<String>>,
) -> Result<Option<(TlsStream<TcpStream>, String)>> {
    let (_, connection) = stream.get_ref();
    ensure!(
        connection.alpn_protocol() == Some(b"ravel/1"),
        "Protocol negotiation failed"
    );
    let certificate = &connection
        .peer_certificates()
        .ok_or_else(|| anyhow!("Peer certificate required"))?[0];
    let fp = crate::identity::fingerprint(certificate);
    ensure!(
        fp != ctx.identity.fingerprint,
        "Cannot connect to this device itself"
    );
    let exporter = match &stream {
        TlsStream::Client(s) => {
            s.get_ref()
                .1
                .export_keying_material([0u8; 32], b"EXPORTER-Ravel-pair-v1", None)?
        }
        TlsStream::Server(s) => {
            s.get_ref()
                .1
                .export_keying_material([0u8; 32], b"EXPORTER-Ravel-pair-v1", None)?
        }
    };
    if initiator {
        let local_name = ctx.name.borrow().clone();
        protocol::write(
            &mut stream,
            &Message::Hello {
                version: VERSION,
                name: local_name,
                pairing: pin.is_some(),
            },
        )
        .await?;
    }
    let Message::Hello {
        version,
        name,
        pairing: requested_pairing,
    } = tokio::time::timeout(Duration::from_secs(5), protocol::read(&mut stream)).await??
    else {
        bail!("Expected protocol hello");
    };
    ensure!(version == VERSION, "Incompatible protocol version");
    validate_name(&name)?;
    let pairing = if initiator {
        ensure!(requested_pairing == pin.is_some(), "Pairing mode mismatch");
        pin.is_some()
    } else {
        requested_pairing
    };
    if !initiator {
        let local_name = ctx.name.borrow().clone();
        protocol::write(
            &mut stream,
            &Message::Hello {
                version: VERSION,
                name: local_name,
                pairing,
            },
        )
        .await?;
    }
    if !pairing {
        ensure!(ctx.enabled.get(), "Sharing stopped on this device");
        ensure!(
            ctx.allowed_peer
                .as_ref()
                .is_none_or(|allowed| allowed == &fp),
            "Peer is not selected for automatic sharing"
        );
        ensure!(
            ctx.store.borrow().trusted(&fp),
            "Unknown or revoked fingerprint; pair explicitly first"
        );
        if let Err(error) = ctx.store.borrow_mut().set_peer_name(&fp, name) {
            ctx.status(format!("Could not save the device's updated name: {error}"));
        } else {
            ctx.trusted_update();
        }
        return Ok(Some((stream, fp)));
    }
    let (client_fp, server_fp) = if initiator {
        (ctx.identity.fingerprint.as_str(), fp.as_str())
    } else {
        (fp.as_str(), ctx.identity.fingerprint.as_str())
    };
    let binding = Binding {
        client_fingerprint: client_fp,
        server_fingerprint: server_fp,
        exporter: &exporter,
    };
    let (deadline, offer_generation) = if let Some(pin) = pin {
        let Message::PairDeadline { remaining_secs } =
            tokio::time::timeout(Duration::from_secs(5), protocol::read(&mut stream)).await??
        else {
            bail!("Expected pairing deadline");
        };
        ensure!(
            (1..=300).contains(&remaining_secs),
            "Invalid pairing deadline"
        );
        let deadline = Instant::now() + Duration::from_secs(u64::from(remaining_secs));
        tokio::time::timeout(
            Duration::from_secs(15),
            pairing::exchange(&mut stream, &pin, binding, true),
        )
        .await??;
        (deadline, None)
    } else {
        let lease = ctx
            .offer
            .borrow_mut()
            .as_mut()
            .ok_or_else(|| anyhow!("No pairing offer is open"))?
            .admit(Instant::now())?;
        let attempt = async {
            let remaining_secs = lease
                .deadline
                .saturating_duration_since(Instant::now())
                .as_secs() as u16;
            ensure!(remaining_secs > 0, "Pairing PIN expired");
            protocol::write(&mut stream, &Message::PairDeadline { remaining_secs }).await?;
            pairing::exchange(&mut stream, &lease.pin, binding, false).await
        };
        let result = tokio::time::timeout(Duration::from_secs(15), attempt).await;
        let success = matches!(result, Ok(Ok(())));
        let finished = ctx
            .offer
            .borrow_mut()
            .as_mut()
            .ok_or_else(|| anyhow!("Pairing offer closed"))?
            .finish(lease.generation, success, Instant::now());
        finished?;
        result??;
        ctx.send_event(Event::PinClosed);
        (lease.deadline, Some(lease.generation))
    };
    let (reply, approval) = oneshot::channel();
    ctx.events
        .send(Event::Confirm {
            fingerprint: fp.clone(),
            name: name.clone(),
            deadline,
            reply,
        })
        .await
        .map_err(|_| anyhow!("GUI closed"))?;
    if let Some(cb) = ctx.repaint.lock().unwrap().as_ref() {
        cb();
    }
    let approved =
        tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), approval).await??;
    ensure!(
        approved && Instant::now() < deadline,
        "Fingerprint rejected or PIN authorization expired"
    );
    ensure!(
        offer_generation.is_none_or(|generation| ctx
            .offer
            .borrow()
            .as_ref()
            .is_some_and(|offer| offer.authorization_valid(generation, Instant::now()))),
        "Pairing offer was cancelled or replaced"
    );
    protocol::write(&mut stream, &Message::Approved).await?;
    ensure!(
        matches!(
            tokio::time::timeout_at(
                tokio::time::Instant::from_std(deadline),
                protocol::read(&mut stream)
            )
            .await??,
            Message::Approved
        ),
        "Peer did not approve fingerprint"
    );
    ensure!(Instant::now() < deadline, "PIN authorization expired");
    ensure!(
        offer_generation.is_none_or(|generation| ctx
            .offer
            .borrow()
            .as_ref()
            .is_some_and(|offer| offer.authorization_valid(generation, Instant::now()))),
        "Pairing offer was cancelled or replaced"
    );
    ctx.store.borrow_mut().trust(fp.clone(), name)?;
    ctx.trusted_update();
    ctx.status("Device paired. Allow sharing on both devices, then connect.");
    Ok(None)
}
fn control(ctx: &Context, stream: TlsStream<TcpStream>, fp: String, initiator: bool) -> Result<()> {
    ensure!(ctx.enabled.get(), "Sharing stopped");
    ctx.hub
        .try_send(HubCommand::Attach {
            stream: Box::new(stream),
            fingerprint: fp,
            initiator,
        })
        .map_err(|_| anyhow!("Control hub busy"))
}

pub fn is_running(directory: &std::path::Path) -> Result<bool> {
    let path = directory.join("instance.lock");
    if !path.try_exists()? {
        return Ok(false);
    }
    crate::identity::validate_private(&path)?;
    let lock = std::fs::File::open(path)?;
    match lock.try_lock() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(error) => Err(error.into()),
    }
}

pub fn request_stop(directory: &std::path::Path) -> Result<()> {
    request_control(directory, "stop.request")
}

pub fn request_shutdown(directory: &std::path::Path) -> Result<()> {
    request_control(directory, "shutdown.request")
}

pub fn request_show(directory: &std::path::Path) -> Result<()> {
    use std::io::{BufRead, Write};
    let endpoint_path = directory.join("daemon.json");
    if !endpoint_path.try_exists()? {
        return request_control(directory, "show.request");
    }
    let endpoint: Endpoint =
        serde_json::from_slice(&crate::identity::read_private(&endpoint_path)?)?;
    let mut stream = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, endpoint.port)),
        Duration::from_secs(2),
    )?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let token = Zeroizing::new(serde_json::to_vec(endpoint.token.as_str())?);
    stream.write_all(&token)?;
    stream.write_all(b"\n")?;
    stream.write_all(&serde_json::to_vec(&WireCommand::Show)?)?;
    stream.write_all(b"\n")?;
    let mut reader = std::io::BufReader::new(stream);
    let mut line = Zeroizing::new(String::new());
    loop {
        ensure!(
            reader.read_line(&mut line)? > 0,
            "Daemon closed before restoring GUI"
        );
        if matches!(
            serde_json::from_str::<WireEvent>(line.trim_end())?,
            WireEvent::Show
        ) {
            return Ok(());
        }
        zeroize::Zeroize::zeroize(&mut *line);
    }
}

#[cfg(test)]
mod daemon_ui_tests {
    use super::*;

    #[test]
    fn ipc_pairing_secrets_and_confirmation_replies_roundtrip() {
        let command = WireCommand::Pair {
            address: "192.168.1.5:4243".into(),
            pin: Zeroizing::new("12345678".into()),
            expected: None,
        };
        let encoded = Zeroizing::new(serde_json::to_vec(&command).unwrap());
        let decoded: WireCommand = serde_json::from_slice(&encoded).unwrap();
        assert!(matches!(decoded, WireCommand::Pair { pin, .. } if pin.as_str() == "12345678"));

        let (reply, approval) = oneshot::channel();
        let mut next_id = 1;
        let pending = Mutex::new(BTreeMap::new());
        let event = wire_event(
            Event::Confirm {
                fingerprint: "a".repeat(64),
                name: "Peer".into(),
                deadline: Instant::now() + Duration::from_secs(30),
                reply,
            },
            &mut next_id,
            &pending,
        )
        .unwrap();
        let confirmation: WireEvent =
            serde_json::from_slice(&serde_json::to_vec(&event).unwrap()).unwrap();
        let WireEvent::Confirm { id, .. } = confirmation else {
            panic!("confirmation event changed type");
        };
        let response = WireCommand::ConfirmResponse { id, answer: true };
        let WireCommand::ConfirmResponse {
            id,
            answer: approved,
        } = response
        else {
            panic!("confirmation response changed type");
        };
        pending
            .lock()
            .unwrap()
            .remove(&id)
            .unwrap()
            .send(approved)
            .unwrap();
        assert!(approval.blocking_recv().unwrap());
    }

    #[test]
    fn clipboard_ipc_contains_only_settings_and_rejects_content() {
        let command = WireCommand::from_command(Command::SetClipboardSync {
            fingerprint: "ab".repeat(32),
            enabled: true,
        })
        .unwrap();
        let encoded = serde_json::to_vec(&command).unwrap();
        assert!(matches!(
            worker_command(serde_json::from_slice(&encoded).unwrap()),
            Some(Command::SetClipboardSync { enabled: true, .. })
        ));
        assert!(
            serde_json::from_str::<WireCommand>(r#"{"kind":"ClipboardText","data":"secret"}"#)
                .is_err()
        );
        assert!(
            serde_json::from_str::<WireEvent>(r#"{"kind":"ClipboardText","data":"secret"}"#)
                .is_err()
        );
    }

    #[tokio::test]
    async fn closing_remote_ui_keeps_daemon_running_and_commands_reach_it() {
        let directory = tempfile::tempdir().unwrap();
        let worker =
            Worker::start(directory.path().to_owned(), "Daemon test".into(), 0, None).unwrap();
        let service = tokio::spawn(serve(worker, directory.path().to_owned()));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !directory.path().join("daemon.json").is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let mut ui = Worker::connect(directory.path().to_owned()).unwrap();
        ui.command(Command::SetName("Changed name".into())).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if matches!(ui.events.recv().await, Some(Event::Name(name)) if name == "Changed name") {
                    break;
                }
            }
        })
        .await
        .unwrap();
        let show_directory = directory.path().to_owned();
        tokio::task::spawn_blocking(move || request_show(&show_directory))
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !matches!(ui.events.recv().await, Some(Event::Show)) {}
        })
        .await
        .unwrap();
        drop(ui);
        assert!(is_running(directory.path()).unwrap());

        request_shutdown(directory.path()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), service)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!is_running(directory.path()).unwrap());
    }
}

fn request_control(directory: &std::path::Path, filename: &str) -> Result<()> {
    let lock_path = directory.join("instance.lock");
    crate::identity::validate_private(&lock_path)?;
    let lock = std::fs::File::open(lock_path)?;
    match lock.try_lock() {
        Ok(()) => bail!("No Ravel instance is running in this state directory"),
        Err(std::fs::TryLockError::WouldBlock) => {}
        Err(error) => return Err(error.into()),
    }
    crate::identity::atomic_private(&directory.join(filename), b"stop", true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{geometry::Display, pairing::PIN_LIFETIME};

    #[test]
    fn disabled_selected_monitor_is_replaced_with_an_active_one() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::load(directory.path()).unwrap();
        store.set_monitor("DISPLAY1".into()).unwrap();
        let active = Monitor {
            id: "DISPLAY2".into(),
            display: Display {
                x: 0.,
                y: 0.,
                width: 1920.,
                height: 1080.,
                scale: 1.,
            },
        };
        assert_eq!(
            refresh_selected_monitor(&mut store, std::slice::from_ref(&active)).unwrap(),
            Some(active.id.clone())
        );
        assert_eq!(
            Store::load(directory.path()).unwrap().monitor(),
            Some("DISPLAY2")
        );
        assert_eq!(
            refresh_selected_monitor(&mut store, &[active]).unwrap(),
            None
        );
    }

    #[test]
    fn autoconnect_requires_existing_trust() {
        let directory = tempfile::tempdir().unwrap();
        let fingerprint = "ab".repeat(32);
        let result = Worker::start(
            directory.path().to_owned(),
            "Test device".into(),
            0,
            Some(fingerprint),
        );
        assert!(result.is_err_and(|error| error.to_string().contains("already be paired")));
    }

    #[tokio::test]
    async fn device_name_change_is_saved_for_next_start() {
        let directory = tempfile::tempdir().unwrap();
        let mut worker =
            Worker::start(directory.path().to_owned(), "Old name".into(), 0, None).unwrap();
        worker.command(Command::SetName("New name".into())).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = worker.events.recv().await {
                if let Event::Name(name) = event {
                    assert_eq!(name, "New name");
                    break;
                }
            }
        })
        .await
        .unwrap();
        drop(worker);
        assert_eq!(
            Store::load(directory.path()).unwrap().name(),
            Some("New name")
        );
    }

    #[test]
    fn shutdown_request_requires_running_instance() {
        let directory = tempfile::tempdir().unwrap();
        let lock = crate::identity::lock_directory(directory.path()).unwrap();
        request_shutdown(directory.path()).unwrap();
        assert!(directory.path().join("shutdown.request").exists());
        std::fs::remove_file(directory.path().join("shutdown.request")).unwrap();
        drop(lock);
        assert!(request_shutdown(directory.path()).is_err());
        assert!(!directory.path().join("shutdown.request").exists());
    }

    #[tokio::test]
    async fn handoff_settings_command_survives_invalid_values_and_saves_valid_values() {
        let directory = tempfile::tempdir().unwrap();
        assert!(!is_running(directory.path()).unwrap());
        let mut worker =
            Worker::start(directory.path().to_owned(), "Settings test".into(), 0, None).unwrap();
        assert!(is_running(directory.path()).unwrap());
        let settings = crate::store::HandoffSettings {
            push_distance: 32.,
            timeout_ms: 2500,
        };
        worker
            .command(Command::SetHandoffSettings(crate::store::HandoffSettings {
                push_distance: f64::NAN,
                ..settings
            }))
            .unwrap();
        worker
            .command(Command::SetHandoffSettings(settings))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match worker.events.recv().await.expect("Worker stopped") {
                    Event::HandoffSettings(value) if value == settings => break,
                    Event::Exited(error) => panic!("Invalid settings terminated worker: {error:?}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        drop(worker);
        assert!(!is_running(directory.path()).unwrap());
        assert_eq!(
            Store::load(directory.path()).unwrap().handoff_settings(),
            settings
        );
    }

    pub(super) fn context(name: &str) -> (tempfile::TempDir, Rc<Context>, mpsc::Receiver<Event>) {
        let dir = tempfile::tempdir().unwrap();
        let identity = Arc::new(Identity::load_or_create(dir.path()).unwrap());
        let store = Rc::new(RefCell::new(Store::load(dir.path()).unwrap()));
        let (events, receiver) = mpsc::channel(128);
        let (hub, _) = mpsc::channel(64);
        let (stop, _) = watch::channel(0);
        let ctx = Rc::new(Context {
            identity,
            store,
            allowed_peer: None,
            offer: RefCell::new(None),
            events,
            repaint: Arc::new(std::sync::Mutex::new(None)),
            name: RefCell::new(name.into()),
            stop,
            take_control: watch::channel(0).0,
            enabled: Cell::new(true),
            hub,
            connected: RefCell::new(BTreeSet::new()),
            handshakes: Arc::new(Semaphore::new(4)),
        });
        (dir, ctx, receiver)
    }
    pub(super) async fn sockets(
        a: &Context,
        b: &Context,
    ) -> (TlsStream<TcpStream>, TlsStream<TcpStream>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = async {
            let (s, _) = listener.accept().await.unwrap();
            TlsStream::Server(
                TlsAcceptor::from(tls::server(&b.identity).unwrap())
                    .accept(s)
                    .await
                    .unwrap(),
            )
        };
        let client = async {
            let s = TcpStream::connect(address).await.unwrap();
            TlsStream::Client(
                TlsConnector::from(tls::client(&a.identity, None).unwrap())
                    .connect(
                        rustls::pki_types::ServerName::try_from("ravel.local").unwrap(),
                        s,
                    )
                    .await
                    .unwrap(),
            )
        };
        let (server, client) = tokio::join!(server, client);
        (client, server)
    }
    async fn approve(mut events: mpsc::Receiver<Event>, expected: String, decision: bool) {
        while let Some(event) = events.recv().await {
            if let Event::Confirm {
                fingerprint, reply, ..
            } = event
            {
                assert_eq!(fingerprint, expected);
                let _ = reply.send(decision);
                break;
            }
        }
    }
    async fn pair(decision_a: bool, decision_b: bool) -> (bool, bool, bool, bool) {
        let (_da, a, ea) = context("Alice");
        let (_db, b, eb) = context("Bob");
        let offer = Offer::new(Instant::now());
        let pin = Zeroizing::new(offer.display_pin());
        *b.offer.borrow_mut() = Some(offer);
        let (client, server) = sockets(&a, &b).await;
        let ca = authorize(a.clone(), client, true, Some(pin));
        let cb = authorize(b.clone(), server, false, None);
        let approvals = async {
            tokio::join!(
                approve(ea, b.identity.fingerprint.clone(), decision_a),
                approve(eb, a.identity.fingerprint.clone(), decision_b)
            );
        };
        let (ra, rb, _) = tokio::join!(ca, cb, approvals);
        let ta = a.store.borrow().trusted(&b.identity.fingerprint);
        let tb = b.store.borrow().trusted(&a.identity.fingerprint);
        (ra.is_ok(), rb.is_ok(), ta, tb)
    }
    #[tokio::test]
    async fn tls_pairing_requires_both_fingerprint_approvals() {
        assert_eq!(pair(true, true).await, (true, true, true, true));
        assert_eq!(pair(false, true).await, (false, false, false, false));
        assert_eq!(pair(true, false).await, (false, false, false, false));
    }
    #[tokio::test]
    async fn wrong_expired_reused_throttled_and_closed_pins_never_trust() {
        for scenario in ["wrong", "expired", "used", "throttled", "closed"] {
            let (_da, a, _ea) = context("Alice");
            let (_db, b, _eb) = context("Bob");
            let now = Instant::now();
            let mut offer = Offer::new(now);
            let correct = offer.display_pin();
            let pin = if scenario == "wrong" {
                if correct == "00000000" {
                    "11111111".into()
                } else {
                    "00000000".into()
                }
            } else {
                correct
            };
            match scenario {
                "expired" => offer.deadline = now - Duration::from_secs(1),
                "used" => {
                    let l = offer.admit(now).unwrap();
                    offer.finish(l.generation, true, now).unwrap();
                }
                "throttled" => {
                    let l = offer.admit(now).unwrap();
                    offer.finish(l.generation, false, now).unwrap();
                }
                _ => {}
            }
            if scenario != "closed" {
                *b.offer.borrow_mut() = Some(offer);
            }
            let (client, server) = sockets(&a, &b).await;
            let (ra, rb) = tokio::join!(
                authorize(a.clone(), client, true, Some(Zeroizing::new(pin))),
                authorize(b.clone(), server, false, None)
            );
            assert!(ra.is_err() && rb.is_err(), "{scenario}");
            assert!(!a.store.borrow().trusted(&b.identity.fingerprint));
            assert!(!b.store.borrow().trusted(&a.identity.fingerprint));
        }
    }
    #[tokio::test]
    async fn ordinary_connections_reject_unknown_changed_revoked_and_stopped_peers() {
        let (_da, a, _ea) = context("Alice");
        let (_db, b, _eb) = context("Bob");
        for trusted in [false, true] {
            if trusted {
                a.store
                    .borrow_mut()
                    .trust(b.identity.fingerprint.clone(), "Bob".into())
                    .unwrap();
                b.store
                    .borrow_mut()
                    .trust(a.identity.fingerprint.clone(), "Alice".into())
                    .unwrap();
            }
            let (client, server) = sockets(&a, &b).await;
            let (ra, rb) = tokio::join!(
                authorize(a.clone(), client, true, None),
                authorize(b.clone(), server, false, None)
            );
            assert_eq!(ra.is_ok(), trusted);
            assert_eq!(rb.is_ok(), trusted);
        }
        a.store
            .borrow_mut()
            .revoke(&b.identity.fingerprint)
            .unwrap();
        let (client, server) = sockets(&a, &b).await;
        let (ra, _) = tokio::join!(
            authorize(a.clone(), client, true, None),
            authorize(b.clone(), server, false, None)
        );
        assert!(ra.is_err());
        let (_dc, c, _ec) = context("Bob");
        let (client, server) = sockets(&a, &c).await;
        let (ra, rb) = tokio::join!(
            authorize(a.clone(), client, true, None),
            authorize(c.clone(), server, false, None)
        );
        assert!(ra.is_err() && rb.is_err());
        b.enabled.set(false);
        let (client, server) = sockets(&a, &b).await;
        let (_, rb) = tokio::join!(
            authorize(a.clone(), client, true, None),
            authorize(b.clone(), server, false, None)
        );
        assert!(rb.is_err());
    }
    #[tokio::test]
    async fn autoconnect_receiver_rejects_other_trusted_peers() {
        let (_da, a, _ea) = context("Alice");
        let (_db, mut b, _eb) = context("Bob");
        a.store
            .borrow_mut()
            .trust(b.identity.fingerprint.clone(), "Bob".into())
            .unwrap();
        b.store
            .borrow_mut()
            .trust(a.identity.fingerprint.clone(), "Alice".into())
            .unwrap();
        Rc::get_mut(&mut b).unwrap().allowed_peer = Some("cd".repeat(32));
        let (client, server) = sockets(&a, &b).await;
        let (_, receiver) = tokio::join!(
            authorize(a.clone(), client, true, None),
            authorize(b.clone(), server, false, None)
        );
        assert!(receiver.unwrap_err().to_string().contains("not selected"));
    }
    #[tokio::test]
    async fn untrusted_input_frame_cannot_pass_the_authorization_gate() {
        let (_da, a, _ea) = context("Alice");
        let (_db, b, _eb) = context("Bob");
        let (mut client, server) = sockets(&a, &b).await;
        let malicious = async {
            protocol::write(
                &mut client,
                &Message::Input(crate::protocol::Input::Key {
                    code: 30,
                    down: true,
                }),
            )
            .await
            .unwrap();
        };
        let (_, result) = tokio::join!(malicious, authorize(b, server, false, None));
        assert!(result.is_err());
    }
    #[tokio::test]
    async fn old_protocol_and_unauthorized_clipboard_are_rejected() {
        for message in [
            Message::Hello {
                version: 6,
                name: "Old peer".into(),
                pairing: false,
            },
            Message::ClipboardText("must never reach clipboard".into()),
        ] {
            let (_da, a, _ea) = context("Alice");
            let (_db, b, _eb) = context("Bob");
            let (mut client, server) = sockets(&a, &b).await;
            let send = async {
                protocol::write(&mut client, &message).await.unwrap();
            };
            let (_, result) = tokio::join!(send, authorize(b, server, false, None));
            assert!(result.is_err());
        }
    }

    #[test]
    fn cancelled_and_replaced_offers_invalidate_pending_authorization() {
        let now = Instant::now();
        let mut offer = Offer::new(now);
        let lease = offer.admit(now).unwrap();
        offer.finish(lease.generation, true, now).unwrap();
        assert!(offer.authorization_valid(lease.generation, now));
        assert!(!offer.authorization_valid(lease.generation, now + PIN_LIFETIME));
        let other = Offer::new(now);
        assert!(!other.authorization_valid(lease.generation, now));
    }
}

#[cfg(test)]
mod control_transport_tests {
    use super::*;
    use crate::{
        input::{Backend, CaptureEvent},
        protocol::Input,
        session::Signals,
    };
    use input_event::{Event as InputEvent, KeyboardEvent, PointerEvent};

    #[tokio::test]
    async fn clipboard_text_crosses_mutually_authenticated_tls_without_echo_or_persistence() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (_da, a, _ea) = super::tests::context("Clipboard A");
                let (_db, b, _eb) = super::tests::context("Clipboard B");
                for (ctx, other) in [(&a, &b), (&b, &a)] {
                    ctx.store
                        .borrow_mut()
                        .trust(other.identity.fingerprint.clone(), "Trusted".into())
                        .unwrap();
                    ctx.store
                        .borrow_mut()
                        .set_clipboard_sync(&other.identity.fingerprint, true)
                        .unwrap();
                }
                let (client, server) = super::tests::sockets(&a, &b).await;
                let (client, server) = tokio::join!(
                    authorize(a.clone(), client, true, None),
                    authorize(b.clone(), server, false, None)
                );
                let (client, client_fp) = client.unwrap().unwrap();
                let (server, server_fp) = server.unwrap().unwrap();
                let mut hubs = Vec::new();
                let mut states = Vec::new();
                let mut channels = Vec::new();
                let mut captures = Vec::new();
                for (ctx, stream, fingerprint, initiator) in [
                    (&a, client, client_fp, true),
                    (&b, server, server_fp, false),
                ] {
                    let (clipboard, state) = crate::clipboard::Service::test();
                    state.lock().unwrap().text = "existing local text".into();
                    states.push(state);
                    let (commands, receiver) = mpsc::channel(32);
                    let (status, _statuses) = mpsc::channel(64);
                    let (feedback, _feedbacks) = mpsc::channel(64);
                    let (connections, _connections) = mpsc::channel(32);
                    let (monitors, _monitors) = mpsc::channel(16);
                    let (trusted_changed, _trusted) = mpsc::channel(16);
                    let (backend, capture, _trace) = Backend::test();
                    captures.push(capture);
                    hubs.push(tokio::task::spawn_local(session::run_hub_inner(
                        receiver,
                        HubSignals {
                            stop: ctx.stop.subscribe(),
                            stop_request: ctx.stop.clone(),
                            take_control: ctx.take_control.subscribe(),
                            store: ctx.store.clone(),
                            status,
                            feedback,
                            connections,
                            monitors,
                            trusted_changed,
                        },
                        Some(backend),
                        clipboard,
                    )));
                    commands
                        .send(HubCommand::Attach {
                            stream: Box::new(stream),
                            fingerprint,
                            initiator,
                        })
                        .await
                        .unwrap();
                    channels.push(commands);
                }
                tokio::time::timeout(Duration::from_secs(5), async {
                    while states.iter().any(|state| state.lock().unwrap().reads == 0) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    states[0].lock().unwrap().text = "TLS clipboard marker 🦀".into();
                    while states[1].lock().unwrap().writes.is_empty() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap();
                assert_eq!(
                    states[1].lock().unwrap().writes,
                    ["TLS clipboard marker 🦀"]
                );
                tokio::time::sleep(Duration::from_millis(700)).await;
                assert!(states[0].lock().unwrap().writes.is_empty());
                for commands in channels {
                    commands.send(HubCommand::Shutdown).await.unwrap();
                }
                for hub in hubs {
                    hub.await.unwrap().unwrap();
                }
                for directory in [_da.path(), _db.path()] {
                    let saved = std::fs::read_to_string(directory.join("peers.json")).unwrap();
                    assert!(!saved.contains("TLS clipboard marker"));
                }
            })
            .await;
    }

    #[tokio::test]
    async fn mutually_authenticated_tls_carries_input_and_disconnect_releases_receiver() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (_da, a, _ea) = super::tests::context("Sender");
                let (_db, b, _eb) = super::tests::context("Receiver");
                a.store
                    .borrow_mut()
                    .trust(b.identity.fingerprint.clone(), "Receiver".into())
                    .unwrap();
                b.store
                    .borrow_mut()
                    .trust(a.identity.fingerprint.clone(), "Sender".into())
                    .unwrap();
                let (client, server) = super::tests::sockets(&a, &b).await;
                let (client, server) = tokio::join!(
                    authorize(a.clone(), client, true, None),
                    authorize(b.clone(), server, false, None)
                );
                let (client, client_peer) = client.unwrap().unwrap();
                let (server, server_peer) = server.unwrap().unwrap();
                let signals = |ctx: &Context, fingerprint| {
                    let (status, _) = mpsc::channel(16);
                    let (feedback, _) = mpsc::channel(16);
                    Signals {
                        stop: ctx.stop.subscribe(),
                        stop_request: ctx.stop.clone(),
                        store: ctx.store.clone(),
                        fingerprint,
                        status,
                        feedback,
                        take_control: ctx.take_control.subscribe(),
                    }
                };
                let (backend_a, capture, trace_a) = Backend::test();
                let (backend_b, _capture_b, trace_b) = Backend::test();
                let ta = tokio::task::spawn_local(session::run_with_backend(
                    client,
                    Layout::default(),
                    true,
                    signals(&a, client_peer),
                    backend_a,
                ));
                let tb = tokio::task::spawn_local(session::run_with_backend(
                    server,
                    Layout::default(),
                    false,
                    signals(&b, server_peer),
                    backend_b,
                ));
                trace_a.wait_for(|state| state.armed.is_some()).await;
                trace_b.wait_for(|state| state.armed.is_some()).await;
                capture
                    .send(CaptureEvent::Begin {
                        point: [999., 400.],
                    })
                    .await
                    .unwrap();
                capture
                    .send(CaptureEvent::Input(InputEvent::Pointer(
                        PointerEvent::Motion {
                            time: 0,
                            dx: 200.,
                            dy: 0.,
                        },
                    )))
                    .await
                    .unwrap();
                capture
                    .send(CaptureEvent::Input(InputEvent::Keyboard(
                        KeyboardEvent::Key {
                            time: 0,
                            key: 30,
                            state: 1,
                        },
                    )))
                    .await
                    .unwrap();
                capture
                    .send(CaptureEvent::Input(InputEvent::Pointer(
                        PointerEvent::Button {
                            time: 0,
                            button: 0x110,
                            state: 1,
                        },
                    )))
                    .await
                    .unwrap();
                trace_b
                    .wait_for(|state| {
                        state.injected.contains(&Input::Button {
                            code: 0x110,
                            down: true,
                        })
                    })
                    .await;
                assert_eq!(trace_b.state.borrow().armed, None);
                assert!(trace_a.state.borrow().injected.is_empty());
                a.stop.send_modify(|epoch| *epoch += 1);
                tokio::time::timeout(Duration::from_secs(5), async {
                    ta.await.unwrap().unwrap();
                    let _ = tb.await.unwrap();
                })
                .await
                .unwrap();
                let state = trace_b.state.borrow();
                assert!(state.closed);
                assert!(state.injected.contains(&Input::Key {
                    code: 30,
                    down: false
                }));
                assert!(state.injected.contains(&Input::Button {
                    code: 0x110,
                    down: false
                }));
            })
            .await;
    }
}
