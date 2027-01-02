//! The TLS identity: a self-signed certificate whose name is the device's ID.
//! KDE Connect has no authority to chain to: a handshake takes any certificate
//! whose key the other side proves that it holds, and `link` then compares it
//! with the one that was saved at pairing.

use std::sync::Arc;

use data_encoding::HEXLOWER;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use sha2::{Digest, Sha256};

use crate::{Error, Seen, wire};

/// What this device proves itself with. The app stores all three parts with its
/// other secrets: to a paired device, another one is a stranger.
#[derive(Clone)]
pub struct Identity {
    device_id: String,
    cert: Vec<u8>,
    key: Vec<u8>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Identity")
    }
}

impl Identity {
    /// A new ID, and a certificate for it that never expires.
    pub fn generate() -> Result<Self, Error> {
        let mut id = [0; 16];
        getrandom::fill(&mut id).map_err(|_| Error::Identity)?;
        let id = HEXLOWER.encode(&id);
        let key = rcgen::KeyPair::generate().map_err(|_| Error::Identity)?;
        let mut params =
            rcgen::CertificateParams::new(Vec::<String>::new()).map_err(|_| Error::Identity)?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, id.as_str());
        let cert = params.self_signed(&key).map_err(|_| Error::Identity)?;
        Self::from_parts(id, cert.der().to_vec(), key.serialize_der())
    }

    /// The parts as stored: the ID, the certificate (DER) and its private key
    /// (PKCS#8 DER).
    pub fn from_parts(
        device_id: String,
        certificate: Vec<u8>,
        private_key: Vec<u8>,
    ) -> Result<Self, Error> {
        let id = device_id.as_bytes();
        // KDE Connect refuses a device whose certificate has another name.
        if !wire::is_id(&device_id) || !certificate.windows(id.len()).any(|part| part == id) {
            return Err(Error::Identity);
        }
        let identity = Self {
            device_id,
            cert: certificate,
            key: private_key,
        };
        // Refuses a key that is not the certificate's.
        identity.server_config()?;
        Ok(identity)
    }

    #[must_use]
    pub fn device_id(&self) -> &str {
        &self.device_id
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

    fn chain(&self) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
        (
            vec![CertificateDer::from(self.cert.clone())],
            PrivatePkcs8KeyDer::from(self.key.clone()).into(),
        )
    }

    pub(crate) fn server_config(&self) -> Result<Arc<rustls::ServerConfig>, Error> {
        let provider = provider();
        let (cert, key) = self.chain();
        let mut config = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|_| Error::Identity)?
            .with_client_cert_verifier(Arc::new(AnyCert(provider)))
            .with_single_cert(cert, key)
            .map_err(|_| Error::Identity)?;
        // Each connection proves its key anew.
        config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
        Ok(Arc::new(config))
    }

    pub(crate) fn client_config(&self) -> Result<Arc<rustls::ClientConfig>, Error> {
        let provider = provider();
        let (cert, key) = self.chain();
        let mut config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|_| Error::Identity)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCert(provider)))
            .with_client_auth_cert(cert, key)
            .map_err(|_| Error::Identity)?;
        config.resumption = rustls::client::Resumption::disabled();
        Ok(Arc::new(config))
    }
}

/// The lowercase hex SHA-256 of a certificate, as an app stores it.
pub(crate) fn fingerprint_of(cert: &[u8]) -> String {
    HEXLOWER.encode(&Sha256::digest(cert))
}

/// Whether the other side of a connection showed the certificate of `device`.
pub(crate) fn is_from(shown: Option<&[CertificateDer<'_>]>, device: &Seen) -> bool {
    let cert = shown.and_then(|certs| certs.first());
    cert.is_some_and(|cert| fingerprint_of(cert) == device.fingerprint)
}

/// The public key in a certificate, as DER SubjectPublicKeyInfo.
pub(crate) fn public_key_of(cert: &[u8]) -> Result<Vec<u8>, Error> {
    let cert = CertificateDer::from(cert);
    let parsed = ParsedCertificate::try_from(&cert).map_err(|_| Error::Unreadable)?;
    Ok(parsed.subject_public_key_info().to_vec())
}

fn provider() -> Arc<CryptoProvider> {
    #[expect(deprecated, reason = "iroh and the SDK use the same algorithms")]
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Takes any certificate whose key the other side proves that it holds.
#[derive(Debug)]
struct AnyCert(Arc<CryptoProvider>);

impl AnyCert {
    fn tls12(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn tls13(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }
}

impl ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.tls12(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.tls13(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

impl ClientCertVerifier for AnyCert {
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
        self.tls12(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.tls13(message, cert, dss)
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
    fn an_identity_reads_back_and_wrong_parts_are_refused() {
        let parts = |i: &Identity| (i.certificate().to_vec(), i.private_key().to_vec());
        let first = Identity::generate().unwrap();
        let (cert, key) = parts(&first);
        let id = first.device_id().to_owned();
        assert_eq!(id.len(), 32);
        assert!(Identity::from_parts(id.clone(), cert.clone(), key).is_ok());
        let other = Identity::generate().unwrap();
        for wrong in [
            Identity::from_parts(id, cert.clone(), parts(&other).1),
            Identity::from_parts(other.device_id().into(), cert.clone(), parts(&first).1),
            Identity::from_parts("short".into(), cert, parts(&first).1),
        ] {
            assert_eq!(wrong.unwrap_err(), Error::Identity);
        }
    }

    #[test]
    fn nothing_secret_is_printed() {
        assert_eq!(format!("{:?}", Identity::generate().unwrap()), "Identity");
    }
}
