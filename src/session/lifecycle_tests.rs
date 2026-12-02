use super::*;
use crate::{
    geometry::{Side, TransferMode},
    input::TestTrace,
};
use tokio::io::DuplexStream;

struct Session {
    peer: DuplexStream,
    task: tokio::task::JoinHandle<Result<()>>,
    capture: mpsc::Sender<CaptureEvent>,
    trace: Rc<TestTrace>,
    stop: watch::Sender<u64>,
    take_control: watch::Sender<u64>,
    feedback: mpsc::Receiver<Feedback>,
    store: Rc<RefCell<Store>>,
    _directory: tempfile::TempDir,
}
impl Session {
    async fn push_through(&self) {
        self.capture
            .send(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion {
                time: 0,
                dx: 200.,
                dy: 0.,
            })))
            .await
            .unwrap();
    }
    async fn start() -> Self {
        Self::start_with_remote(None).await
    }
    async fn start_with_remote(remote: Option<(Display, Display)>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::load(directory.path()).unwrap();
        let fp = "ab".repeat(32);
        store.trust(fp.clone(), "Test peer".into()).unwrap();
        let (stop, receiver) = watch::channel(0);
        let (take_control, control_rx) = watch::channel(0);
        let (status, mut statuses) = mpsc::channel(16);
        let (feedback_tx, feedback) = mpsc::channel(32);
        let (backend, capture, trace) = Backend::test();
        let (local, mut peer) = tokio::io::duplex(65536);
        let store = Rc::new(RefCell::new(store));
        let signals = Signals {
            stop: receiver,
            stop_request: stop.clone(),
            store: store.clone(),
            fingerprint: fp,
            status,
            feedback: feedback_tx,
            take_control: control_rx,
        };
        let task = tokio::task::spawn_local(run_with_backend(
            local,
            Layout::default(),
            true,
            signals,
            backend,
        ));
        let Message::Ready {
            display,
            desktop,
            layout,
        } = protocol::read(&mut peer).await.unwrap()
        else {
            panic!("Expected Ready");
        };
        let (display, desktop) = remote.unwrap_or((display, desktop));
        protocol::write(
            &mut peer,
            &Message::Ready {
                display,
                desktop,
                layout,
            },
        )
        .await
        .unwrap();
        assert!(statuses.recv().await.unwrap().starts_with("Connected"));
        trace
            .wait_for(|state| state.armed == Some(Side::Right))
            .await;
        Self {
            peer,
            task,
            capture,
            trace,
            stop,
            take_control,
            feedback,
            store,
            _directory: directory,
        }
    }
    async fn hold_inputs(&mut self) {
        protocol::write(&mut self.peer, &Message::Enter([0.2, 0.5]))
            .await
            .unwrap();
        protocol::write(
            &mut self.peer,
            &Message::Input(Input::Key {
                code: 30,
                down: true,
            }),
        )
        .await
        .unwrap();
        protocol::write(
            &mut self.peer,
            &Message::Input(Input::Button {
                code: 0x110,
                down: true,
            }),
        )
        .await
        .unwrap();
        self.trace
            .wait_for(|state| {
                state.injected.contains(&Input::Button {
                    code: 0x110,
                    down: true,
                })
            })
            .await;
        assert_eq!(self.trace.state.borrow().armed, None);
    }
    fn assert_released(trace: &TestTrace) {
        let state = trace.state.borrow();
        assert!(state.closed);
        assert_eq!(state.armed, None);
        assert!(state.injected.contains(&Input::Key {
            code: 30,
            down: false
        }));
        assert!(state.injected.contains(&Input::Button {
            code: 0x110,
            down: false
        }));
    }
}
#[tokio::test]
async fn disconnect_releases_inputs_and_disarms_capture() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session.hold_inputs().await;
            drop(session.peer);
            assert!(session.task.await.unwrap().is_err());
            Session::assert_released(&session.trace);
        })
        .await;
}
#[tokio::test]
async fn stop_releases_inputs_and_disarms_capture() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session.hold_inputs().await;
            session.stop.send_modify(|epoch| *epoch += 1);
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if matches!(
                        protocol::read(&mut session.peer).await.unwrap(),
                        Message::Stop
                    ) {
                        break;
                    }
                }
            })
            .await
            .expect("Stop was not delivered to the peer");
            session.task.await.unwrap().unwrap();
            Session::assert_released(&session.trace);
        })
        .await;
}
#[tokio::test(start_paused = true)]
async fn timeout_releases_held_inputs() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session.hold_inputs().await;
            tokio::time::advance(Duration::from_secs(5)).await;
            let error = session.task.await.unwrap().unwrap_err();
            assert!(error.to_string().contains("Peer timeout"));
            Session::assert_released(&session.trace);
        })
        .await;
}
#[tokio::test]
async fn injection_error_still_releases_all_held_inputs() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session.hold_inputs().await;
            session.trace.state.borrow_mut().fail_next = true;
            protocol::write(
                &mut session.peer,
                &Message::Input(Input::Scroll {
                    axis: 0,
                    value: 120.,
                }),
            )
            .await
            .unwrap();
            let error = session.task.await.unwrap().unwrap_err();
            assert!(error.to_string().contains("Test injection failure"));
            Session::assert_released(&session.trace);
        })
        .await;
}
#[tokio::test]
async fn input_without_enter_is_rejected_without_injection() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            protocol::write(
                &mut session.peer,
                &Message::Input(Input::Key {
                    code: 30,
                    down: true,
                }),
            )
            .await
            .unwrap();
            assert!(session.task.await.unwrap().is_err());
            let state = session.trace.state.borrow();
            assert!(state.closed);
            assert!(
                !state
                    .injected
                    .iter()
                    .any(|event| matches!(event, Input::Key { .. } | Input::Button { .. }))
            );
        })
        .await;
}
#[tokio::test]
async fn malformed_input_releases_held_inputs() {
    use tokio::io::AsyncWriteExt;
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session.hold_inputs().await;
            session
                .peer
                .write_u32(protocol::MAX_FRAME as u32 + 1)
                .await
                .unwrap();
            assert!(session.task.await.unwrap().is_err());
            Session::assert_released(&session.trace);
        })
        .await;
}
#[tokio::test]
async fn captured_motion_and_keyboard_use_the_control_stream() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session
                .capture
                .send(CaptureEvent::Begin {
                    point: [999., 400.],
                })
                .await
                .unwrap();
            session.push_through().await;
            let mut inputs = 0;
            session
                .capture
                .send(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion {
                    time: 0,
                    dx: 100.,
                    dy: 50.,
                })))
                .await
                .unwrap();
            session
                .capture
                .send(CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
                    time: 0,
                    key: 30,
                    state: 1,
                })))
                .await
                .unwrap();
            session
                .capture
                .send(CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
                    time: 1,
                    key: 30,
                    state: 0,
                })))
                .await
                .unwrap();
            while inputs < 4 {
                match protocol::read(&mut session.peer).await.unwrap() {
                    Message::Enter(point) => {
                        assert!(point_valid(point));
                        inputs += 1;
                    }
                    Message::Input(Input::Key {
                        code: 30,
                        down: true,
                    }) => inputs += 1,
                    Message::Input(Input::Key {
                        code: 30,
                        down: false,
                    }) => inputs += 1,
                    Message::Input(Input::Motion { x, y }) => {
                        assert!(point_valid([x, y]));
                        inputs += 1;
                    }
                    Message::Ping { .. } | Message::Pong { .. } => {}
                    _ => panic!("Unexpected capture message"),
                }
            }
            session.stop.send_modify(|epoch| *epoch += 1);
            session.task.await.unwrap().unwrap();
            assert!(session.trace.state.borrow().closed);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn delayed_key_release_repeats_only_when_the_sender_requests_it() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session.hold_inputs().await;
            let down = Input::Key {
                code: 30,
                down: true,
            };
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(
                session
                    .trace
                    .state
                    .borrow()
                    .injected
                    .iter()
                    .filter(|&&e| e == down)
                    .count(),
                1
            );
            protocol::write(&mut session.peer, &Message::Input(down))
                .await
                .unwrap();
            session
                .trace
                .wait_for(|s| s.injected.iter().filter(|&&e| e == down).count() == 2)
                .await;
            let up = Input::Key {
                code: 30,
                down: false,
            };
            protocol::write(&mut session.peer, &Message::Input(up))
                .await
                .unwrap();
            session
                .trace
                .wait_for(|s| s.injected.last() == Some(&up))
                .await;
            session.stop.send_modify(|epoch| *epoch += 1);
            session.task.await.unwrap().unwrap();
            Session::assert_released(&session.trace);
        })
        .await;
}
#[tokio::test]
async fn local_button_requests_control_return_from_peer() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            protocol::write(&mut session.peer, &Message::Enter([0.2, 0.5]))
                .await
                .unwrap();
            while session.feedback.recv().await != Some(Feedback::Controller(Direction::Receiving))
            {
            }
            session.take_control.send_modify(|epoch| *epoch += 1);
            loop {
                match protocol::read(&mut session.peer).await.unwrap() {
                    Message::ReturnControl => break,
                    Message::Ping { .. } | Message::Pong { .. } => {}
                    _ => panic!("Expected control return request"),
                }
            }
            protocol::write(&mut session.peer, &Message::Leave)
                .await
                .unwrap();
            while session.feedback.recv().await != Some(Feedback::Controller(Direction::Local)) {}
            session.stop.send_modify(|epoch| *epoch += 1);
            session.task.await.unwrap().unwrap();
        })
        .await;
}
#[tokio::test]
async fn edge_touch_without_enough_outward_motion_does_not_switch() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session.capture.send(CaptureEvent::Begin { point: [999., 400.] }).await.unwrap();
            session.capture.send(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion {
                time: 0, dx: 20., dy: 0.,
            }))).await.unwrap();
            while !matches!(session.feedback.recv().await, Some(Feedback::Handoff { progress, incoming: false }) if progress > 0.) {}
            assert_eq!(session.trace.state.borrow().armed, Some(Side::Right));
            let premature = tokio::time::timeout(Duration::from_millis(50), async {
                loop {
                    match protocol::read(&mut session.peer).await.unwrap() {
                        Message::Enter(_) => break,
                        Message::Ping { .. } | Message::Pong { .. } => {},
                        _ => panic!("Unexpected session message"),
                    }
                }
            }).await;
            assert!(premature.is_err(), "Edge touch transferred control too early");
            session.capture.send(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion {
                time: 1, dx: 171., dy: 0.,
            }))).await.unwrap();
            session.capture.send(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion {
                time: 2, dx: 1., dy: 0.,
            }))).await.unwrap();
            loop {
                match protocol::read(&mut session.peer).await.unwrap() {
                    Message::Enter(_) => break,
                    Message::Ping { .. } | Message::Pong { .. } => {},
                    _ => panic!("Expected handoff after resistance"),
                }
            }
            session.stop.send_modify(|epoch| *epoch += 1);
            session.task.await.unwrap().unwrap();
        }).await;
}
#[tokio::test]
async fn peer_can_return_control_without_stopping_sharing() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session
                .capture
                .send(CaptureEvent::Begin {
                    point: [999., 400.],
                })
                .await
                .unwrap();
            session.push_through().await;
            loop {
                match protocol::read(&mut session.peer).await.unwrap() {
                    Message::Enter(_) => break,
                    Message::Ping { .. } | Message::Pong { .. } => {}
                    _ => panic!("Expected handoff"),
                }
            }
            protocol::write(&mut session.peer, &Message::ReturnControl)
                .await
                .unwrap();
            loop {
                match protocol::read(&mut session.peer).await.unwrap() {
                    Message::Leave => break,
                    Message::Ping { .. } | Message::Pong { .. } => {}
                    _ => panic!("Expected leave"),
                }
            }
            session
                .trace
                .wait_for(|state| state.armed == Some(Side::Right))
                .await;
            assert!(session.trace.state.borrow().injected.iter().any(|event| {
                matches!(event, Input::Motion { x, y } if (*x - 0.5).abs() < 0.01 && (*y - 0.5).abs() < 0.01)
            }));
            protocol::write(&mut session.peer, &Message::ReturnControl)
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(!session.task.is_finished());
            assert!(!session.trace.state.borrow().closed);
            session.stop.send_modify(|epoch| *epoch += 1);
            session.task.await.unwrap().unwrap();
        })
        .await;
}
#[tokio::test]
async fn only_the_selected_monitor_edge_enters_the_peer() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session
                .capture
                .send(CaptureEvent::Begin {
                    point: [1999., 100.],
                })
                .await
                .unwrap();
            session
                .capture
                .send(CaptureEvent::Begin {
                    point: [999., 400.],
                })
                .await
                .unwrap();
            session.push_through().await;
            let point = loop {
                match protocol::read(&mut session.peer).await.unwrap() {
                    Message::Enter(point) => break point,
                    Message::Ping { .. } | Message::Pong { .. } => {}
                    _ => panic!("Expected entry from selected monitor"),
                }
            };
            assert!((point[1] - 400. / 799.).abs() < 1e-8);
            session.stop.send_modify(|epoch| *epoch += 1);
            session.task.await.unwrap().unwrap();
        })
        .await;
}
#[tokio::test]
async fn remote_motion_can_reach_another_local_monitor_and_return() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let monitor = Display {
                x: 0.,
                y: 0.,
                width: 1000.,
                height: 800.,
                scale: 1.,
            };
            let desktop = Display {
                width: 2000.,
                ..monitor
            };
            let mut session = Session::start_with_remote(Some((monitor, desktop))).await;
            session
                .capture
                .send(CaptureEvent::Begin {
                    point: [999., 400.],
                })
                .await
                .unwrap();
            session.push_through().await;
            let entry = loop {
                match protocol::read(&mut session.peer).await.unwrap() {
                    Message::Enter(point) => break point,
                    Message::Ping { .. } | Message::Pong { .. } => {}
                    _ => panic!("Expected entry"),
                }
            };
            assert!(entry[0] < 0.01);
            session
                .capture
                .send(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion {
                    time: 0,
                    dx: 1200.,
                    dy: 0.,
                })))
                .await
                .unwrap();
            loop {
                match protocol::read(&mut session.peer).await.unwrap() {
                    Message::Input(Input::Motion { x, .. }) => {
                        assert!(x > 0.5);
                        break;
                    }
                    Message::Ping { .. } | Message::Pong { .. } => {}
                    _ => panic!("Expected motion onto another monitor"),
                }
            }
            session
                .capture
                .send(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion {
                    time: 0,
                    dx: -2000.,
                    dy: 0.,
                })))
                .await
                .unwrap();
            loop {
                match protocol::read(&mut session.peer).await.unwrap() {
                    Message::Leave => break,
                    Message::Ping { .. } | Message::Pong { .. } => {}
                    _ => panic!("Expected return from the handoff monitor"),
                }
            }
            session.stop.send_modify(|epoch| *epoch += 1);
            session.task.await.unwrap().unwrap();
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn stalled_display_write_has_a_deadline_and_closes_backend() {
    stalled_display_exchange(false).await;
}
#[tokio::test(start_paused = true)]
async fn stop_interrupts_stalled_display_write_and_closes_backend() {
    stalled_display_exchange(true).await;
}
async fn stalled_display_exchange(stop_requested: bool) {
    tokio::task::LocalSet::new()
        .run_until(async {
            let directory = tempfile::tempdir().unwrap();
            let mut store = Store::load(directory.path()).unwrap();
            let fingerprint = "ab".repeat(32);
            store
                .trust(fingerprint.clone(), "Test peer".into())
                .unwrap();
            let (stop, receiver) = watch::channel(0);
            let (_, control_rx) = watch::channel(0);
            let (status, _) = mpsc::channel(16);
            let (feedback, _) = mpsc::channel(16);
            let signals = Signals {
                stop: receiver,
                stop_request: stop.clone(),
                store: Rc::new(RefCell::new(store)),
                fingerprint,
                status,
                feedback,
                take_control: control_rx,
            };
            // The peer neither reads nor writes. The first frame cannot fit.
            let (stream, _peer) = tokio::io::duplex(1);
            let (backend, _capture, trace) = Backend::test();
            let mut task = tokio::task::spawn_local(run_with_backend(
                stream,
                Layout::default(),
                true,
                signals,
                backend,
            ));
            tokio::task::yield_now().await;
            if stop_requested {
                stop.send_modify(|epoch| *epoch += 1);
            } else {
                tokio::time::advance(Duration::from_secs(6)).await;
            }
            let joined = tokio::time::timeout(Duration::from_secs(1), &mut task).await;
            if joined.is_err() {
                task.abort();
                panic!("Display write remained stuck after timeout or stop");
            }
            let result = joined.unwrap().unwrap();
            if stop_requested {
                assert!(result.is_ok());
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("Display exchange timed out")
                );
            }
            assert!(trace.state.borrow().closed);
            assert_eq!(trace.state.borrow().armed, None);
        })
        .await;
}

