use crate::geometry::{Display, Layout};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const VERSION: u16 = 8;
pub const MAX_CONTROL_FRAME: usize = 4096;
pub const MAX_CLIPBOARD_TEXT: usize = 16 * 1024;
// JSON escapes a UTF-8 byte into at most six bytes (e.g. a control character).
pub const MAX_FRAME: usize = MAX_CLIPBOARD_TEXT * 6 + 128;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Message {
    Hello {
        version: u16,
        name: String,
        pairing: bool,
    },
    PairDeadline {
        remaining_secs: u16,
    },
    Pake(Vec<u8>),
    Tag(Vec<u8>),
    Approved,
    Ready {
        display: Display,
        desktop: Display,
        layout: Layout,
    },
    Layout(Layout),
    ClipboardEnabled(bool),
    ClipboardText(String),
    Enter([f64; 2]),
    Input(Input),
    Leave,
    ReturnControl,
    Ping {
        id: u64,
    },
    Pong {
        id: u64,
    },
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Input {
    Motion {
        x: f64,
        y: f64,
    },
    Key {
        code: u32,
        down: bool,
    },
    Button {
        code: u32,
        down: bool,
    },
    Scroll {
        axis: u8,
        value: f64,
    },
    Modifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
}

pub fn point_valid(p: [f64; 2]) -> bool {
    p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
}
impl Input {
    pub fn validate(self) -> Result<Self> {
        let valid = match self {
            Self::Motion { x, y } => point_valid([x, y]),
            Self::Key { code, .. } => {
                (1..=255).contains(&code) && input_event::scancode::Linux::try_from(code).is_ok()
            }
            Self::Button { code, .. } => (0x110..=0x114).contains(&code),
            Self::Scroll { axis, value } => axis <= 1 && value.is_finite() && value.abs() <= 12000.,
            Self::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } => (depressed | latched | locked) <= 255 && group <= 3,
        };
        ensure!(valid, "Invalid input event");
        Ok(self)
    }
}

pub fn validate_clipboard(text: &str) -> Result<()> {
    ensure!(
        text.len() <= MAX_CLIPBOARD_TEXT && !text.contains('\0'),
        "Invalid clipboard text"
    );
    Ok(())
}
fn validate(message: &Message, encoded_len: usize) -> Result<()> {
    match message {
        Message::ClipboardText(text) => validate_clipboard(text)?,
        _ => ensure!(
            encoded_len <= MAX_CONTROL_FRAME,
            "Control message exceeds frame limit"
        ),
    }
    ensure!(encoded_len <= MAX_FRAME, "Message exceeds frame limit");
    Ok(())
}

pub async fn read<R: AsyncRead + Unpin>(r: &mut R) -> Result<Message> {
    let len = r.read_u32().await? as usize;
    ensure!(len > 0 && len <= MAX_FRAME, "Invalid frame length");
    let mut bytes = vec![0; len];
    r.read_exact(&mut bytes).await?;
    let message: Message = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("Malformed protocol message"))?;
    validate(&message, len)?;
    Ok(message)
}
pub async fn write<W: AsyncWrite + Unpin>(w: &mut W, message: &Message) -> Result<()> {
    let bytes = serde_json::to_vec(message)?;
    validate(message, bytes.len())?;
    w.write_u32(bytes.len() as u32).await?;
    w.write_all(&bytes).await?;
    w.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn oversized_length_rejected_before_body_read() {
        let mut input = &b"\xff\xff\xff\xff"[..];
        assert!(read(&mut input).await.is_err());
        let mut input = &b"\0\0\0\0"[..];
        assert!(read(&mut input).await.is_err());
    }
    #[tokio::test]
    async fn malformed_and_unknown_fields_rejected() {
        for data in [
            b"{}".as_slice(),
            br#"{"Hello":{"version":1,"name":"x","pairing":false,"extra":true}}"#,
        ] {
            let mut frame = (data.len() as u32).to_be_bytes().to_vec();
            frame.extend_from_slice(data);
            assert!(read(&mut frame.as_slice()).await.is_err());
        }
    }
    #[tokio::test]
    async fn layout_message_roundtrips_and_version_is_bumped() {
        use crate::geometry::Side;
        let layout = Layout {
            side: Side::Top,
            alignment: -0.25,
            ..Default::default()
        };
        let mut buf = Vec::new();
        write(&mut buf, &Message::Layout(layout)).await.unwrap();
        let Message::Layout(read_back) = read(&mut buf.as_slice()).await.unwrap() else {
            panic!("expected Layout");
        };
        assert_eq!(read_back, layout);
        assert_eq!(VERSION, 8);
    }
    #[tokio::test]
    async fn latency_probe_messages_roundtrip() {
        for (message, expect_pong) in [
            (Message::Ping { id: 42 }, false),
            (Message::Pong { id: 42 }, true),
        ] {
            let mut bytes = Vec::new();
            write(&mut bytes, &message).await.unwrap();
            let decoded = read(&mut bytes.as_slice()).await.unwrap();
            assert!(matches!(
                (decoded, expect_pong),
                (Message::Ping { id: 42 }, false) | (Message::Pong { id: 42 }, true)
            ));
        }
    }
    #[tokio::test]
    async fn clipboard_limit_counts_utf8_bytes_and_json_escapes_roundtrip() {
        for text in [
            "Unicode 🦀\n".to_owned(),
            "\u{1}".repeat(MAX_CLIPBOARD_TEXT),
            String::new(),
        ] {
            let mut bytes = Vec::new();
            write(&mut bytes, &Message::ClipboardText(text.clone()))
                .await
                .unwrap();
            assert!(
                matches!(read(&mut bytes.as_slice()).await.unwrap(), Message::ClipboardText(value) if value == text)
            );
        }
        for text in [
            "x".repeat(MAX_CLIPBOARD_TEXT + 1),
            "🦀".repeat(MAX_CLIPBOARD_TEXT / 4 + 1),
            "bad\0text".into(),
        ] {
            assert!(
                write(&mut Vec::new(), &Message::ClipboardText(text.clone()))
                    .await
                    .is_err()
            );
            let data = serde_json::to_vec(&Message::ClipboardText(text)).unwrap();
            let mut frame = (data.len() as u32).to_be_bytes().to_vec();
            frame.extend(data);
            assert!(read(&mut frame.as_slice()).await.is_err());
        }
        let oversized_control = Message::Hello {
            version: VERSION,
            name: "x".repeat(MAX_CONTROL_FRAME),
            pairing: false,
        };
        assert!(write(&mut Vec::new(), &oversized_control).await.is_err());
    }

    #[test]
    fn rejects_invalid_input() {
        assert!(Input::Motion { x: f64::NAN, y: 0. }.validate().is_err());
        assert!(Input::Motion { x: 1.1, y: 0. }.validate().is_err());
        assert!(
            Input::Key {
                code: 0,
                down: true
            }
            .validate()
            .is_err()
        );
        assert!(
            Input::Button {
                code: 999,
                down: true
            }
            .validate()
            .is_err()
        );
        assert!(Input::Scroll { axis: 2, value: 1. }.validate().is_err());
        assert!(
            Input::Key {
                code: 30,
                down: true
            }
            .validate()
            .is_ok()
        );
    }
}
