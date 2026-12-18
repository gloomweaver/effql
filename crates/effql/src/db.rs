//! Connecting to Postgres, with TLS when the connection string asks for it.
//!
//! Connection strings follow libpq: both `postgres://` URLs and `key=value`
//! strings work, and `sslmode` accepts `disable`, `allow`, `prefer` (the
//! default), `require`, `verify-ca` and `verify-full`. `sslrootcert` names a
//! PEM file of trusted roots (or `system` for the OS store); `sslcert` and
//! `sslkey` give a client certificate.
//!
//! As in libpq, `prefer` and `require` encrypt without checking the server
//! certificate, unless `sslrootcert` is set, in which case `require` behaves
//! like `verify-ca`. `verify-ca` checks the chain; `verify-full` also checks
//! that the certificate matches the host name. TLS uses rustls, so the binary
//! needs no OpenSSL.

use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use postgres::config::SslMode as PgSslMode;
use postgres::{Client, Config, NoTls};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use tokio_postgres_rustls::MakeRustlsConnect;

/// libpq `sslmode` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SslMode {
    Disable,
    Allow,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

impl SslMode {
    fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "disable" => Self::Disable,
            "allow" => Self::Allow,
            "prefer" => Self::Prefer,
            "require" => Self::Require,
            "verify-ca" => Self::VerifyCa,
            "verify-full" => Self::VerifyFull,
            other => bail!(
                "invalid sslmode \"{other}\" (expected disable, allow, prefer, require, verify-ca or verify-full)"
            ),
        })
    }
}

/// A parsed connection string: the driver config plus the TLS settings
/// that `postgres::Config` does not understand.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub config: Config,
    pub ssl_mode: SslMode,
    pub root_cert: Option<String>,
    pub client_cert: Option<String>,
    pub client_key: Option<String>,
}

impl ConnectOptions {
    pub fn parse(url: &str) -> Result<Self> {
        let (rest, params) = take_params(url, &["sslmode", "sslrootcert", "sslcert", "sslkey"]);
        let mut config = Config::from_str(&rest).context("Invalid database connection string")?;
        let ssl_mode = match params.get("sslmode") {
            Some(value) => SslMode::parse(value)?,
            None => SslMode::Prefer,
        };
        config.ssl_mode(match ssl_mode {
            SslMode::Disable => PgSslMode::Disable,
            // `allow` tries plain text first in libpq; trying TLS first is
            // stricter and works with every server that `allow` accepts.
            SslMode::Allow | SslMode::Prefer => PgSslMode::Prefer,
            SslMode::Require | SslMode::VerifyCa | SslMode::VerifyFull => PgSslMode::Require,
        });
        Ok(Self {
            config,
            ssl_mode,
            root_cert: params.get("sslrootcert").cloned(),
            client_cert: params.get("sslcert").cloned(),
            client_key: params.get("sslkey").cloned(),
        })
    }

    /// The same server with another database name.
    pub fn with_dbname(&self, dbname: &str) -> Self {
        let mut options = self.clone();
        options.config.dbname(dbname);
        options
    }

    pub fn connect(&self) -> Result<Client> {
        if self.ssl_mode == SslMode::Disable {
            return Ok(self.config.connect(NoTls)?);
        }
        let tls = MakeRustlsConnect::new(self.tls_config()?);
        Ok(self.config.connect(tls)?)
    }

    fn tls_config(&self) -> Result<ClientConfig> {
        // ring builds for every release target (musl, macOS, Windows MSVC) with no
        // cmake or nasm; it lacks post-quantum key exchange, which Postgres
        // servers do not negotiate today.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .context("Could not set up TLS")?;

        // libpq: with a root certificate, `require` verifies the chain like `verify-ca`.
        let verify = match self.ssl_mode {
            SslMode::VerifyFull => Verify::Full,
            SslMode::VerifyCa => Verify::Chain,
            SslMode::Require if self.root_cert.is_some() => Verify::Chain,
            _ => Verify::None,
        };

        let verifier: Arc<dyn ServerCertVerifier> = match verify {
            Verify::None => Arc::new(NoVerifier(provider)),
            Verify::Chain | Verify::Full => {
                let roots = self.root_store()?;
                let inner = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
                    .build()
                    .context("Could not set up TLS certificate verification")?;
                Arc::new(WebPki {
                    inner,
                    check_host: verify == Verify::Full,
                })
            }
        };

        let builder = builder
            .dangerous()
            .with_custom_certificate_verifier(verifier);

        match (&self.client_cert, &self.client_key) {
            (Some(cert), Some(key)) => {
                let certs = CertificateDer::pem_file_iter(cert)
                    .and_then(|certs| certs.collect::<Result<Vec<_>, _>>())
                    .with_context(|| format!("Could not read sslcert {cert}"))?;
                let key = PrivateKeyDer::from_pem_file(key)
                    .with_context(|| format!("Could not read sslkey {key}"))?;
                builder
                    .with_client_auth_cert(certs, key)
                    .context("Invalid client certificate or key")
            }
            (None, None) => Ok(builder.with_no_client_auth()),
            _ => bail!("sslcert and sslkey must be set together"),
        }
    }

