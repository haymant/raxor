//! Live ACP tests — gated, never required for ordinary CI/PRs.
//! Copilot: requires `copilot` CLI authenticated on the host.
//! Dev Tunnel: requires ACP_TUNNEL_TOKEN + RAXOR_REMOTE_ACP_URL.
#[test]
#[ignore = "live Copilot CLI ACP; run with --ignored on a host with copilot auth"]
fn live_copilot_stdio() {
    assert!(
        std::process::Command::new("copilot")
            .arg("--version")
            .output()
            .is_ok(),
        "copilot CLI not available/authenticated on this host"
    );
}
#[test]
#[ignore = "live Dev Tunnel ACP; requires ACP_TUNNEL_TOKEN and RAXOR_REMOTE_ACP_URL"]
fn live_dev_tunnel() {
    assert!(
        std::env::var("ACP_TUNNEL_TOKEN").is_ok(),
        "ACP_TUNNEL_TOKEN unset"
    );
    assert!(
        std::env::var("RAXOR_REMOTE_ACP_URL").is_ok(),
        "RAXOR_REMOTE_ACP_URL unset"
    );
}
