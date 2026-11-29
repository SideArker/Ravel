//! Daemon-owned tray. No windows or eframe runtime are created here.
use crate::runtime::Worker;
use anyhow::Result;
use std::{path::PathBuf, sync::mpsc, time::Duration};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Action {
    Open,
    ToggleSharing,
    Hide,
    Quit,
}

fn menu_action(id: &MenuId) -> Option<Action> {
    match id.as_ref() {
        "ravel.open" => Some(Action::Open),
        "ravel.sharing" => Some(Action::ToggleSharing),
        "ravel.hide" => Some(Action::Hide),
        "ravel.quit" => Some(Action::Quit),
        _ => None,
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct State {
    pub connections: usize,
    pub enabled: bool,
    pub hidden: bool,
}

struct Tray {
    icon: TrayIcon,
    sharing: MenuItem,
}
impl Tray {
    fn new(state: State) -> Result<Self> {
        let menu = Menu::new();
        let sharing = MenuItem::with_id("ravel.sharing", "Stop sharing", true, None);
        menu.append(&MenuItem::with_id("ravel.open", "Open Ravel", true, None))?;
        menu.append(&sharing)?;
        menu.append(&MenuItem::with_id(
            "ravel.hide",
            "Hide tray icon",
            true,
            None,
        ))?;
        menu.append(&MenuItem::with_id("ravel.quit", "Quit Ravel", true, None))?;
        let icon = TrayIconBuilder::new()
            .with_icon(status_icon(state.connections > 0)?)
            .with_tooltip(tooltip(state))
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;
        let tray = Self { icon, sharing };
        tray.update(state)?;
        Ok(tray)
    }
    fn update(&self, state: State) -> Result<()> {
        self.icon
            .set_icon(Some(status_icon(state.connections > 0)?))?;
        self.icon.set_tooltip(Some(tooltip(state)))?;
        self.sharing.set_text(if state.enabled {
            "Stop sharing"
        } else {
            "Start sharing"
        });
        Ok(())
    }
}

fn tooltip(state: State) -> String {
    if !state.enabled {
        "Ravel — sharing stopped".into()
    } else if state.connections == 0 {
        "Ravel — no active connections".into()
    } else {
        format!("Ravel — {} connected peer(s)", state.connections)
    }
}

fn status_icon(connected: bool) -> Result<Icon> {
    let mut rgba = logo_rgba(32);
    if !connected {
        for pixel in rgba.as_chunks_mut::<4>().0 {
            let gray = ((pixel[0] as u32 * 299 + pixel[1] as u32 * 587 + pixel[2] as u32 * 114)
                / 1000) as u8;
            pixel[..3].fill(gray);
        }
    }
    Ok(Icon::from_rgba(rgba, 32, 32)?)
}

struct Host {
    states: mpsc::Receiver<State>,
    actions: tokio::sync::mpsc::Sender<Action>,
    clicks: mpsc::Receiver<Action>,
    state: Option<State>,
    tray: Option<Tray>,
    failed: bool,
}
impl Host {
    fn tick(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.states.try_recv() {
                Ok(state) => {
                    if self.state != Some(state) {
                        // A hide/show cycle lets the user retry a failed registration.
                        if self.state.is_some_and(|previous| previous.hidden) && !state.hidden {
                            self.failed = false;
                        }
                        self.state = Some(state);
                        changed = true;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return false,
            }
        }
        if let Some(state) = self.state {
            if state.hidden {
                self.tray = None;
            } else if !self.failed && (changed || self.tray.is_none()) {
                let result = match &self.tray {
                    Some(tray) => tray.update(state),
                    None => Tray::new(state).map(|tray| self.tray = Some(tray)),
                };
                if let Err(error) = result {
                    eprintln!("[ravel] System tray unavailable: {error}; use ravel --gui");
                    self.tray = None;
                    self.failed = true;
                }
            }
        }
        while let Ok(action) = self.clicks.try_recv() {
            let _ = self.actions.try_send(action);
        }
        true
    }
}

pub fn run(worker: Worker, directory: PathBuf) -> Result<()> {
    let (states_tx, states) = mpsc::channel();
    let (actions, actions_rx) = tokio::sync::mpsc::channel(32);
    let server = std::thread::Builder::new()
        .name("ravel-daemon".into())
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(crate::runtime::serve_with_tray(
                    worker, directory, states_tx, actions_rx,
                ))
        })?;
    let (clicks_tx, clicks) = mpsc::channel();
    let sender = clicks_tx.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if let Some(action) = menu_action(&event.id) {
            let _ = sender.send(action);
        }
    }));
    TrayIconEvent::set_event_handler(Some(move |event| {
        if matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            }
        ) {
            let _ = clicks_tx.send(Action::Open);
        }
    }));
    let host = Host {
        states,
        actions,
        clicks,
        state: None,
        tray: None,
        failed: false,
    };
    run_host(host);
    server
        .join()
        .map_err(|_| anyhow::anyhow!("Daemon thread panicked"))?
}

