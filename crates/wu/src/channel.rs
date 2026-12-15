use std::{
    io::{Read, Write},
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::registry::{Route, route};

pub(crate) const VERSION: u8 = 1;
pub(crate) const MAX_FRAME_BYTES: usize = 1024 * 1024;
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

pub(crate) type Scope = (u64, u64, u64);

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Envelope {
    version: u8,
    workspace: u64,
    generation: u64,
    revision: u64,
    pub(crate) message: Message,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum Message {
    Hello(Hello),
    Mutation(AboutView),
    Command(AboutView),
    Ack(Ack),
    Failure(Failure),
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hello {
    pub(crate) feature: Feature,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Feature {
    About,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct AboutView {
    pub(crate) headline: String,
    pub(crate) version: String,
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "deserialize_commit"
    )]
    pub(crate) commit: Option<String>,
    pub(crate) icon_id: AboutIcon,
}

fn deserialize_commit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AboutIcon {
    Wu,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ack {
    pub(crate) for_message: AckFor,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AckFor {
    Hello,
    Mutation,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Failure {
    pub(crate) reason: FailureReason,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailureReason {
    Unsupported,
    RenderFailed,
}

impl Envelope {
    pub(crate) fn new((workspace, generation, revision): Scope, message: Message) -> Self {
        Self {
            version: VERSION,
            workspace,
            generation,
            revision,
            message,
        }
    }

    pub(crate) fn scope(&self) -> Scope {
        (self.workspace, self.generation, self.revision)
    }

    fn validate_wire(&self) -> Result<()> {
        ensure!(self.version == VERSION, "Unsupported channel version");
        ensure!(
            [self.workspace, self.generation, self.revision]
                .into_iter()
                .all(|number| number <= MAX_SAFE_INTEGER),
            "Channel scope exceeds the safe integer range"
        );
        if let Message::Mutation(view) | Message::Command(view) = &self.message {
            for text in [&view.headline, &view.version] {
                ensure!(
                    (1..=128).contains(&text.len())
                        && text
                            .bytes()
                            .all(|byte| byte.is_ascii_graphic() || byte == b' '),
                    "Invalid About headline or version text"
                );
            }
            if let Some(commit) = &view.commit {
                ensure!(
                    (1..=64).contains(&commit.len())
                        && commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
                    "Invalid About commit text"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn validate_for_worker(
        &self,
        scope: Scope,
        enabled: bool,
        compatible: bool,
    ) -> Result<()> {
        self.validate_wire()
            .and_then(|()| {
                ensure!(self.scope() == scope, "Unexpected channel scope");
                ensure!(
                    route("about", enabled, compatible) == Route::Experimental,
                    "About channel is disabled"
                );
                ensure!(
                    !matches!(&self.message, Message::Command(_)),
                    "Worker lacks permission to send commands"
                );
                Ok(())
            })
            .with_context(|| scope_context(scope))
    }
}

fn scope_context((workspace, generation, revision): Scope) -> String {
    format!("About channel workspace {workspace}, generation {generation}, revision {revision}")
}

fn decode(frame: &[u8]) -> Result<Envelope> {
    ensure!(
        (1..=MAX_FRAME_BYTES).contains(&frame.len()),
        "Invalid channel frame length"
    );
    // Serde also accepts positional arrays for structs. The wire schema uses objects only.
    let mut in_string = false;
    let mut escaped = false;
    for &byte in frame {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if in_string => escaped = true,
            b'"' => in_string = !in_string,
            b'[' if !in_string => anyhow::bail!("Invalid channel envelope"),
            _ => {}
        }
    }
    let envelope: Envelope =
        serde_json::from_slice(frame).map_err(|_| anyhow::anyhow!("Invalid channel envelope"))?;
    envelope.validate_wire()?;
    Ok(envelope)
}

pub(crate) fn validate(frame: &[u8], scope: Scope) -> Result<()> {
    decode(frame)
        .with_context(|| scope_context(scope))?
        .validate_for_worker(scope, true, true)
}

pub(crate) fn read_frame(reader: &mut impl Read) -> Result<Envelope> {
    let mut prefix = [0; 4];
    reader
        .read_exact(&mut prefix)
        .context("About peer unavailable while reading frame length")?;
    let length = u32::from_be_bytes(prefix) as usize;
    ensure!(
        (1..=MAX_FRAME_BYTES).contains(&length),
        "Invalid channel frame length"
    );
    let mut frame = vec![0; length];
    reader
        .read_exact(&mut frame)
        .context("About peer unavailable while reading frame body")?;
    decode(&frame)
}

pub(crate) fn write_frame(writer: &mut impl Write, envelope: &Envelope) -> Result<()> {
    envelope.validate_wire()?;
    let frame = serde_json::to_vec(envelope).context("Could not encode channel envelope")?;
    ensure!(
        (1..=MAX_FRAME_BYTES).contains(&frame.len()),
        "Invalid channel frame length"
    );
    let length = u32::try_from(frame.len())?.to_be_bytes();
    writer
        .write_all(&length)
        .and_then(|()| writer.write_all(&frame))
        .and_then(|()| writer.flush())
        .context("About peer unavailable while writing frame")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(scope: Scope) -> Envelope {
        Envelope::new(
            scope,
            Message::Hello(Hello {
                feature: Feature::About,
            }),
        )
    }

    fn frame(workspace: u64, generation: u64, revision: u64) -> Vec<u8> {
        format!(
            r#"{{"version":1,"workspace":{workspace},"generation":{generation},"revision":{revision},"message":{{"kind":"hello","payload":{{"feature":"about"}}}}}}"#
        )
        .into_bytes()
    }

    #[test]
    fn gpui_c_channel() {
        assert!(validate(b"{", (1, 2, 3)).is_err());
        assert!(validate(&frame(1, 2, 3), (2, 2, 3)).is_err());
        assert!(validate(&frame(1, 2, 3), (1, 3, 3)).is_err());
        assert!(validate(&frame(1, 2, 3), (1, 2, 4)).is_err());
        assert!(validate(&frame(1, 2, 3), (1, 2, 3)).is_ok());
    }

    #[test]
    fn gpui_c_channel_rejects_unknown_fields_and_unsafe_numbers() {
        let scope = (1, 2, 3);
        for invalid in [
            r#"[1,1,2,3,{"kind":"hello","payload":{"feature":"about"}}]"#,
            r#"{"version":1,"workspace":1,"generation":2,"revision":3,"message":{"kind":"hello","payload":["about"]}}"#,
            r#"{"version":2,"workspace":1,"generation":2,"revision":3,"message":{"kind":"hello","payload":{"feature":"about"}}}"#,
            r#"{"version":1,"workspace":1,"generation":2,"revision":3,"message":{"kind":"execute","payload":{}}}"#,
            r#"{"version":1,"workspace":1,"generation":2,"revision":3,"message":{"kind":"hello","payload":{"feature":"about","credential":"private"}}}"#,
            r#"{"version":1,"workspace":1,"generation":2,"revision":3,"message":{"kind":"hello","payload":{"feature":"about"},"handle":5}}"#,
            r#"{"version":1,"workspace":1,"generation":2,"revision":3,"message":{"kind":"mutation","payload":{"headline":"Wu","version":"0.1","commit":null,"iconId":"wu"}}}"#,
            r#"{"version":1,"workspace":1.0,"generation":2,"revision":3,"message":{"kind":"hello","payload":{"feature":"about"}}}"#,
            r#"{"version":1,"workspace":2,"workspace":1,"generation":2,"revision":3,"message":{"kind":"hello","payload":{"feature":"about"}}}"#,
        ] {
            assert!(validate(invalid.as_bytes(), scope).is_err(), "{invalid}");
        }
        let unsafe_integer = MAX_SAFE_INTEGER + 1;
        assert!(validate(&frame(unsafe_integer, 2, 3), (unsafe_integer, 2, 3)).is_err());
        assert!(validate(&frame(MAX_SAFE_INTEGER, 2, 3), (MAX_SAFE_INTEGER, 2, 3)).is_ok());
    }

    #[test]
    fn gpui_c_channel_rejects_worker_commands_and_disabled_route() {
        let scope = (1, 2, 3);
        let command = Envelope::new(
            scope,
            Message::Command(AboutView {
                headline: "Wu Dev 0.1.0 (debug)".into(),
                version: "0.1.0".into(),
                commit: Some("15de3701".into()),
                icon_id: AboutIcon::Wu,
            }),
        );
        assert!(command.validate_for_worker(scope, true, true).is_err());
        assert!(
            hello(scope)
                .validate_for_worker(scope, false, true)
                .is_err()
        );
        assert!(
            hello(scope)
                .validate_for_worker(scope, true, false)
                .is_err()
        );
    }

    #[test]
    fn gpui_c_channel_round_trip_and_unavailable_peer() -> Result<()> {
        let scope = (1, 2, 3);
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &hello(scope))?;
        write_frame(
            &mut bytes,
            &Envelope::new(
                scope,
                Message::Mutation(AboutView {
                    headline: "Wu 0.1.0".into(),
                    version: "0.1.0".into(),
                    commit: None,
                    icon_id: AboutIcon::Wu,
                }),
            ),
        )?;
        let mut reader = &bytes[..];
        assert_eq!(read_frame(&mut reader)?, hello(scope));
        let mutation = read_frame(&mut reader)?;
        mutation.validate_for_worker(scope, true, true)?;
        assert!(matches!(mutation.message, Message::Mutation(_)));
        assert!(read_frame(&mut reader).is_err());
        let truncated = &bytes[..bytes.len() - 1];
        let mut reader = truncated;
        assert_eq!(read_frame(&mut reader)?, hello(scope));
        assert!(read_frame(&mut reader).is_err());
        Ok(())
    }

    #[test]
    fn gpui_c_channel_rejects_oversized_prefix_before_reading_body() {
        let oversized = (MAX_FRAME_BYTES as u32 + 1).to_be_bytes();
        let truncated = 1_u32.to_be_bytes();
        for (prefix, expected_error) in [
            (oversized, "Invalid channel frame length"),
            ([0; 4], "Invalid channel frame length"),
            (truncated, "About peer unavailable while reading frame body"),
        ] {
            let error = read_frame(&mut &prefix[..])
                .err()
                .map(|error| error.to_string());
            assert_eq!(error.as_deref(), Some(expected_error));
        }
        assert!(validate(&vec![b' '; MAX_FRAME_BYTES + 1], (1, 2, 3)).is_err());
    }
}