#[tokio::test]
async fn revoked_peer_cannot_inject_another_event_and_held_inputs_are_released() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session.hold_inputs().await;
            session.store.borrow_mut().revoke(&"ab".repeat(32)).unwrap();
            protocol::write(
                &mut session.peer,
                &Message::Input(Input::Key {
                    code: 31,
                    down: true,
                }),
            )
            .await
            .unwrap();
            let error = session.task.await.unwrap().unwrap_err();
            assert!(error.to_string().contains("Peer trust revoked"));
            Session::assert_released(&session.trace);
            assert!(
                !session.trace.state.borrow().injected.contains(&Input::Key {
                    code: 31,
                    down: true
                })
            );
        })
        .await;
}

#[tokio::test]
async fn leave_releases_inputs_and_restores_local_capture() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut session = Session::start().await;
            session.hold_inputs().await;
            protocol::write(&mut session.peer, &Message::Leave)
                .await
                .unwrap();
            session
                .trace
                .wait_for(|state| state.armed == Some(Side::Right))
                .await;
            assert!(session.trace.state.borrow().injected.contains(&Input::Key {
                code: 30,
                down: false
            }));
            assert!(
                session
                    .trace
                    .state
                    .borrow()
                    .injected
                    .contains(&Input::Button {
                        code: 0x110,
                        down: false
                    })
            );
            session.stop.send_modify(|epoch| *epoch += 1);
            session.task.await.unwrap().unwrap();
        })
        .await;
}