#[cfg(target_os = "linux")]
fn run_host(mut host: Host) {
    // KSNI owns its D-Bus worker; it needs no GTK or windowing event loop.
    while host.tick() {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(not(target_os = "linux"))]
fn run_host(host: Host) {
    use winit::{
        application::ApplicationHandler,
        event::WindowEvent,
        event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
        window::WindowId,
    };
    struct App(Host);
    impl ApplicationHandler for App {
        fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}
        fn window_event(
            &mut self,
            _event_loop: &ActiveEventLoop,
            _id: WindowId,
            _event: WindowEvent,
        ) {
        }
        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            if !self.0.tick() {
                event_loop.exit();
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                std::time::Instant::now() + Duration::from_millis(50),
            ));
        }
    }
    let mut app = App(host);
    let mut builder = EventLoop::builder();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    let event_loop = builder
        .build()
        .and_then(|event_loop| event_loop.run_app(&mut app));
    if let Err(error) = event_loop {
        eprintln!("[ravel] System tray event loop unavailable: {error}; use ravel --gui");
        app.0.tray = None;
        while app.0.states.recv().is_ok() {}
    }
}

pub(crate) fn logo_rgba(size: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    let s = size as f32;
    for y in 0..size {
        for x in 0..size {
            let u = (x as f32 + 0.5) / s * 2.0 - 1.0;
            let v = (y as f32 + 0.5) / s * 2.0 - 1.0;

            // Rounded squircle mask
            let qx = u.abs() - 0.58;
            let qy = v.abs() - 0.58;
            let dist_bg = (qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0)) - 0.34;
            if dist_bg > 0.03 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let bg_alpha = ((0.03 - dist_bg) / 0.06).clamp(0.0, 1.0);

            // Two interwoven figure-8 / reef-knot loops (Thread A & Thread B)
            let mut d_a = f32::MAX;
            let mut d_b = f32::MAX;
            let steps = 48;
            for i in 0..=steps {
                let t = (i as f32 / steps as f32) * std::f32::consts::TAU;
                // Lemniscate-like woven knot tilted at +35 deg and -35 deg
                let denom = 1.0 + t.sin().powi(2) * 0.65;
                let lx = 0.62 * t.cos() / denom;
                let ly = 0.48 * t.sin() * t.cos() / denom;

                let (c1, s1) = (0.82_f32, 0.57_f32);
                let ax = lx * c1 - ly * s1 - 0.03;
                let ay = lx * s1 + ly * c1;
                d_a = d_a.min((u - ax).hypot(v - ay));

                let bx = lx * c1 + ly * s1 + 0.03;
                let by = -lx * s1 + ly * c1;
                d_b = d_b.min((u - bx).hypot(v - by));
            }

            let thickness = 0.135;
            let edge = 2.2 / s;
            let a_cov = ((thickness - d_a) / edge).clamp(0.0, 1.0);
            let b_cov = ((thickness - d_b) / edge).clamp(0.0, 1.0);

            let mut r = 24.0 + (1.0 - v) * 8.0;
            let mut g = 27.0 + (1.0 - v) * 10.0;
            let mut b = 42.0 + (1.0 - v) * 14.0;

            let color_a = [94.0 + (u + 1.0) * 10.0, 225.0 - (v + 1.0) * 40.0, 245.0];
            let color_b = [255.0, 138.0 - (v + 1.0) * 20.0, 120.0 + (u + 1.0) * 45.0];

            // Interleave over/under based on quadrant so threads visibly weave
            let a_on_top = u * v >= 0.0;
            if a_on_top {
                if b_cov > 0.0 {
                    r = r * (1.0 - b_cov) + color_b[0] * b_cov;
                    g = g * (1.0 - b_cov) + color_b[1] * b_cov;
                    b = b * (1.0 - b_cov) + color_b[2] * b_cov;
                }
                if a_cov > 0.0 {
                    r = r * (1.0 - a_cov) + color_a[0] * a_cov;
                    g = g * (1.0 - a_cov) + color_a[1] * a_cov;
                    b = b * (1.0 - a_cov) + color_a[2] * a_cov;
                }
            } else {
                if a_cov > 0.0 {
                    r = r * (1.0 - a_cov) + color_a[0] * a_cov;
                    g = g * (1.0 - a_cov) + color_a[1] * a_cov;
                    b = b * (1.0 - a_cov) + color_a[2] * a_cov;
                }
                if b_cov > 0.0 {
                    r = r * (1.0 - b_cov) + color_b[0] * b_cov;
                    g = g * (1.0 - b_cov) + color_b[1] * b_cov;
                    b = b * (1.0 - b_cov) + color_b[2] * b_cov;
                }
            }

            rgba.push(r.clamp(0.0, 255.0) as u8);
            rgba.push(g.clamp(0.0, 255.0) as u8);
            rgba.push(b.clamp(0.0, 255.0) as u8);
            rgba.push((bg_alpha * 255.0) as u8);
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a live session D-Bus and StatusNotifier host"]
    fn native_tray_tracks_connection_state() {
        fn property(service: &str, name: &str) -> serde_json::Value {
            let output = std::process::Command::new("busctl")
                .args([
                    "--user",
                    "--json=short",
                    "get-property",
                    service,
                    "/StatusNotifierItem",
                    "org.kde.StatusNotifierItem",
                    name,
                ])
                .output()
                .unwrap();
            assert!(output.status.success());
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["data"].clone()
        }
        let mut state = State {
            enabled: true,
            ..State::default()
        };
        let tray = Tray::new(state).unwrap();
        let list = std::process::Command::new("busctl")
            .args(["--user", "--no-pager", "list"])
            .output()
            .unwrap();
        let names = String::from_utf8(list.stdout).unwrap();
        let prefix = format!("org.kde.StatusNotifierItem-{}-", std::process::id());
        let service = names
            .lines()
            .find_map(|line| {
                line.split_whitespace()
                    .next()
                    .filter(|name| name.starts_with(&prefix))
            })
            .unwrap();
        for connections in [0, 2, 0] {
            state.connections = connections;
            tray.update(state).unwrap();
            let expected = tooltip(state);
            for attempt in 0..40 {
                if property(service, "ToolTip")[3].as_str() == Some(&expected) {
                    break;
                }
                assert!(attempt < 39, "Tray status did not update");
                std::thread::sleep(Duration::from_millis(25));
            }
            let pixmap = property(service, "IconPixmap");
            let bytes = pixmap[0][2].as_array().unwrap();
            let gray = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[1] == pixel[2] && pixel[2] == pixel[3]);
            assert_eq!(gray, connections == 0);
        }
    }

    #[test]
    fn menu_and_connection_status() {
        assert_eq!(menu_action(&MenuId::new("ravel.open")), Some(Action::Open));
        assert_eq!(
            menu_action(&MenuId::new("ravel.sharing")),
            Some(Action::ToggleSharing)
        );
        assert_eq!(menu_action(&MenuId::new("ravel.quit")), Some(Action::Quit));
        assert_eq!(menu_action(&MenuId::new("other")), None);
        assert!(
            tooltip(State {
                enabled: true,
                ..State::default()
            })
            .contains("no active")
        );
        assert!(
            tooltip(State {
                enabled: true,
                connections: 2,
                hidden: false
            })
            .contains("2 connected")
        );
        assert!(status_icon(false).is_ok());
        assert!(status_icon(true).is_ok());
    }
}
