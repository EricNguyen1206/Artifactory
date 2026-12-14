pub use env_var::{EnvVar, bool_env_var, env_var};
use std::sync::LazyLock;

/// Whether Zed is running in stateless mode.
/// When true, Zed will use in-memory databases instead of persistent storage.
pub static ZED_STATELESS: LazyLock<bool> = bool_env_var!("ZED_STATELESS");

#[test]
fn stateless_requires_a_nonempty_value() -> std::io::Result<()> {
    use smol::process::Command;

    const EXPECTED: &str = "WU_TEST_EXPECT_STATELESS";
    if let Ok(expected) = std::env::var(EXPECTED) {
        assert_eq!(*ZED_STATELESS, expected == "true");
        return Ok(());
    }

    // Each process initializes the static once, without mutating the test runner's environment.
    for (value, expected) in [(None, false), (Some(""), false), (Some("0"), true)] {
        let mut child = Command::new(std::env::current_exe()?);
        child
            .args(["--exact", "stateless_requires_a_nonempty_value"])
            .env(EXPECTED, expected.to_string())
            .env_remove("ZED_STATELESS");
        if let Some(value) = value {
            child.env("ZED_STATELESS", value);
        }
        let output = smol::block_on(child.output())?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed;"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}