#[tokio::test]
async fn hub_supports_multiple_peers_and_live_layout_updates() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let directory = tempfile::tempdir().unwrap();
            let mut store = Store::load(directory.path()).unwrap();
            let fp_a = "aa".repeat(32);
            let fp_b = "bb".repeat(32);
            store.trust(fp_a.clone(), "Peer A".into()).unwrap();
            store.trust(fp_b.clone(), "Peer B".into()).unwrap();
            store
                .set_layout(
                    &fp_a,
                    Layout {
                        side: Side::Left,
                        alignment: 0.0,
                        ..Default::default()
                    },
                )
                .unwrap();
            store
                .set_layout(
                    &fp_b,
                    Layout {
                        side: Side::Right,
                        alignment: 0.0,
                        ..Default::default()
                    },
                )
                .unwrap();

            let store = Rc::new(RefCell::new(store));
            let (stop, stop_rx) = watch::channel(0);
            let (_take_tx, take_rx) = watch::channel(0);
            let (status_tx, _status_rx) = mpsc::channel(32);
            let (feedback_tx, _feedback_rx) = mpsc::channel(32);
            let (conns_tx, mut conns_rx) = mpsc::channel(32);
            let (monitors_tx, _monitors_rx) = mpsc::channel(16);
            let (trusted_tx, _trusted_rx) = mpsc::channel(16);
            let (cmd_tx, cmd_rx) = mpsc::channel(32);
            let (backend, capture, trace) = Backend::test();

            let hub_task = tokio::task::spawn_local(run_hub_with_backend(
                cmd_rx,
                HubSignals {
                    stop: stop_rx,
                    stop_request: stop.clone(),
                    take_control: take_rx,
                    store: store.clone(),
                    status: status_tx,
                    feedback: feedback_tx,
                    connections: conns_tx,
                    monitors: monitors_tx,
                    trusted_changed: trusted_tx,
                },
                backend,
            ));

            let (local_a, mut peer_a) = tokio::io::duplex(65536);
            let (local_b, mut peer_b) = tokio::io::duplex(65536);

            cmd_tx
                .send(HubCommand::Attach {
                    stream: Box::new(local_a),
                    fingerprint: fp_a.clone(),
                    initiator: true,
                })
                .await
                .unwrap();
            let Message::Ready {
                display,
                desktop,
                layout,
            } = protocol::read(&mut peer_a).await.unwrap()
            else {
                panic!("Expected Ready from A");
            };
            protocol::write(
                &mut peer_a,
                &Message::Ready {
                    display,
                    desktop,
                    layout: layout.reciprocal(),
                },
            )
            .await
            .unwrap();

            cmd_tx
                .send(HubCommand::Attach {
                    stream: Box::new(local_b),
                    fingerprint: fp_b.clone(),
                    initiator: true,
                })
                .await
                .unwrap();
            let Message::Ready {
                display,
                desktop,
                layout,
            } = protocol::read(&mut peer_b).await.unwrap()
            else {
                panic!("Expected Ready from B");
            };
            protocol::write(
                &mut peer_b,
                &Message::Ready {
                    display,
                    desktop,
                    layout: layout.reciprocal(),
                },
            )
            .await
            .unwrap();

            trace
                .wait_for(|s| {
                    s.armed_sides.contains(&Side::Left) && s.armed_sides.contains(&Side::Right)
                })
                .await;

            tokio::time::timeout(Duration::from_secs(2), async {
                while let Some(conns) = conns_rx.recv().await {
                    if conns.len() == 2 {
                        break;
                    }
                }
            })
            .await
            .unwrap();

            let read_non_ping = async |peer: &mut DuplexStream| loop {
                let m = protocol::read(peer).await.unwrap();
                if !matches!(m, Message::Ping { .. } | Message::Pong { .. }) {
                    return m;
                }
            };

            cmd_tx
                .send(HubCommand::UpdateLayout {
                    fingerprint: fp_b.clone(),
                    layout: Layout {
                        side: Side::Top,
                        alignment: 0.25,
                        transfer: TransferMode::SendOnly,
                    },
                })
                .await
                .unwrap();
            let msg = read_non_ping(&mut peer_b).await;
            assert!(matches!(
                msg,
                Message::Layout(Layout {
                    side: Side::Bottom,
                    alignment,
                    transfer: TransferMode::ReceiveOnly,
                }) if (alignment + 0.25).abs() < 1e-6
            ));
            trace
                .wait_for(|s| {
                    s.armed_sides.contains(&Side::Left) && s.armed_sides.contains(&Side::Top)
                })
                .await;

            capture
                .send(CaptureEvent::Begin { point: [0., 400.] })
                .await
                .unwrap();
            capture
                .send(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion {
                    time: 0,
                    dx: -200.,
                    dy: 0.,
                })))
                .await
                .unwrap();
            assert!(matches!(
                read_non_ping(&mut peer_a).await,
                Message::Enter(_)
            ));

            cmd_tx.send(HubCommand::Disconnect(fp_a)).await.unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                while let Some(conns) = conns_rx.recv().await {
                    if conns.len() == 1 && conns[0].fingerprint == fp_b {
                        break;
                    }
                }
            })
            .await
            .unwrap();

            drop(cmd_tx);
            stop.send_modify(|e| *e += 1);
            hub_task.await.unwrap().unwrap();
        })
        .await;
}

