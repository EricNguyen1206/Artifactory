use std::process::Command;

#[test]
fn schema_names_select_the_corresponding_json_document() -> anyhow::Result<()> {
    for (name, title) in [
        ("theme", "ThemeFamilyContent"),
        ("icon_theme", "IconThemeFamilyContent"),
        ("project", "ProjectSettingsContent"),
    ] {
        #[expect(
            clippy::disallowed_methods,
            reason = "only the synchronous test thread blocks"
        )]
        let output = Command::new(env!("CARGO_BIN_EXE_schema_generator"))
            .arg(name)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let schema: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(
            schema.get("title").and_then(|value| value.as_str()),
            Some(title)
        );
    }
    Ok(())
}
