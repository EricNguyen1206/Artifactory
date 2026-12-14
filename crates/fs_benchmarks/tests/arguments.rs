#[test]
fn missing_path_reports_usage_before_starting_the_app() -> std::io::Result<()> {
    let output =
        smol::block_on(smol::process::Command::new(env!("CARGO_BIN_EXE_fs_benchmarks")).output())?;
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "Expected path to read as 1st argument."
    );
    Ok(())
}
