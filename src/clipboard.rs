//! Text stays inside the daemon and authenticated peer sessions, never UI IPC.
use crate::protocol::{MAX_CLIPBOARD_TEXT, validate_clipboard};
#[cfg(target_os = "macos")]
use arboard::SetExtApple;
#[cfg(target_os = "linux")]
use arboard::SetExtLinux;
#[cfg(windows)]
use arboard::SetExtWindows;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::mpsc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc as async_mpsc, watch};
use zeroize::Zeroizing;

pub(crate) const INTERVAL: Duration = Duration::from_millis(500);
type Target = (String, u64);
#[derive(Clone, Default, PartialEq)]
struct Policy {
    epoch: u64,
    revision: u64,
    targets: Vec<Target>,
}
pub(crate) enum Event {
    Changed { epoch: u64, text: Zeroizing<String> },
    Unavailable,
}
struct Apply {
    epoch: u64,
    text: Zeroizing<String>,
}
pub(crate) struct Service {
    policy: watch::Sender<Policy>,
    incoming: mpsc::SyncSender<Apply>,
    pub events: async_mpsc::Receiver<Event>,
}
impl Service {
    pub fn new() -> Self {
        Self::with_factory(arboard::Clipboard::new)
    }
    fn with_factory<C: Clipboard + 'static, E>(
        create: impl FnMut() -> Result<C, E> + Send + 'static,
    ) -> Self {
        let (policy, receiver) = watch::channel(Policy::default());
        let (incoming, requests) = mpsc::sync_channel(4);
        let (events, event_rx) = async_mpsc::channel(2);
        let spawn = std::thread::Builder::new()
            .name("ravel-clipboard".into())
            .spawn(move || {
                run(receiver, requests, events, create);
            });
        if spawn.is_err() {
            eprintln!("[ravel] Clipboard worker unavailable");
        }
        Self {
            policy,
            incoming,
            events: event_rx,
        }
    }
    pub fn set_targets(&self, targets: Vec<Target>, revision: u64) {
        let current = self.policy.borrow().clone();
        if current.targets != targets || current.revision != revision {
            self.policy.send_replace(Policy {
                epoch: current.epoch.wrapping_add(1),
                revision,
                targets,
            });
        }
    }
    pub fn epoch(&self) -> u64 {
        self.policy.borrow().epoch
    }
    pub fn current(&self, epoch: u64) -> bool {
        let policy = self.policy.borrow();
        policy.epoch == epoch && !policy.targets.is_empty()
    }
    pub fn apply(&self, text: String) {
        let _ = self.incoming.try_send(Apply {
            epoch: self.epoch(),
            text: Zeroizing::new(text),
        });
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let revision = self.policy.borrow().revision;
        self.set_targets(Vec::new(), revision);
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestClipboard {
    pub text: String,
    pub reads: usize,
    pub writes: Vec<String>,
}
#[cfg(test)]
impl Clipboard for std::sync::Arc<std::sync::Mutex<TestClipboard>> {
    fn read(&mut self) -> Option<Zeroizing<String>> {
        let mut state = self.lock().unwrap();
        state.reads += 1;
        Some(Zeroizing::new(state.text.clone()))
    }
    fn write(&mut self, text: &str) -> bool {
        let mut state = self.lock().unwrap();
        state.text = text.into();
        state.writes.push(text.into());
        true
    }
}
#[cfg(test)]
impl Service {
    pub fn test() -> (Self, std::sync::Arc<std::sync::Mutex<TestClipboard>>) {
        let state = std::sync::Arc::new(std::sync::Mutex::new(TestClipboard::default()));
        let copy = state.clone();
        (Self::with_factory(move || Ok::<_, ()>(copy.clone())), state)
    }
}

trait Clipboard {
    fn read(&mut self) -> Option<Zeroizing<String>>;
    fn write(&mut self, text: &str) -> bool;
}
impl Clipboard for arboard::Clipboard {
    fn read(&mut self) -> Option<Zeroizing<String>> {
        self.get_text().ok().map(Zeroizing::new)
    }
    fn write(&mut self, text: &str) -> bool {
        #[cfg(windows)]
        let set = self.set().exclude_from_history().exclude_from_cloud();
        #[cfg(not(windows))]
        let set = self.set().exclude_from_history();
        set.text(text).is_ok()
    }
}

#[derive(Default)]
struct Echo {
    baseline: Option<[u8; 32]>,
    recent: VecDeque<([u8; 32], Instant)>,
    last_sent: Option<Instant>,
}
impl Echo {
    fn digest(text: &str) -> [u8; 32] {
        Sha256::digest(text.as_bytes()).into()
    }
    fn remember(&mut self, digest: [u8; 32], now: Instant) {
        self.baseline = Some(digest);
        self.recent.push_back((digest, now));
        while self.recent.len() > 32 {
            self.recent.pop_front();
        }
    }
    fn duplicate(&mut self, digest: [u8; 32], now: Instant) -> bool {
        while self
            .recent
            .front()
            .is_some_and(|(_, time)| now.duration_since(*time) > Duration::from_secs(5))
        {
            self.recent.pop_front();
        }
        self.baseline == Some(digest) || self.recent.iter().any(|(hash, _)| *hash == digest)
    }
    fn observe(&mut self, text: &str, now: Instant) -> bool {
        let digest = Self::digest(text);
        if self.baseline.is_none() {
            self.baseline = Some(digest);
            return false;
        }
        if self.duplicate(digest, now) {
            self.baseline = Some(digest);
            return false;
        }
        if self
            .last_sent
            .is_some_and(|time| now.duration_since(time) < INTERVAL)
        {
            return false;
        }
        self.baseline = Some(digest);
        if text.len() > MAX_CLIPBOARD_TEXT || validate_clipboard(text).is_err() {
            return false;
        }
        self.remember(digest, now);
        self.last_sent = Some(now);
        true
    }
}

fn run<C: Clipboard, E>(
    mut policy: watch::Receiver<Policy>,
    requests: mpsc::Receiver<Apply>,
    events: async_mpsc::Sender<Event>,
    mut create: impl FnMut() -> Result<C, E>,
) {
    let mut clipboard = None;
    let mut epoch = 0;
    let mut echo = Echo::default();
    let mut unavailable = false;
    loop {
        let request = match requests.recv_timeout(Duration::from_millis(250)) {
            Ok(request) => Some(request),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let current = policy.borrow_and_update().clone();
        if epoch != current.epoch {
            epoch = current.epoch;
            echo = Echo::default();
        }
        if current.targets.is_empty() {
            continue;
        }
        if clipboard.is_none() {
            match create() {
                Ok(value) => {
                    clipboard = Some(value);
                    unavailable = false;
                }
                Err(_) => {
                    if !unavailable {
                        let _ = events.try_send(Event::Unavailable);
                        unavailable = true;
                    }
                    continue;
                }
            }
        }
        let clipboard = clipboard.as_mut().unwrap();
        if let Some(request) = request
            && request.epoch == epoch
            && validate_clipboard(&request.text).is_ok()
        {
            let now = Instant::now();
            let hash = Echo::digest(&request.text);
            if !echo.duplicate(hash, now) && clipboard.write(&request.text) {
                echo.remember(hash, now);
            }
        }
        if let Some(text) = clipboard.read()
            && policy.borrow().epoch == epoch
            && echo.observe(&text, Instant::now())
        {
            let _ = events.try_send(Event::Changed { epoch, text });
        }
        if echo.baseline.is_none() {
            echo.baseline = Some(Echo::digest(""));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "changes the native text clipboard temporarily; requires RAVEL_TEST_CLIPBOARD=1"]
    async fn native_text_clipboard_roundtrip() {
        assert_eq!(std::env::var("RAVEL_TEST_CLIPBOARD").as_deref(), Ok("1"));
        struct Restore(arboard::Clipboard, String);
        impl Drop for Restore {
            fn drop(&mut self) {
                #[cfg(target_os = "linux")]
                if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                    use std::{
                        io::Write,
                        process::{Command, Stdio},
                    };
                    // wl-copy keeps serving the restored text after this test exits.
                    if let Ok(mut child) = Command::new("wl-copy")
                        .args(["--type", "text/plain;charset=utf-8"])
                        .stdin(Stdio::piped())
                        .spawn()
                    {
                        if let Some(mut input) = child.stdin.take() {
                            let _ = input.write_all(self.1.as_bytes());
                        }
                        let _ = child.wait();
                        return;
                    }
                }
                let _ = self.0.set_text(self.1.as_str());
            }
        }
        let mut external = arboard::Clipboard::new().unwrap();
        let original = external
            .get_text()
            .expect("Needs an existing text clipboard to restore");
        let mut restore = Restore(external, original);
        restore.0.set_text("Ravel native baseline").unwrap();
        let mut service = Service::new();
        service.set_targets(vec![("native-test".into(), 1)], 1);
        tokio::time::sleep(Duration::from_millis(600)).await;
        restore.0.set_text("Ravel native outbound 🦀").unwrap();
        let event = tokio::time::timeout(Duration::from_secs(5), service.events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(event, Event::Changed { text, .. } if text.as_str() == "Ravel native outbound 🦀")
        );
        service.apply("Ravel native inbound".into());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if restore
                    .0
                    .get_text()
                    .is_ok_and(|text| text == "Ravel native inbound")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(700), service.events.recv())
                .await
                .is_err()
        );
        service.set_targets(Vec::new(), 2);
        drop(service);
        // Let the worker release clipboard ownership before restoring the original text.
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    #[test]
    fn baseline_echo_size_and_rate_limit() {
        let mut echo = Echo::default();
        let now = Instant::now();
        assert!(!echo.observe("preexisting secret", now));
        assert!(echo.observe("new copy", now));
        assert!(!echo.observe("new copy", now + INTERVAL));
        assert!(!echo.observe("too fast", now + Duration::from_millis(100)));
        assert!(echo.observe("too fast", now + INTERVAL));
        echo.remember(Echo::digest("remote copy"), now + INTERVAL);
        assert!(!echo.observe("remote copy", now + INTERVAL * 2));
        assert!(!echo.observe("new copy", now + INTERVAL * 3));
        assert!(!echo.observe(&"x".repeat(MAX_CLIPBOARD_TEXT + 1), now + INTERVAL * 4));
        assert!(!echo.observe("bad\0text", now + INTERVAL * 5));
        assert!(echo.observe("Unicode 🦀\n", now + INTERVAL * 6));
    }
    #[test]
    fn policy_invalidates_queued_text_on_disable_disconnect_and_reconnect() {
        let (service, _state) = Service::test();
        assert!(!service.current(0));
        service.set_targets(vec![("peer".into(), 1)], 1);
        let old = service.epoch();
        assert!(service.current(old));
        service.set_targets(vec![], 2);
        assert!(!service.current(old));
        service.set_targets(vec![("peer".into(), 2)], 2);
        assert!(!service.current(old));
        assert!(service.current(service.epoch()));
    }
}
