use std::io::{self, Read, Write};

use bincode::config::{Configuration, Limit};
use ratatui::crossterm::event::{Event, KeyEvent};

use crate::keys::ClientKeys;
use serde::{Serialize, de::DeserializeOwned};

// Bumped only when the wire format changes, never for ordinary releases. The socket directory
// carries this number, so a client can only reach a server it is able to speak to, and rebuilding
// Shunt keeps working against a running server for as long as the messages below hold still.
pub(crate) const CONTRACT_VERSION: u32 = 3;

const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

const fn config()
-> Configuration<bincode::config::LittleEndian, bincode::config::Varint, Limit<MAX_FRAME_BYTES>> {
    bincode::config::standard().with_limit::<MAX_FRAME_BYTES>()
}

/// What the client's own terminal can do. The server renders, so it has no terminal of its own to
/// interrogate and depends on the attaching client to report this.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
pub(crate) struct ClientCapabilities {
    pub(crate) kitty_graphics: bool,
    pub(crate) font_width: u16,
    pub(crate) font_height: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
pub(crate) struct ClientViewport {
    pub(crate) columns: u16,
    pub(crate) rows: u16,
}

#[derive(Debug, Serialize, serde::Deserialize)]
pub(crate) enum ClientMessage {
    Attach {
        contract: u32,
        viewport: ClientViewport,
        capabilities: ClientCapabilities,
    },
    /// Terminal events forwarded verbatim. Keys, mouse, paste, resize, and focus all ride here, and
    /// the server decides what they mean so keybindings stay with the code that renders them.
    Input(Event),
    /// The key pressed after the client's prefix. The client resolves only the commands it must own
    /// to stay escapable, and hands the rest here so the prefix table lives beside the render code.
    PrefixKey(KeyEvent),
    Detach,
    Shutdown,
}

#[derive(Debug, Serialize, serde::Deserialize)]
pub(crate) enum ServerMessage {
    Attached {
        server_version: String,
        /// The prefix and the keys the client resolves itself, so that configuration is read in one
        /// place and the two processes cannot disagree about it.
        keys: ClientKeys,
    },
    Rejected(String),
    /// Rendered bytes for the client to copy to its stdout.
    Output(Vec<u8>),
    Detached,
    ServerExiting,
}

fn oversized_frame() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "protocol frame is too large")
}

pub(crate) fn write_message<T: Serialize>(writer: &mut impl Write, message: &T) -> io::Result<()> {
    let payload = bincode::serde::encode_to_vec(message, config()).map_err(io::Error::other)?;
    let length = u32::try_from(payload.len()).map_err(|_| oversized_frame())?;
    writer.write_all(&length.to_le_bytes())?;
    writer.write_all(&payload)?;
    writer.flush()
}

pub(crate) fn read_message<T: DeserializeOwned>(reader: &mut impl Read) -> io::Result<T> {
    let mut length = [0_u8; 4];
    reader.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_FRAME_BYTES {
        return Err(oversized_frame());
    }
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload)?;
    let (message, _) =
        bincode::serde::decode_from_slice(&payload, config()).map_err(io::Error::other)?;
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    #[test]
    fn framed_messages_round_trip_back_to_back() {
        let mut wire = Vec::new();
        write_message(
            &mut wire,
            &ClientMessage::Attach {
                contract: CONTRACT_VERSION,
                viewport: ClientViewport {
                    columns: 120,
                    rows: 40,
                },
                capabilities: ClientCapabilities {
                    kitty_graphics: true,
                    font_width: 9,
                    font_height: 18,
                },
            },
        )
        .expect("write attach");
        write_message(&mut wire, &ClientMessage::Detach).expect("write detach");

        let mut reader = wire.as_slice();
        let ClientMessage::Attach {
            contract,
            viewport,
            capabilities,
        } = read_message::<ClientMessage>(&mut reader).expect("read attach")
        else {
            panic!("expected attach");
        };
        assert_eq!(contract, CONTRACT_VERSION);
        assert_eq!(viewport.columns, 120);
        assert_eq!(capabilities.font_height, 18);
        assert!(matches!(
            read_message::<ClientMessage>(&mut reader).expect("read detach"),
            ClientMessage::Detach
        ));
    }

    // Keys are the fiddliest part of the wire format, so lean on crossterm's own derives rather
    // than hand-encoding KeyCode.
    #[test]
    fn modified_key_events_survive_the_wire() {
        let key = KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        let mut wire = Vec::new();
        write_message(&mut wire, &ClientMessage::Input(Event::Key(key))).expect("write key");

        let decoded = read_message::<ClientMessage>(&mut wire.as_slice()).expect("read key");
        assert!(matches!(decoded, ClientMessage::Input(Event::Key(seen)) if seen == key));
    }

    #[test]
    fn an_oversized_length_prefix_is_refused_before_allocating() {
        let mut wire = u32::MAX.to_le_bytes().to_vec();
        wire.extend_from_slice(b"payload");

        let error = read_message::<ServerMessage>(&mut wire.as_slice())
            .expect_err("oversized frame must fail");

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_truncated_frame_reports_unexpected_eof() {
        let mut wire = Vec::new();
        write_message(&mut wire, &ServerMessage::Output(vec![1, 2, 3])).expect("write output");
        wire.truncate(wire.len() - 1);

        let error =
            read_message::<ServerMessage>(&mut wire.as_slice()).expect_err("truncated frame");

        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }
}
