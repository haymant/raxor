//! Remote ACP transports (Wave 5 implements ws/http; interface fixed here).
use crate::bridge::AcpHandle;
use std::sync::Arc;

pub async fn connect(url: &str, _tunnel_token: Option<&str>) -> anyhow::Result<Arc<AcpHandle>> {
    anyhow::bail!("remote ACP transport not yet implemented for {url} (Wave 5)")
}
