// AppKit needs the process main thread. Share the private renderer and fixtures
// with unit tests without exposing a benchmark API in the shipping library.
#![allow(dead_code, unused_imports)]
include!("../src/ai_workflow.rs");

fn main() -> anyhow::Result<()> {
    if std::env::args().any(|arg| arg == "--bench") {
        panel::builder::performance::run()?;
    }
    Ok(())
}
