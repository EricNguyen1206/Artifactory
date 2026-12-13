use anyhow::{Result, ensure};
use std::path::Path;
pub(super) const FEATURE: &str = r#"
async function frontend() { return "hello" }
async function backend() { return "world" }
async function integration() {
 if ((await frontend()) + " " + (await backend()) !== "hello world") throw Error();
 if (Bun.env.AWS_PROFILE || Bun.env.AWS_EC2_METADATA_DISABLED !== 'true' || Bun.env.AWS_ACCESS_KEY_ID !== 'test' || await Bun.file('/root/.aws/credentials').exists()) throw Error();
 const routes=await Bun.file('/proc/net/route').text();
 if(routes.trim().split('\n').length !== 1) throw Error();
 if(Bun.env.AWS_ENDPOINT_URL !== 'http://127.0.0.1:4566') throw Error();
 const result=await fetch(Bun.env.AWS_ENDPOINT_URL + '/', {redirect:'error'});
 if(!(await result.text()).includes("ListAllMyBucketsResult")) throw Error();
 const counters=(await Bun.file('/proc/net/dev').text()).trim().split('\n').slice(2);
 let externalPackets=0;
 for(const row of counters){
   const [iface,stats]=row.trim().split(':');
   if(iface!=='lo') externalPackets+=Number(stats.trim().split(/\s+/)[9]);
 }
 if(!counters.some(row=>row.includes("lo:")) || externalPackets!==0) throw Error();

}
"#;
pub(super) async fn commit(root: &Path, file: &str) -> Result<()> {
    for args in [
        &["init", "-q"][..],
        &["add", file],
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "feature",
            "--allow-empty",
        ],
    ] {
        ensure!(
            tokio::process::Command::new("/usr/bin/git")
                .env_clear()
                .current_dir(root)
                .args(args)
                .status()
                .await?
                .success()
        );
    }
    Ok(())
}
