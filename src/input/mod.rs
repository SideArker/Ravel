use crate::{
    geometry::{Display, Monitor, Side, monitor_bounds, selected_monitor},
    protocol::Input,
};
#[cfg(target_os = "linux")]
use anyhow::Context;
use anyhow::{Result, ensure};
use futures::StreamExt;
pub use input_capture::CaptureEvent;
use input_capture::InputCapture;
use std::collections::BTreeSet;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
mod x11;

pub struct Backend {
    platform: Platform,
    pub display: Display,
    pub desktop: Display,
    pub monitors: Vec<Monitor>,
    pub label: &'static str,
    held: Held,
    #[allow(dead_code)]
    armed_sides: Vec<Side>,
    repeat: Option<(u32, std::time::Instant)>,
    capture_repeat: Option<CaptureRepeat>,
}
#[derive(Clone, Copy)]
struct CaptureRepeat {
    side: Option<Side>,
    code: u32,
    deadline: tokio::time::Instant,
}
// A single backend lives for the session; boxing would add indirection to save a few hundred bytes.
#[allow(clippy::large_enum_variant)]
enum Platform {
    #[cfg(target_os = "linux")]
    Wayland {
        capture: InputCapture,
        injector: wayland::Wayland,
    },
    #[cfg(target_os = "linux")]
    Portal {
        capture: InputCapture,
        injector: portal::Portal,
    },
    #[cfg(target_os = "linux")]
    X11(x11::X11),
    #[cfg(windows)]
    Windows(InputCapture),
    #[cfg(target_os = "macos")]
    MacOS {
        capture: InputCapture,
        injector: macos::Mac,
    },
    #[cfg(test)]
    Test {
        events: tokio::sync::mpsc::Receiver<CaptureEvent>,
        trace: std::rc::Rc<TestTrace>,
    },
}
#[cfg(target_os = "linux")]
fn wayland_monitors(capture: &InputCapture) -> Result<Vec<Monitor>> {
    let monitors: Vec<_> = capture
        .outputs()
        .into_iter()
        .map(|(id, bounds)| {
            Ok(Monitor {
                id,
                display: Display {
                    x: bounds[0] as f64,
                    y: bounds[1] as f64,
                    width: bounds[2] as f64,
                    height: bounds[3] as f64,
                    scale: 1.,
                }
                .validate()?,
            })
        })
        .collect::<Result<_>>()?;
    ensure!(
        !monitors.is_empty(),
        "Wayland output geometry is unavailable"
    );
    ensure!(
        monitors.iter().all(|m| !m.id.is_empty()),
        "Wayland output names are unavailable"
    );
    Ok(monitors)
}
impl Backend {
    pub async fn new() -> Result<Self> {
        Self::with_monitor(None).await
    }
    pub async fn with_monitor(selected: Option<&str>) -> Result<Self> {
        #[cfg(target_os = "linux")]
        {
            if std::env::var_os("WAYLAND_DISPLAY").is_some()
                || std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland")
            {
                let wlroots = wayland::Wayland::new();
                let mut capture = if wlroots.is_ok() {
                    InputCapture::new(Some(input_capture::Backend::LayerShell))
                        .await
                        .ok()
                } else {
                    None
                };
                if let (Some(mut capture), Ok(injector)) = (capture.take(), wlroots) {
                    // Dispatch output metadata without registering an edge or capturing input.
                    let _ =
                        tokio::time::timeout(std::time::Duration::from_millis(150), capture.next())
                            .await;
                    let monitors = wayland_monitors(&capture)?;
                    let display = selected_monitor(&monitors, selected)?;
                    let desktop = monitor_bounds(&monitors)?.validate()?;
                    capture.set_target([
                        display.x as i32,
                        display.y as i32,
                        display.width as i32,
                        display.height as i32,
                    ]);
                    return Ok(Self {
                        platform: Platform::Wayland { capture, injector },
                        display,
                        desktop,
                        monitors,
                        label: "Wayland: layer-shell + wlroots virtual input",
                        held: Held::default(),
                        armed_sides: Vec::new(),
                        repeat: None,
                        capture_repeat: None,
                    });
                }
                let mut capture =
                    InputCapture::new(Some(input_capture::Backend::InputCapturePortal))
                        .await
                        .context("wlroots protocols unavailable and InputCapture portal failed")?;
                let setup = (|| -> Result<_> {
                    let monitors = wayland_monitors(&capture)?;
                    let display = selected_monitor(&monitors, selected)?;
                    let desktop = monitor_bounds(&monitors)?.validate()?;
                    Ok((monitors, display, desktop))
                })();
                let (monitors, display, desktop) = match setup {
                    Ok(value) => value,
                    Err(error) => {
                        capture.terminate().await?;
                        return Err(error);
                    }
                };
                capture.set_target([
                    display.x as i32,
                    display.y as i32,
                    display.width as i32,
                    display.height as i32,
                ]);
                let injector = match portal::Portal::new().await {
                    Ok(value) => value,
                    Err(error) => {
                        capture.terminate().await?;
                        return Err(error);
                    }
                };
                return Ok(Self {
                    platform: Platform::Portal { capture, injector },
                    display,
                    desktop,
                    monitors,
                    label: "Wayland: InputCapture + RemoteDesktop portals",
                    held: Held::default(),
                    armed_sides: Vec::new(),
                    repeat: None,
                    capture_repeat: None,
                });
            }
            let backend = x11::X11::new(selected)?;
            let display = backend.display();
            let monitors = backend.monitors();
            let desktop = monitor_bounds(&monitors)?.validate()?;
            Ok(Self {
                platform: Platform::X11(backend),
                display,
                desktop,
                monitors,
                label: "Native X11: grabs + XTest",
                held: Held::default(),
                armed_sides: Vec::new(),
                repeat: None,
                capture_repeat: None,
            })
        }
        #[cfg(windows)]
        {
            let monitors = windows::monitors()?;
            let display = selected_monitor(&monitors, selected)?;
            let desktop = monitor_bounds(&monitors)?.validate()?;
            let mut capture = InputCapture::new(Some(input_capture::Backend::Windows)).await?;
            capture.set_target([
                display.x as i32,
                display.y as i32,
                display.width as i32,
                display.height as i32,
            ]);
            Ok(Self {
                platform: Platform::Windows(capture),
                display,
                desktop,
                monitors,
                label: "Windows: Raw Input + low-level hooks + SendInput",
                held: Held::default(),
                armed_sides: Vec::new(),
                repeat: None,
                capture_repeat: None,
            })
        }
        #[cfg(target_os = "macos")]
        {
            let monitors = macos::monitors()?;
            let display = selected_monitor(&monitors, selected)?;
            let desktop = monitor_bounds(&monitors)?.validate()?;
            let mut capture = InputCapture::new(Some(input_capture::Backend::MacOs)).await?;
            capture.set_target([
                display.x as i32,
                display.y as i32,
                display.width as i32,
                display.height as i32,
            ]);
            let injector = match macos::Mac::new(desktop) {
                Ok(value) => value,
                Err(error) => {
                    capture.terminate().await?;
                    return Err(error);
                }
            };
            Ok(Self {
                platform: Platform::MacOS { capture, injector },
                display,
                desktop,
                monitors,
                label: "macOS: Core Graphics event tap + posting",
                held: Held::default(),
                armed_sides: Vec::new(),
                repeat: None,
                capture_repeat: None,
            })
        }
        #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
        {
            anyhow::bail!("This OS is unsupported")
        }
    }
    pub async fn arm(&mut self, side: Option<Side>) -> Result<()> {
        self.arm_sides(side.as_slice()).await
    }
    pub async fn arm_sides(&mut self, sides: &[Side]) -> Result<()> {
        self.capture_repeat = None;
        let mut unique = Vec::new();
        let bounds = monitor_bounds(&self.monitors)?;
        for &side in sides {
            ensure!(
                self.display.is_outer_edge(bounds, side),
                "Selected handoff monitor is not on the outer {side:?} edge"
            );
            if !unique.contains(&side) {
                unique.push(side);
            }
        }
        match &mut self.platform {
            #[cfg(target_os = "linux")]
            Platform::X11(x) => x.arm_sides(&unique)?,
            #[cfg(target_os = "linux")]
            Platform::Wayland { capture, .. } => {
                arm_native(capture, &mut self.armed_sides, &unique).await?
            }
            #[cfg(target_os = "linux")]
            Platform::Portal { capture, .. } => {
                arm_native(capture, &mut self.armed_sides, &unique).await?
            }
            #[cfg(windows)]
            Platform::Windows(capture) => {
                arm_native(capture, &mut self.armed_sides, &unique).await?
            }
            #[cfg(target_os = "macos")]
            Platform::MacOS { capture, .. } => {
                arm_native(capture, &mut self.armed_sides, &unique).await?
            }
            #[cfg(test)]
            Platform::Test { trace, .. } => {
                let mut state = trace.state.borrow_mut();
                state.armed = unique.first().copied();
                state.armed_sides = unique;
                drop(state);
                trace.changed.notify_one();
            }
        }
        Ok(())
    }
    pub async fn next(&mut self) -> Result<CaptureEvent> {
        self.next_with_side().await.map(|(_, e)| e)
    }
    pub async fn next_with_side(&mut self) -> Result<(Option<Side>, CaptureEvent)> {
        let synthesize = match &self.platform {
            #[cfg(target_os = "linux")]
            Platform::Wayland { .. } | Platform::Portal { .. } => true,
            #[cfg(test)]
            Platform::Test { .. } => true,
            #[allow(unreachable_patterns)]
            _ => false,
        };
        let repeat = self.capture_repeat;
        tokio::select! {
            biased;
            event = next_platform(&mut self.platform) => {
                let (side, event) = event?;
                if synthesize {
                    match event {
                        CaptureEvent::Begin { .. } => self.capture_repeat = None,
                        CaptureEvent::Input(input_event::Event::Keyboard(input_event::KeyboardEvent::Key { key, state, .. })) => {
                            if state != 0 && repeatable(key) {
                                self.capture_repeat = Some(CaptureRepeat {
                                    side,
                                    code: key,
                                    deadline: tokio::time::Instant::now() + std::time::Duration::from_millis(500),
                                });
                            } else if state == 0 && repeat.is_some_and(|r| r.code == key) {
                                self.capture_repeat = None;
                            }
                        }
                        _ => {}
                    }
                }
                Ok((side, event))
            }
            _ = async {
                match repeat {
                    Some(repeat) => tokio::time::sleep_until(repeat.deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                let mut repeat = repeat.expect("repeat deadline requires a held key");
                repeat.deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(32);
                self.capture_repeat = Some(repeat);
                Ok((repeat.side, CaptureEvent::Input(input_event::Event::Keyboard(input_event::KeyboardEvent::Key {
                    time: 0,
                    key: repeat.code,
                    state: 1,
                }))))
            }
        }
    }

    pub async fn release_capture(&mut self) -> Result<()> {
        self.capture_repeat = None;
        match &mut self.platform {
            #[cfg(target_os = "linux")]
            Platform::X11(x) => x.release()?,
            #[cfg(target_os = "linux")]
            Platform::Wayland { capture, .. } => capture.release().await?,
            #[cfg(target_os = "linux")]
            Platform::Portal { capture, .. } => capture.release().await?,
            #[cfg(windows)]
            Platform::Windows(capture) => capture.release().await?,
            #[cfg(target_os = "macos")]
            Platform::MacOS { capture, .. } => capture.release().await?,
            #[cfg(test)]
            Platform::Test { .. } => {}
        }
        Ok(())
    }
    fn check_fullscreen(&self) -> Result<()> {
        let fullscreen = match &self.platform {
            #[cfg(windows)]
            Platform::Windows(_) => input_capture::windows_fullscreen_focused(),
            #[cfg(target_os = "linux")]
            Platform::X11(x) => x.fullscreen_focused()?,
            #[cfg(any(not(windows), test))]
            _ => false,
        };
        ensure!(
            !fullscreen,
            "Sharing stopped: a fullscreen app is focused; reconnect after leaving fullscreen"
        );
        Ok(())
    }
    pub fn maintenance(&mut self) -> Result<bool> {
        self.check_fullscreen()?;
        match &mut self.platform {
            #[cfg(test)]
            Platform::Test { .. } => Ok(false),
            #[cfg(target_os = "linux")]
            Platform::X11(x) => x.emergency_stop(),
            #[cfg(target_os = "linux")]
            Platform::Wayland { .. } => Ok(false),
            #[cfg(target_os = "linux")]
            Platform::Portal { injector, .. } => {
                injector.maintenance()?;
                if let Some((code, deadline)) = self.repeat
                    && std::time::Instant::now() >= deadline
                {
                    injector.inject(Input::Key { code, down: true })?;
                    self.repeat = Some((
                        code,
                        std::time::Instant::now() + std::time::Duration::from_millis(32),
                    ));
                }
                Ok(false)
            }
            #[cfg(windows)]
            Platform::Windows(_) => {
                if let Some((code, deadline)) = self.repeat
                    && std::time::Instant::now() >= deadline
                {
                    windows::inject(Input::Key { code, down: true })?;
                    self.repeat = Some((
                        code,
                        std::time::Instant::now() + std::time::Duration::from_millis(32),
                    ));
                }
                Ok(windows::emergency_stop())
            }
            #[cfg(target_os = "macos")]
            Platform::MacOS { injector, .. } => {
                if let Some((code, deadline)) = self.repeat
                    && std::time::Instant::now() >= deadline
                {
                    injector.inject(Input::Key { code, down: true })?;
                    self.repeat = Some((
                        code,
                        std::time::Instant::now() + std::time::Duration::from_millis(32),
                    ));
                }
                macos::Mac::maintenance()
            }
        }
    }
    pub fn check_geometry(&self) -> Result<()> {
        match &self.platform {
            #[cfg(test)]
            Platform::Test { .. } => {}
            #[cfg(target_os = "linux")]
            Platform::X11(x) => x.check_geometry()?,
            #[cfg(target_os = "linux")]
            Platform::Wayland { capture, .. } => {
                ensure!(
                    wayland_monitors(capture)? == self.monitors,
                    "Output configuration changed; reconnect sharing"
                );
            }
            #[cfg(target_os = "linux")]
            Platform::Portal { capture, .. } => ensure!(
                wayland_monitors(capture)? == self.monitors,
                "Portal zones changed; reconnect sharing"
            ),
            #[cfg(windows)]
            Platform::Windows(_) => ensure!(
                windows::monitors()? == self.monitors,
                "Display changed; reconnect sharing"
            ),
            #[cfg(target_os = "macos")]
            Platform::MacOS { .. } => ensure!(
                macos::monitors()? == self.monitors,
                "Display changed; reconnect sharing"
            ),
        }
        Ok(())
    }
    pub fn inject(&mut self, event: Input) -> Result<()> {
        event.validate()?;
        if matches!(event, Input::Motion { .. }) {
            self.check_fullscreen()?;
        }
        if !self.held.update(event) {
            let source_repeats = match &self.platform {
                #[cfg(target_os = "linux")]
                Platform::Wayland { .. } => true,
                #[cfg(test)]
                Platform::Test { .. } => true,
                #[allow(unreachable_patterns)]
                _ => false,
            };
            if source_repeats
                && let Input::Key { code, down: true } = event
                && repeatable(code)
            {
                // Repeats come from the source; the virtual keymap disables receiver repeats.
                self.inject_raw(Input::Key { code, down: false })?;
                self.inject_raw(event)?;
            }
            return Ok(());
        }
        #[cfg(windows)]
        if let Input::Key { code, down } = event {
            if down && repeatable(code) {
                self.repeat = Some((
                    code,
                    std::time::Instant::now() + std::time::Duration::from_millis(500),
                ));
            } else if !down && self.repeat.is_some_and(|(key, _)| key == code) {
                self.repeat = None;
            }
        }
        #[cfg(target_os = "macos")]
        if let Input::Key { code, down } = event {
            if down && repeatable(code) {
                self.repeat = Some((
                    code,
                    std::time::Instant::now() + std::time::Duration::from_millis(500),
                ));
            } else if !down && self.repeat.is_some_and(|(key, _)| key == code) {
                self.repeat = None;
            }
        }
        #[cfg(target_os = "linux")]
        if matches!(self.platform, Platform::Portal { .. })
            && let Input::Key { code, down } = event
        {
            if down && repeatable(code) {
                self.repeat = Some((
                    code,
                    std::time::Instant::now() + std::time::Duration::from_millis(500),
                ));
            } else if !down && self.repeat.is_some_and(|(key, _)| key == code) {
                self.repeat = None;
            }
        }
        self.inject_raw(event)
    }
    fn inject_raw(&mut self, event: Input) -> Result<()> {
        match &mut self.platform {
            #[cfg(target_os = "linux")]
            Platform::X11(x) => x.inject(event, self.desktop),
            #[cfg(target_os = "linux")]
            Platform::Wayland { injector, .. } => injector.inject(event),
            #[cfg(target_os = "linux")]
            Platform::Portal { injector, .. } => injector.inject(event),
            #[cfg(windows)]
            Platform::Windows(_) => windows::inject(event),
            #[cfg(target_os = "macos")]
            Platform::MacOS { injector, .. } => injector.inject(event),
            #[cfg(test)]
            Platform::Test { trace, .. } => {
                let mut state = trace.state.borrow_mut();
                state.injected.push(event);
                let fail = std::mem::take(&mut state.fail_next);
                drop(state);
                trace.changed.notify_one();
                ensure!(!fail, "Test injection failure");
                Ok(())
            }
        }
    }
    pub fn release_input(&mut self) -> Result<()> {
        self.repeat = None;
        let events = self.held.releases();
        let mut first = None;
        // Try every release even when a device refuses one event.
        for event in events {
            if let Err(error) = self.inject_raw(event) {
                first.get_or_insert(error);
            }
        }
        if let Some(error) = first {
            return Err(error);
        }
        Ok(())
    }
    pub async fn close(&mut self) -> Result<()> {
        let released = self.release_input();
        let disarmed = self.arm(None).await;
        match &mut self.platform {
            #[cfg(target_os = "linux")]
            Platform::Wayland { capture, .. } => capture.terminate().await?,
            #[cfg(target_os = "linux")]
            Platform::Portal { capture, injector } => {
                let captured = capture.terminate().await;
                let injected = injector.close().await;
                captured?;
                injected?;
            }
            #[cfg(windows)]
            Platform::Windows(capture) => capture.terminate().await?,
            #[cfg(target_os = "macos")]
            Platform::MacOS { capture, .. } => capture.terminate().await?,
            #[cfg(test)]
            Platform::Test { trace, .. } => {
                trace.state.borrow_mut().closed = true;
                trace.changed.notify_one();
            }
            #[cfg(target_os = "linux")]
            Platform::X11(_) => {}
        }
        released?;
        disarmed?;
        Ok(())
    }
}
impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.release_input();
    }
}
async fn next_platform(platform: &mut Platform) -> Result<(Option<Side>, CaptureEvent)> {
    match platform {
        #[cfg(target_os = "linux")]
        Platform::X11(x) => Ok((None, x.next().await?)),
        #[cfg(target_os = "linux")]
        Platform::Wayland { capture, .. } => next_native(capture).await,
        #[cfg(target_os = "linux")]
        Platform::Portal { capture, .. } => next_native(capture).await,
        #[cfg(windows)]
        Platform::Windows(capture) => next_native(capture).await,
        #[cfg(target_os = "macos")]
        Platform::MacOS { capture, .. } => next_native(capture).await,
        #[cfg(test)]
        Platform::Test { events, .. } => events
            .recv()
            .await
            .map(|e| (None, e))
            .ok_or_else(|| anyhow::anyhow!("Test capture closed")),
    }
}
async fn arm_native(
    capture: &mut InputCapture,
    armed: &mut Vec<Side>,
    sides: &[Side],
) -> Result<()> {
    if !armed.is_empty() {
        capture.release().await?;
    }
    let mut i = 0;
    while i < armed.len() {
        if !sides.contains(&armed[i]) {
            let removed = armed.remove(i);
            capture.destroy(removed.to_handle()).await?;
        } else {
            i += 1;
        }
    }
    for &side in sides {
        if !armed.contains(&side) {
            capture
                .create(
                    side.to_handle(),
                    match side {
                        Side::Left => input_capture::Position::Left,
                        Side::Right => input_capture::Position::Right,
                        Side::Top => input_capture::Position::Top,
                        Side::Bottom => input_capture::Position::Bottom,
                    },
                )
                .await?;
            armed.push(side);
        }
    }
    Ok(())
}
async fn next_native(capture: &mut InputCapture) -> Result<(Option<Side>, CaptureEvent)> {
    let (handle, e) = capture
        .next()
        .await
        .ok_or_else(|| anyhow::anyhow!("Input capture stream closed"))??;
    Ok((Side::from_handle(handle), e))
}

