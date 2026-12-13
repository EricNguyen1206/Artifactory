#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    use workflow_runtime::coordinator::{PROTOCOL, serve};
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [flag] if flag == "--protocol-version" => println!("{PROTOCOL}"),
        [flag, root] if flag == "--serve" => serve(root.as_ref()).await?,
        _ => anyhow::bail!("Expected --protocol-version or --serve <private directory>"),
    }
    Ok(())
}

#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("Local workflows require Unix sockets")
}
