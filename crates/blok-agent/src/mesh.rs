//! The host's network: the `WireGuard` mesh interface and the `nftables` ruleset. [`WgMesh`] drives
//! `wg-quick`/`wg syncconf` and `nft -f`; [`NoopMesh`] does nothing (tests, a single host).

use std::path::PathBuf;

use async_trait::async_trait;
use blok_cloud_core::types::{FirewallConfig, WireguardConfig};

use crate::fsutil::write_atomic;
use blok_cloud_core::render::{nftables, wireguard_conf};

use crate::render::render_err;
use crate::runtime::podman_run as run;
use crate::{AgentError, Result};

/// What the reconciler asks of the host network.
#[async_trait]
pub trait Mesh: Send + Sync {
    async fn apply(
        &self,
        wireguard: Option<&WireguardConfig>,
        firewall: Option<&FirewallConfig>,
    ) -> Result<()>;
}

/// Applies nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopMesh;

#[async_trait]
impl Mesh for NoopMesh {
    async fn apply(&self, _: Option<&WireguardConfig>, _: Option<&FirewallConfig>) -> Result<()> {
        Ok(())
    }
}

/// `WireGuard` through `wg-quick`/`wg`, the firewall through `nft`.
#[derive(Debug, Clone)]
pub struct WgMesh {
    pub iface: String,
    pub wg_dir: PathBuf,
    pub private_key: PathBuf,
    pub nft_file: PathBuf,
}

impl WgMesh {
    async fn apply_wireguard(&self, wg: &WireguardConfig) -> Result<()> {
        if !self.private_key.exists() {
            return Err(AgentError::Mesh(format!(
                "{} is missing",
                self.private_key.display()
            )));
        }
        // The key stays in its own file: the config's `PostUp` loads it.
        let key_path = self.private_key.to_string_lossy();
        let text = wireguard_conf(wg, &key_path).map_err(render_err)?;
        let conf = self.wg_dir.join(format!("{}.conf", self.iface));
        write_atomic(&conf, text.as_bytes(), 0o600)?;
        let conf_s = conf.to_string_lossy();
        if run(&["ip", "link", "show", "dev", &self.iface])
            .await
            .is_err()
        {
            run(&["wg-quick", "up", &conf_s]).await?;
            return Ok(());
        }
        // `wg syncconf` changes peers without dropping the interface's live sessions.
        let stripped = run(&["wg-quick", "strip", &conf_s]).await?;
        let plain = self.wg_dir.join(format!(".{}.stripped", self.iface));
        let key = std::fs::read_to_string(&self.private_key)?;
        write_atomic(&plain, with_key(&stripped, &key).as_bytes(), 0o600)?;
        let plain_s = plain.to_string_lossy();
        let synced = run(&["wg", "syncconf", &self.iface, &plain_s]).await;
        std::fs::remove_file(&plain)?;
        synced?;
        // `wg-quick up` adds a route per peer, `wg syncconf` does not: a peer that joined later
        // would have a session and no way to reach it.
        for ip in wg.peers.iter().flat_map(|p| &p.allowed_ips) {
            run(&["ip", "route", "replace", ip, "dev", &self.iface]).await?;
        }
        Ok(())
    }
}

/// The config for `wg syncconf`, with the key in it: `wg-quick strip` leaves out the `PostUp` that
/// loads the key, and `syncconf` erases the interface's private key when its file names none, so a
/// host would lose the mesh the first time a peer joins.
fn with_key(stripped: &str, key: &str) -> String {
    let line = format!("[Interface]\nPrivateKey = {}\n", key.trim());
    stripped.replacen("[Interface]\n", &line, 1)
}

#[async_trait]
impl Mesh for WgMesh {
    async fn apply(
        &self,
        wireguard: Option<&WireguardConfig>,
        firewall: Option<&FirewallConfig>,
    ) -> Result<()> {
        if let Some(wg) = wireguard {
            self.apply_wireguard(wg).await?;
        }
        if let Some(fw) = firewall {
            let rules = nftables(fw).map_err(render_err)?;
            write_atomic(&self.nft_file, rules.as_bytes(), 0o600)?;
            let file = self.nft_file.to_string_lossy();
            run(&["nft", "-f", &file]).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::with_key;

    #[test]
    fn syncconf_gets_the_private_key() {
        let stripped = "[Interface]\nListenPort = 51820\n\n[Peer]\nPublicKey = abc=\n";
        assert_eq!(
            with_key(stripped, "secret=\n"),
            "[Interface]\nPrivateKey = secret=\nListenPort = 51820\n\n[Peer]\nPublicKey = abc=\n"
        );
    }
}