    fn root_store(&self) -> Result<RootCertStore> {
        let mut roots = RootCertStore::empty();
        match self.root_cert.as_deref() {
            Some("system") | None => {
                let native = rustls_native_certs::load_native_certs();
                for cert in native.certs {
                    let _ = roots.add(cert);
                }
                if roots.is_empty() {
                    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                }
            }
            Some(path) => {
                let certs = CertificateDer::pem_file_iter(path)
                    .and_then(|certs| certs.collect::<Result<Vec<_>, _>>())
                    .with_context(|| format!("Could not read sslrootcert {path}"))?;
                for cert in certs {
                    roots
                        .add(cert)
                        .with_context(|| format!("Invalid certificate in sslrootcert {path}"))?;
                }
            }
        }
        Ok(roots)
    }
}

/// Connects using a libpq-style connection string.
pub fn connect(url: &str) -> Result<Client> {
    ConnectOptions::parse(url)?.connect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verify {
    None,
    Chain,
    Full,
}

/// Removes `names` from a URL query string or a `key=value` string and returns their values.
fn take_params(url: &str, names: &[&str]) -> (String, std::collections::HashMap<String, String>) {
    let mut found = std::collections::HashMap::new();

    if url.starts_with("postgres://") || url.starts_with("postgresql://") {
        let Some((base, query)) = url.split_once('?') else {
            return (url.to_owned(), found);
        };
        let kept: Vec<&str> = query
            .split('&')
            .filter(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                if names.contains(&key) {
                    found.insert(key.to_owned(), percent_decode(value));
                    false
                } else {
                    true
                }
            })
            .collect();
        let rest = if kept.is_empty() {
            base.to_owned()
        } else {
            format!("{base}?{}", kept.join("&"))
        };
        return (rest, found);
    }

    // key=value form; values may be single-quoted.
    let mut kept = Vec::new();
    for token in split_key_values(url) {
        match token.split_once('=') {
            Some((key, value)) if names.contains(&key.trim()) => {
                let value = value.trim();
                let value = value
                    .strip_prefix('\'')
                    .and_then(|v| v.strip_suffix('\''))
                    .map(|v| v.replace("\\'", "'"))
                    .unwrap_or_else(|| value.to_owned());
                found.insert(key.trim().to_owned(), value);
            }
            _ => kept.push(token),
        }
    }
    (kept.join(" "), found)
}

fn split_key_values(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quoted => {
                current.push(c);
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            '\'' => {
                quoted = !quoted;
                current.push(c);
            }
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    // `key = value` with spaces around `=`: glue the pieces back together.
    let mut glued: Vec<String> = Vec::new();
    for token in tokens {
        match glued.last_mut() {
            Some(last) if last.ends_with('=') || token.starts_with('=') => last.push_str(&token),
            _ => glued.push(token),
        }
    }
    glued
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = value.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Encrypts without checking the certificate (libpq `prefer` / `require`).
#[derive(Debug)]
struct NoVerifier(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for NoVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Checks the chain, and the host name only for `verify-full`.
#[derive(Debug)]
struct WebPki {
    inner: Arc<WebPkiServerVerifier>,
    check_host: bool,
}

impl ServerCertVerifier for WebPki {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) if !self.check_host => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tls_params_from_urls() {
        let options = ConnectOptions::parse(
            "postgres://u:p@db.example.com:5433/app?sslmode=verify-full&sslrootcert=%2Fetc%2Fca.pem&application_name=x",
        )
        .unwrap();
        assert_eq!(options.ssl_mode, SslMode::VerifyFull);
        assert_eq!(options.root_cert.as_deref(), Some("/etc/ca.pem"));
        assert_eq!(options.config.get_ssl_mode(), PgSslMode::Require);
        assert_eq!(options.config.get_dbname(), Some("app"));
        assert_eq!(options.config.get_application_name(), Some("x"));
    }

    #[test]
    fn strips_tls_params_from_key_value_strings() {
        let options = ConnectOptions::parse(
            "host=localhost dbname = app sslmode=verify-ca sslrootcert='/tmp/my ca.pem'",
        )
        .unwrap();
        assert_eq!(options.ssl_mode, SslMode::VerifyCa);
        assert_eq!(options.root_cert.as_deref(), Some("/tmp/my ca.pem"));
        assert_eq!(options.config.get_dbname(), Some("app"));
    }

    #[test]
    fn defaults_to_prefer_and_rejects_unknown_modes() {
        let options = ConnectOptions::parse("postgres://localhost/app").unwrap();
        assert_eq!(options.ssl_mode, SslMode::Prefer);
        assert_eq!(options.config.get_ssl_mode(), PgSslMode::Prefer);
        let disabled = ConnectOptions::parse("postgres://localhost/app?sslmode=disable").unwrap();
        assert_eq!(disabled.config.get_ssl_mode(), PgSslMode::Disable);
        let error = ConnectOptions::parse("postgres://localhost/app?sslmode=maybe").unwrap_err();
        assert!(error.to_string().contains("invalid sslmode \"maybe\""));
    }

    #[test]
    fn requires_cert_and_key_together() {
        let options =
            ConnectOptions::parse("postgres://localhost/app?sslmode=require&sslcert=/c.pem")
                .unwrap();
        let error = options.tls_config().unwrap_err();
        assert!(error.to_string().contains("sslcert and sslkey"));
    }
}