async fn check_single_peer_transfer(mode: TransferMode) {
    tokio::task::LocalSet::new().run_until(async {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::load(directory.path()).unwrap();
        let fp = "cd".repeat(32);
        store.trust(fp.clone(), "Single peer".into()).unwrap();
        store.set_layout(&fp, Layout { transfer: mode, ..Default::default() }).unwrap();
        let (stop, stop_rx) = watch::channel(0);
        let (_take, take_rx) = watch::channel(0);
        let (status, _statuses) = mpsc::channel(32);
        let (feedback, _feedbacks) = mpsc::channel(32);
        let (connections, mut connection_events) = mpsc::channel(32);
        let (monitors, _monitors) = mpsc::channel(16);
        let (trusted_changed, _trusted) = mpsc::channel(16);
        let (commands, command_rx) = mpsc::channel(32);
        let (backend, capture, trace) = Backend::test();
        let hub = tokio::task::spawn_local(run_hub_with_backend(command_rx, HubSignals {
            stop: stop_rx, stop_request: stop.clone(), take_control: take_rx,
            store: Rc::new(RefCell::new(store)), status, feedback, connections,
            monitors, trusted_changed,
        }, backend));
        let (local, mut remote) = tokio::io::duplex(65536);
        commands.send(HubCommand::Attach { stream: Box::new(local), fingerprint: fp, initiator: true }).await.unwrap();
        let Message::Ready { display, desktop, layout } = protocol::read(&mut remote).await.unwrap() else { panic!("Expected Ready"); };
        protocol::write(&mut remote, &Message::Ready { display, desktop, layout: layout.reciprocal() }).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if connection_events.recv().await.unwrap().len() == 1 { break; }
            }
        }).await.unwrap();
        assert!(!trace.state.borrow().closed, "Connected peer has no input backend: handshake completion closed capture before the peer was installed");
        if mode.can_send() {
        trace.wait_for(|state| state.armed == Some(Side::Right)).await;
        capture.send(CaptureEvent::Begin { point: [999., 400.] }).await.unwrap();
        capture.send(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion { time: 0, dx: 200., dy: 0. }))).await.unwrap();
        capture.send(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion { time: 1, dx: 10., dy: 0. }))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut entered = false;
            loop {
                match protocol::read(&mut remote).await.unwrap() {
                    Message::Enter(_) => entered = true,
                    Message::Input(Input::Motion { .. }) => { assert!(entered); break; }
                    Message::Ping { .. } | Message::Pong { .. } => {},
                    _ => panic!("Expected transferred mouse motion"),
                }
            }
        }).await.expect("Connected peer never received mouse motion");
        if mode.can_receive() {
            protocol::write(&mut remote, &Message::ReturnControl).await.unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let peers = connection_events.recv().await.unwrap();
                    if peers.first().is_some_and(|p| p.controller == Direction::Local) { break; }
                }
            }).await.unwrap();
        }
        } else {
            assert!(trace.state.borrow().armed_sides.is_empty());
            capture.send(CaptureEvent::Begin { point: [999., 400.] }).await.unwrap();
            capture.send(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion { time: 0, dx: 100., dy: 0. }))).await.unwrap();
            let switched = tokio::time::timeout(Duration::from_millis(50), async {
                loop {
                    if matches!(protocol::read(&mut remote).await.unwrap(), Message::Enter(_)) { break; }
                }
            }).await;
            assert!(switched.is_err(), "Receive-only peer must not transfer local mouse input");
        }
        let received = Input::Motion { x: 0.75, y: 0.6 };
        protocol::write(&mut remote, &Message::Enter([0.75, 0.6])).await.unwrap();
        if mode.can_receive() {
            trace.wait_for(|state| state.injected.contains(&received)).await;
            let down = Input::Key { code: 57, down: true };
            protocol::write(&mut remote, &Message::Input(down)).await.unwrap();
            trace.wait_for(|s| s.injected.contains(&down)).await;
            tokio::time::sleep(Duration::from_millis(600)).await;
            assert_eq!(trace.state.borrow().injected.iter().filter(|&&e| e == down).count(), 1);
            protocol::write(&mut remote, &Message::Input(down)).await.unwrap();
            trace.wait_for(|s| s.injected.iter().filter(|&&e| e == down).count() == 2).await;
            let up = Input::Key { code: 57, down: false };
            protocol::write(&mut remote, &Message::Input(up)).await.unwrap();
            trace.wait_for(|s| s.injected.last() == Some(&up)).await;
        } else {
            trace.wait_for(|state| state.closed).await;
            assert!(!trace.state.borrow().injected.contains(&received), "Send-only peer accepted remote mouse movement");
        }
        commands.send(HubCommand::Shutdown).await.unwrap();
        hub.await.unwrap().unwrap();
        assert!(trace.state.borrow().closed);
    }).await;
}

