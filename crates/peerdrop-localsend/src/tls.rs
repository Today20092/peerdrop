//! The TLS identity: a self-signed certificate whose SHA-256 is the device's
//! fingerprint. LocalSend devices have no authority to chain to, so peers are
//! checked by fingerprint instead of by name.

use std::sync::Arc;

use data_encoding::HEXUPPER;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use sha2::{Digest, Sha256};

use crate::Error;

/// What this device proves itself with. The app stores both parts with its
/// other secrets: a new one has another fingerprint.
#[derive(Clone)]
pub struct Identity {
    cert: Vec<u8>,
    key: Vec<u8>,
    fingerprint: String,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Identity")
    }
}

impl Identity {
    /// A new certificate that never expires.
    pub fn generate() -> Result<Self, Error> {
        let key = rcgen::KeyPair::generate().map_err(|_| Error::Identity)?;
        let mut params =
            rcgen::CertificateParams::new(Vec::<String>::new()).map_err(|_| Error::Identity)?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "PeerDrop");
        let cert = params.self_signed(&key).map_err(|_| Error::Identity)?;
        Self::from_der(cert.der().to_vec(), key.serialize_der())
    }

    /// The certificate (DER) and its private key (PKCS#8 DER), as stored.
    pub fn from_der(certificate: Vec<u8>, private_key: Vec<u8>) -> Result<Self, Error> {
        let identity = Self {
            fingerprint: fingerprint_of(&certificate),
            cert: certificate,
            key: private_key,
        };
        // Refuses a key that is not the certificate's.
        identity.server_config()?;
        Ok(identity)
    }

    #[must_use]
    pub fn certificate(&self) -> &[u8] {
        &self.cert
    }

    /// Secret.
    #[must_use]
    pub fn private_key(&self) -> &[u8] {
        &self.key
    }

    /// The uppercase hex SHA-256 of the certificate.
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    fn chain(&self) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
        (
            vec![CertificateDer::from(self.cert.clone())],
            PrivatePkcs8KeyDer::from(self.key.clone()).into(),
        )
    }

    /// Asks for a client certificate without requiring one: a LocalSend device
    /// presents its own, which proves its fingerprint.
    pub(crate) fn server_config(&self) -> Result<Arc<rustls::ServerConfig>, Error> {
        let provider = provider();
        let (cert, key) = self.chain();
        let config = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|_| Error::Identity)?
            .with_client_cert_verifier(Arc::new(AnyCert(provider)))
            .with_single_cert(cert, key)
            .map_err(|_| Error::Identity)?;
        Ok(Arc::new(config))
    }

    /// Presents this device's certificate and accepts the server only if its
    /// certificate has `fingerprint`. `None` takes any, for a first contact.
    pub(crate) fn client_config(
        &self,
        fingerprint: Option<&str>,
    ) -> Result<Arc<rustls::ClientConfig>, Error> {
        let provider = provider();
        let (cert, key) = self.chain();
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|_| Error::Identity)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned {
                fingerprint: fingerprint.map(str::to_owned),
                provider,
            }))
            .with_client_auth_cert(cert, key)
            .map_err(|_| Error::Identity)?;
        Ok(Arc::new(config))
    }
}

/// As LocalSend writes fingerprints.
pub(crate) fn fingerprint_of(cert: &[u8]) -> String {
    HEXUPPER.encode(&Sha256::digest(cert))
}

fn provider() -> Arc<CryptoProvider> {
    #[expect(deprecated, reason = "iroh and the SDK use the same algorithms")]
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Checks a server's certificate by fingerprint. The handshake still proves
/// that the server holds its key.
#[derive(Debug)]
struct Pinned {
    fingerprint: Option<String>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let right = self
            .fingerprint
            .as_ref()
            .is_none_or(|want| want.eq_ignore_ascii_case(&fingerprint_of(end_entity)));
        right.then(ServerCertVerified::assertion).ok_or_else(|| {
            rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            )
        })
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Takes any client certificate whose key the client proves that it holds; its
/// fingerprint then names the sender.
#[derive(Debug)]
struct AnyCert(Arc<CryptoProvider>);

impl ClientCertVerifier for AnyCert {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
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
        verify_tls13_signature(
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn an_identity_reads_back_and_a_wrong_key_is_refused() {
        let first = Identity::generate().unwrap();
        assert_eq!(first.fingerprint().len(), 64);
        assert_eq!(first.fingerprint(), first.fingerprint().to_uppercase());
        let again =
            Identity::from_der(first.certificate().to_vec(), first.private_key().to_vec()).unwrap();
        assert_eq!(again.fingerprint(), first.fingerprint());
        let other = Identity::generate().unwrap();
        let mixed = Identity::from_der(first.certificate().to_vec(), other.private_key().to_vec());
        assert_eq!(mixed.unwrap_err(), Error::Identity);
    }
}