fn repeatable(code: u32) -> bool {
    ![29, 42, 54, 56, 97, 100, 125, 126, 58, 69, 70].contains(&code)
}

#[derive(Default)]
pub struct Held {
    keys: BTreeSet<u32>,
    buttons: BTreeSet<u32>,
}
impl Held {
    pub fn update(&mut self, event: Input) -> bool {
        match event {
            Input::Key { code, down } => {
                if down {
                    self.keys.insert(code)
                } else {
                    self.keys.remove(&code)
                }
            }
            Input::Button { code, down } => {
                if down {
                    self.buttons.insert(code)
                } else {
                    self.buttons.remove(&code)
                }
            }
            _ => true,
        }
    }
    pub fn emergency_stop(&self) -> bool {
        self.keys.contains(&1)
            && [29, 97].iter().any(|k| self.keys.contains(k))
            && [56, 100].iter().any(|k| self.keys.contains(k))
            && [42, 54].iter().any(|k| self.keys.contains(k))
    }
    pub fn releases(&mut self) -> Vec<Input> {
        let mut events = Vec::new();
        for code in std::mem::take(&mut self.keys) {
            events.push(Input::Key { code, down: false });
        }
        for code in std::mem::take(&mut self.buttons) {
            events.push(Input::Button { code, down: false });
        }
        events.push(Input::Modifiers {
            depressed: 0,
            latched: 0,
            locked: 0,
            group: 0,
        });
        events
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use input_event::{Event, KeyboardEvent};

    fn key(code: u32, down: bool) -> CaptureEvent {
        CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key: code,
            state: u8::from(down),
        }))
    }

    #[tokio::test(start_paused = true)]
    async fn queued_key_release_wins_over_repeat_after_sender_stall() {
        for code in [30, 57] {
            let (mut backend, capture, _) = Backend::test();
            capture.send(key(code, true)).await.unwrap();
            assert_eq!(backend.next().await.unwrap(), key(code, true));
            tokio::time::advance(std::time::Duration::from_secs(2)).await;
            capture.send(key(code, false)).await.unwrap();
            assert_eq!(backend.next().await.unwrap(), key(code, false));
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(1), backend.next())
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn held_key_repeats_at_source_without_catch_up_bursts() {
        let (mut backend, capture, _) = Backend::test();
        capture.send(key(57, true)).await.unwrap();
        backend.next().await.unwrap();
        let started = tokio::time::Instant::now();
        assert_eq!(backend.next().await.unwrap(), key(57, true));
        assert_eq!(started.elapsed(), std::time::Duration::from_millis(500));
        tokio::time::advance(std::time::Duration::from_secs(2)).await;
        assert_eq!(backend.next().await.unwrap(), key(57, true));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(31), backend.next())
                .await
                .is_err()
        );
        assert_eq!(backend.next().await.unwrap(), key(57, true));
        backend.release_capture().await.unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), backend.next())
                .await
                .is_err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn modifiers_and_locks_do_not_repeat_at_source() {
        for code in [29, 42, 54, 56, 97, 100, 125, 126, 58, 69, 70] {
            let (mut backend, capture, _) = Backend::test();
            capture.send(key(code, true)).await.unwrap();
            backend.next().await.unwrap();
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(1), backend.next())
                    .await
                    .is_err()
            );
        }
    }

    #[test]
    fn source_repeats_keep_keys_held_and_do_not_repeat_modifiers() {
        let (mut backend, _capture, trace) = Backend::test();
        let shift = Input::Key {
            code: 42,
            down: true,
        };
        let space = Input::Key {
            code: 57,
            down: true,
        };
        backend.inject(shift).unwrap();
        backend.inject(space).unwrap();
        // Maintenance while the physical release is delayed must inject nothing.
        for _ in 0..100 {
            backend.maintenance().unwrap();
        }
        assert_eq!(trace.state.borrow().injected, vec![shift, space]);
        backend.inject(shift).unwrap();
        backend.inject(space).unwrap();
        assert_eq!(
            trace.state.borrow().injected,
            vec![
                shift,
                space,
                Input::Key {
                    code: 57,
                    down: false
                },
                space,
            ]
        );
        assert!(backend.held.keys.contains(&57));
        assert!(backend.held.keys.contains(&42));
        backend.release_input().unwrap();
        assert!(backend.held.keys.is_empty());
    }

    #[tokio::test]
    async fn internal_monitor_edge_is_not_armed_for_remote_handoff() {
        let (mut backend, _, _) = Backend::test();
        backend.monitors.push(Monitor {
            id: "right".into(),
            display: Display {
                x: 1000.,
                y: 0.,
                width: 1000.,
                height: 800.,
                scale: 1.,
            },
        });
        assert!(backend.arm(Some(Side::Right)).await.is_err());
        backend.arm(Some(Side::Left)).await.unwrap();
    }
    #[tokio::test]
    async fn multiple_outer_edges_can_be_armed_together_and_deduplicated() {
        let (mut backend, _, trace) = Backend::test();
        backend
            .arm_sides(&[Side::Left, Side::Right, Side::Left])
            .await
            .unwrap();
        assert_eq!(
            trace.state.borrow().armed_sides,
            vec![Side::Left, Side::Right]
        );
        backend.arm_sides(&[]).await.unwrap();
        assert!(trace.state.borrow().armed_sides.is_empty());
    }
    #[test]
    fn releases_keys_and_buttons_and_detects_stop_chord() {
        let mut h = Held::default();
        for code in [1, 29, 56, 42] {
            h.update(Input::Key { code, down: true });
        }
        h.update(Input::Button {
            code: 0x110,
            down: true,
        });
        assert!(h.emergency_stop());
        let released = h.releases();
        assert_eq!(released.len(), 6);
        assert!(!h.emergency_stop());
        assert_eq!(h.releases().len(), 1);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod native_tests {
    use super::*;
    use x11rb::{
        connection::Connection,
        protocol::{
            xproto::{AtomEnum, ConnectionExt as _, GrabMode, GrabStatus, KeyButMask, PropMode},
            xtest::ConnectionExt as _,
        },
        wrapper::ConnectionExt as _,
    };
    #[tokio::test]
    #[ignore = "requires isolated Xvfb, WAYLAND_DISPLAY unset and RAVEL_TEST_X11=1"]
    async fn x11_edge_capture_injection_stop_and_cleanup() {
        assert_eq!(std::env::var("RAVEL_TEST_X11").as_deref(), Ok("1"));
        let (observer, screen) = x11rb::connect(None).unwrap();
        let root = observer.setup().roots[screen].root;
        let mut b = Backend::new().await.unwrap();
        assert_eq!(b.label, "Native X11: grabs + XTest");
        b.arm(Some(Side::Right)).await.unwrap();
        b.inject(Input::Motion { x: 1., y: 0.5 }).unwrap();
        let atom = |name: &[u8]| {
            observer
                .intern_atom(false, name)
                .unwrap()
                .reply()
                .unwrap()
                .atom
        };
        let active = atom(b"_NET_ACTIVE_WINDOW");
        let state = atom(b"_NET_WM_STATE");
        let fullscreen = atom(b"_NET_WM_STATE_FULLSCREEN");
        // A synthetic EWMH foreground window exercises detection without a window manager.
        observer
            .change_property32(PropMode::REPLACE, root, active, AtomEnum::WINDOW, &[root])
            .unwrap()
            .check()
            .unwrap();
        observer
            .change_property32(
                PropMode::REPLACE,
                root,
                state,
                AtomEnum::ATOM,
                &[fullscreen],
            )
            .unwrap()
            .check()
            .unwrap();
        assert!(
            b.maintenance()
                .unwrap_err()
                .to_string()
                .contains("fullscreen")
        );
        assert!(b.inject(Input::Motion { x: 0.5, y: 0.5 }).is_err());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(40), b.next())
                .await
                .is_err(),
            "fullscreen must prevent edge capture"
        );
        let grabbed = observer
            .grab_keyboard(false, root, 0u32, GrabMode::ASYNC, GrabMode::ASYNC)
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!(grabbed.status, GrabStatus::SUCCESS);
        observer.ungrab_keyboard(0u32).unwrap().check().unwrap();
        observer
            .delete_property(root, state)
            .unwrap()
            .check()
            .unwrap();
        observer
            .delete_property(root, active)
            .unwrap()
            .check()
            .unwrap();
        assert!(!b.maintenance().unwrap());
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), b.next())
            .await
            .unwrap()
            .unwrap();
        let CaptureEvent::Begin { point } = event else {
            panic!("Expected edge capture");
        };
        assert_eq!(point[0], b.display.width - 1.);
        observer
            .xtest_fake_input(
                x11rb::protocol::xproto::KEY_PRESS_EVENT,
                38,
                0,
                root,
                0,
                0,
                0,
            )
            .unwrap()
            .check()
            .unwrap();
        observer.flush().unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), b.next())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            event,
            CaptureEvent::Input(input_event::Event::Keyboard(
                input_event::KeyboardEvent::Key {
                    key: 30,
                    state: 1,
                    ..
                }
            ))
        ));
        observer
            .xtest_fake_input(
                x11rb::protocol::xproto::KEY_RELEASE_EVENT,
                38,
                0,
                root,
                0,
                0,
                0,
            )
            .unwrap()
            .check()
            .unwrap();
        b.inject(Input::Key {
            code: 30,
            down: true,
        })
        .unwrap();
        b.inject(Input::Button {
            code: 0x110,
            down: true,
        })
        .unwrap();
        let keys = observer.query_keymap().unwrap().reply().unwrap().keys;
        assert!(keys[38 / 8] & (1 << (38 % 8)) != 0);
        for code in [1, 29, 56, 42] {
            b.inject(Input::Key { code, down: true }).unwrap();
        }
        assert!(b.maintenance().unwrap());
        observer
            .change_property32(PropMode::REPLACE, root, active, AtomEnum::WINDOW, &[root])
            .unwrap()
            .check()
            .unwrap();
        observer
            .change_property32(
                PropMode::REPLACE,
                root,
                state,
                AtomEnum::ATOM,
                &[fullscreen],
            )
            .unwrap()
            .check()
            .unwrap();
        assert!(b.maintenance().is_err());
        b.close().await.unwrap();
        let keys = observer.query_keymap().unwrap().reply().unwrap().keys;
        for code in [30u8, 1, 29, 56, 42] {
            let key = code + 8;
            assert_eq!(keys[key as usize / 8] & (1 << (key % 8)), 0);
        }
        assert!(
            !observer
                .query_pointer(root)
                .unwrap()
                .reply()
                .unwrap()
                .mask
                .contains(KeyButMask::BUTTON1)
        );
        let grabbed = observer
            .grab_keyboard(false, root, 0u32, GrabMode::ASYNC, GrabMode::ASYNC)
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!(grabbed.status, GrabStatus::SUCCESS);
        observer.ungrab_keyboard(0u32).unwrap().check().unwrap();
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestState {
    pub injected: Vec<Input>,
    pub armed: Option<Side>,
    pub armed_sides: Vec<Side>,
    pub closed: bool,
    pub fail_next: bool,
}
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestTrace {
    pub state: std::cell::RefCell<TestState>,
    pub changed: tokio::sync::Notify,
}
#[cfg(test)]
impl TestTrace {
    pub async fn wait_for(&self, condition: impl Fn(&TestState) -> bool) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let changed = self.changed.notified();
                if condition(&self.state.borrow()) {
                    return;
                }
                changed.await;
            }
        })
        .await
        .expect("Session did not reach the expected input state");
    }
}
#[cfg(test)]
impl Backend {
    pub(crate) fn test() -> (
        Self,
        tokio::sync::mpsc::Sender<CaptureEvent>,
        std::rc::Rc<TestTrace>,
    ) {
        let (tx, events) = tokio::sync::mpsc::channel(128);
        let trace = std::rc::Rc::new(TestTrace::default());
        (
            Self {
                platform: Platform::Test {
                    events,
                    trace: trace.clone(),
                },
                display: Display {
                    x: 0.,
                    y: 0.,
                    width: 1000.,
                    height: 800.,
                    scale: 1.,
                },
                desktop: Display {
                    x: 0.,
                    y: 0.,
                    width: 1000.,
                    height: 800.,
                    scale: 1.,
                },
                monitors: vec![Monitor {
                    id: "test".into(),
                    display: Display {
                        x: 0.,
                        y: 0.,
                        width: 1000.,
                        height: 800.,
                        scale: 1.,
                    },
                }],
                label: "Test input",
                held: Held::default(),
                armed_sides: Vec::new(),
                repeat: None,
                capture_repeat: None,
            },
            tx,
            trace,
        )
    }
}
