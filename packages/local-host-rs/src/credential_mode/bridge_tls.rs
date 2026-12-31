//! The two HTTP clients for one bridge authority check need independent
//! connections and TLS sessions. On Linux they can use one freshly loaded
//! platform verifier. No verifier survives into the next authority check.

use std::collections::HashMap;

use anyhow::Result;
use reqwest::blocking::{Client, ClientBuilder};

/// Only this module can supply a preconfigured transport. The default leaves
/// all TLS configuration to reqwest, including on hosted Identity paths.
#[derive(Default)]
pub(crate) struct BridgeTls(Option<rustls::ClientConfig>);

impl BridgeTls {
    pub(super) fn pair(env: &HashMap<String, String>) -> Result<(Self, Self)> {
        #[cfg(target_os = "linux")]
        if let Some(provider) = rustls::crypto::CryptoProvider::get_default()
            .filter(|_| !super::hosted_runner_mode(env))
        {
            use anyhow::Context;
            use rustls_platform_verifier::BuilderVerifierExt;

            // Match reqwest's rustls backend in the CLI (HTTP/1.1). The platform
            // verifier probes the current system roots, including directories.
            let mut identity = rustls::ClientConfig::builder_with_provider(provider.clone())
                .with_protocol_versions(rustls::ALL_VERSIONS)
                .and_then(|builder| builder.with_platform_verifier())
                .context("build Deixic Identity verification client")
                .context(super::IDENTITY_REQUIRED_MESSAGE)?
                .with_no_client_auth();
            identity.alpn_protocols = vec![b"http/1.1".to_vec()];
            let mut setup = identity.clone();
            // Cloning the config would otherwise also share session tickets.
            setup.resumption = Default::default();
            return Ok((Self(Some(identity)), Self(Some(setup))));
        }
        #[cfg(not(target_os = "linux"))]
        let _ = env;
        Ok(Default::default())
    }

    pub(crate) fn client_builder(self) -> ClientBuilder {
        let builder = Client::builder();
        match self.0 {
            Some(tls) => builder.tls_backend_preconfigured(tls),
            None => builder,
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn reloads_directory_roots_for_each_check() {
        // Isolate both the process-wide crypto provider and trust search paths.
        const CHILD: &str = "MAESTRO_TEST_BRIDGE_TLS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "credential_mode::bridge_tls::tests::reloads_directory_roots_for_each_check",
                ])
                .env(CHILD, "1")
                .env_remove("SSL_CERT_FILE")
                .env("SSL_CERT_DIR", dir.path())
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }

        rustls::crypto::ring::default_provider()
            .install_default()
            .unwrap();
        let env = HashMap::new();
        let roots = std::env::var_os("SSL_CERT_DIR").unwrap();
        let root = tempfile::NamedTempFile::new_in(roots).unwrap();
        std::fs::write(root.path(), include_bytes!("../../tests/isolated_root.pem")).unwrap();
        let (identity, setup) = BridgeTls::pair(&env).unwrap();
        assert!(identity.0.is_some() && setup.0.is_some());
        root.close().unwrap();
        assert!(BridgeTls::pair(&env).is_err());
        let hosted = HashMap::from([("MAESTRO_HOSTED_RUNNER_MODE".into(), "1".into())]);
        let (identity, setup) = BridgeTls::pair(&hosted).unwrap();
        assert!(identity.0.is_none() && setup.0.is_none());
    }
}