#[tokio::test]
async fn single_peer_hub_keeps_capture_alive_and_transfers_motion() {
    check_single_peer_transfer(TransferMode::Both).await;
}

#[tokio::test]
async fn single_peer_send_only_transfers_motion_and_rejects_remote_control() {
    check_single_peer_transfer(TransferMode::SendOnly).await;
}

#[tokio::test]
async fn single_peer_receive_only_does_not_capture_and_accepts_remote_motion() {
    check_single_peer_transfer(TransferMode::ReceiveOnly).await;
}

#[tokio::test]
async fn clipboard_hub_requires_mutual_opt_in_and_stops_on_disable_and_disconnect() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let directory = tempfile::tempdir().unwrap();
            let fp = "cd".repeat(32);
            let mut store = Store::load(directory.path()).unwrap();
            store.trust(fp.clone(), "Clipboard peer".into()).unwrap();
            let other_fp = "ef".repeat(32);
            store
                .trust(other_fp.clone(), "Unselected peer".into())
                .unwrap();
            store
                .set_layout(
                    &other_fp,
                    Layout {
                        side: Side::Left,
                        ..Layout::default()
                    },
                )
                .unwrap();
            let store = Rc::new(RefCell::new(store));
            let (stop, stop_rx) = watch::channel(0);
            let (_take, take_control) = watch::channel(0);
            let (status, _statuses) = mpsc::channel(64);
            let (feedback, _feedbacks) = mpsc::channel(64);
            let (connections, mut connection_events) = mpsc::channel(32);
            let (monitors, _monitors) = mpsc::channel(16);
            let (trusted_changed, _trusted) = mpsc::channel(16);
            let (commands, command_rx) = mpsc::channel(32);
            let (backend, _capture, _trace) = Backend::test();
            let (clipboard, state) = crate::clipboard::Service::test();
            state.lock().unwrap().text = "preexisting private copy".into();
            let hub = tokio::task::spawn_local(run_hub_inner(
                command_rx,
                HubSignals {
                    stop: stop_rx,
                    stop_request: stop,
                    take_control,
                    store: store.clone(),
                    status,
                    feedback,
                    connections,
                    monitors,
                    trusted_changed,
                },
                Some(backend),
                clipboard,
            ));
            let (local, mut remote) = tokio::io::duplex(262144);
            commands
                .send(HubCommand::Attach {
                    stream: Box::new(local),
                    fingerprint: fp.clone(),
                    initiator: true,
                })
                .await
                .unwrap();
            let Message::Ready {
                display,
                desktop,
                layout,
            } = protocol::read(&mut remote).await.unwrap()
            else {
                panic!("Expected Ready");
            };
            protocol::write(
                &mut remote,
                &Message::Ready {
                    display,
                    desktop,
                    layout,
                },
            )
            .await
            .unwrap();
            while connection_events.recv().await.unwrap().is_empty() {}
            let (other_local, mut other_remote) = tokio::io::duplex(65536);
            commands
                .send(HubCommand::Attach {
                    stream: Box::new(other_local),
                    fingerprint: other_fp,
                    initiator: true,
                })
                .await
                .unwrap();
            let Message::Ready {
                display,
                desktop,
                layout,
            } = protocol::read(&mut other_remote).await.unwrap()
            else {
                panic!("Expected Ready");
            };
            protocol::write(
                &mut other_remote,
                &Message::Ready {
                    display,
                    desktop,
                    layout,
                },
            )
            .await
            .unwrap();
            while connection_events.recv().await.unwrap().len() != 2 {}
            protocol::write(&mut other_remote, &Message::ClipboardEnabled(true))
                .await
                .unwrap();
            protocol::write(
                &mut other_remote,
                &Message::ClipboardText("unselected peer text".into()),
            )
            .await
            .unwrap();
            protocol::write(&mut remote, &Message::ClipboardEnabled(true))
                .await
                .unwrap();
            protocol::write(&mut remote, &Message::ClipboardText("refused".into()))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(
                state.lock().unwrap().reads,
                0,
                "default-off must not read clipboard"
            );
            assert!(state.lock().unwrap().writes.is_empty());

            protocol::write(&mut remote, &Message::ClipboardEnabled(false))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            store.borrow_mut().set_clipboard_sync(&fp, true).unwrap();
            commands.send(HubCommand::RefreshClipboard).await.unwrap();
            loop {
                if matches!(
                    protocol::read(&mut remote).await.unwrap(),
                    Message::ClipboardEnabled(true)
                ) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(
                state.lock().unwrap().reads,
                0,
                "remote opt-out must prevent clipboard reads"
            );
            protocol::write(
                &mut remote,
                &Message::ClipboardText("remote opted out".into()),
            )
            .await
            .unwrap();
            protocol::write(&mut remote, &Message::ClipboardEnabled(true))
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                while state.lock().unwrap().reads == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            state.lock().unwrap().text = "new local copy 🦀".into();
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    match protocol::read(&mut remote).await.unwrap() {
                        Message::ClipboardText(text) => {
                            assert_eq!(text, "new local copy 🦀");
                            break;
                        }
                        Message::Ping { .. } | Message::Pong { .. } => {}
                        _ => panic!("Unexpected frame"),
                    }
                }
            })
            .await
            .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(300), async {
                    loop {
                        if matches!(
                            protocol::read(&mut other_remote).await.unwrap(),
                            Message::ClipboardText(_)
                        ) {
                            break;
                        }
                    }
                })
                .await
                .is_err(),
                "Text reached an unselected trusted peer"
            );
            protocol::write(&mut remote, &Message::ClipboardText("remote copy".into()))
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                while state.lock().unwrap().writes.is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(state.lock().unwrap().text, "remote copy");
            // Two immediately consecutive inbound copies cannot both overwrite the OS clipboard.
            protocol::write(&mut remote, &Message::ClipboardText("rate limited".into()))
                .await
                .unwrap();
            let until = tokio::time::Instant::now() + Duration::from_millis(700);
            while let Ok(Ok(message)) =
                tokio::time::timeout_at(until, protocol::read(&mut remote)).await
            {
                assert!(
                    !matches!(message, Message::ClipboardText(_)),
                    "received text echoed back"
                );
            }
            assert_eq!(state.lock().unwrap().writes, ["remote copy"]);

            store.borrow_mut().set_clipboard_sync(&fp, false).unwrap();
            commands.send(HubCommand::RefreshClipboard).await.unwrap();
            loop {
                if matches!(
                    protocol::read(&mut remote).await.unwrap(),
                    Message::ClipboardEnabled(false)
                ) {
                    break;
                }
            }
            protocol::write(&mut remote, &Message::ClipboardText("disabled".into()))
                .await
                .unwrap();
            state.lock().unwrap().text = "must stay local".into();
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(state.lock().unwrap().writes, ["remote copy"]);
            commands
                .send(HubCommand::Disconnect(fp.clone()))
                .await
                .unwrap();
            while connection_events
                .recv()
                .await
                .unwrap()
                .iter()
                .any(|peer| peer.fingerprint == fp)
            {}
            let reads = state.lock().unwrap().reads;
            state.lock().unwrap().text = "disconnected".into();
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(state.lock().unwrap().reads, reads);
            commands.send(HubCommand::Shutdown).await.unwrap();
            hub.await.unwrap().unwrap();
            let saved = std::fs::read_to_string(directory.path().join("peers.json")).unwrap();
            for content in [
                "preexisting private copy",
                "new local copy",
                "remote copy",
                "disabled",
                "must stay local",
            ] {
                assert!(!saved.contains(content));
            }
        })
        .await;
}
