#[tokio::main]
async fn main() -> anyhow::Result<()> {
    nexusmuxer_daemon::run().await
}