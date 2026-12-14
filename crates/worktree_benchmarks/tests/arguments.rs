#[test]
fn missing_root_does_not_scan_the_working_directory() -> std::io::Result<()> {
    let output = smol::block_on(
        smol::process::Command::new(env!("CARGO_BIN_EXE_worktree_benchmarks")).output(),
    )?;
    assert!(output.status.success());
    let message = String::from_utf8_lossy(&output.stdout);
    assert!(message.contains("Missing path to worktree root"));
    assert!(message.contains("PATH_TO_WORKTREE_ROOT"));
    assert!(!message.contains("directories and"));
    Ok(())
}
