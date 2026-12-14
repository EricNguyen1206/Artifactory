#[path = "../protocol.rs"]
mod protocol;

use protocol::{Command, StatusMessage, recv_json, send_json};
use std::path::PathBuf;

#[test]
fn commands_are_framed_one_per_line_even_with_special_characters() -> anyhow::Result<()> {
    let output_path = PathBuf::from("traces/測定\n1.etl");
    let mut socket = Vec::new();
    send_json(
        &mut socket,
        &Command::Save {
            output_path: output_path.clone(),
        },
    )?;
    send_json(&mut socket, &Command::Cancel)?;
    let mut reader = socket.as_slice();
    let Command::Save { output_path: saved } = recv_json(&mut reader)? else {
        anyhow::bail!("expected save command");
    };
    assert_eq!(saved, output_path);
    assert!(matches!(recv_json(&mut reader)?, Command::Cancel));
    assert!(reader.is_empty());
    Ok(())
}

#[test]
fn missing_or_unknown_status_is_an_error() {
    for message in ["", r#"{"type":"Unrecognized"}"#, r#"{"type":"Stopped"}"#] {
        assert!(recv_json::<StatusMessage>(&mut message.as_bytes()).is_err());
    }
}
