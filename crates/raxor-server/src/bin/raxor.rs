#[tokio::main]
async fn main() -> anyhow::Result<()> {
    raxor_server::cli_main::run().await
}
