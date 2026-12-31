//! An encrypted connection between two computers that know nothing about each
//! other except the code: TLS 1.3 with a certificate that is made for one use.

use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::version::TLS13;
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, ServerConfig,
    ServerConnection, SignatureScheme, StreamOwned,
};
use sha2::{Digest, Sha256};

use crate::download::provider;
use crate::{Error, Result};

/// Longer than every pause in a working connection.
pub(super) const PATIENCE: Duration = Duration::from_secs(30);
const NAME: &str = "carryon.invalid";
const PROTOCOL: &[u8] = b"carryon/1";

pub(super) type Server = StreamOwned<ServerConnection, TcpStream>;
pub(super) type Client = StreamOwned<ClientConnection, TcpStream>;

fn fingerprint(certificate: &CertificateDer<'_>) -> [u8; 16] {
    let hash: [u8; 32] = Sha256::digest(certificate).into();
    std::array::from_fn(|i| hash[i])
}

/// Makes a new certificate, and returns how to recognize it.
pub(super) fn server_config() -> Result<(Arc<ServerConfig>, [u8; 16])> {
    let failed = |_| Error::Encryption;
    let made = rcgen::generate_simple_self_signed([NAME.to_owned()]).map_err(failed)?;
    let certificate = made.cert.der().clone();
    let fingerprint = fingerprint(&certificate);
    let key = PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into());
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&TLS13])
        .and_then(|c| {
            c.with_no_client_auth()
                .with_single_cert(vec![certificate], key)
        })
        .map_err(|_| Error::Encryption)?;
    config.alpn_protocols = vec![PROTOCOL.to_vec()];
    Ok((Arc::new(config), fingerprint))
}

pub(super) fn accept(config: Arc<ServerConfig>, stream: TcpStream) -> Result<Server> {
    prepare(&stream, PATIENCE)?;
    let connection = ServerConnection::new(config).map_err(|_| Error::Encryption)?;
    Ok(StreamOwned::new(connection, stream))
}

/// Does not send anything yet. The first use fails unless the other computer
/// has the certificate with this fingerprint.
pub(super) fn connect(stream: TcpStream, expected: [u8; 16]) -> Result<Client> {
    prepare(&stream, PATIENCE)?;
    let provider = provider();
    let verifier = Arc::new(OnlyThisOne {
        expected,
        provider: Arc::clone(&provider),
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .map_err(|_| Error::Encryption)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![PROTOCOL.to_vec()];
    config.enable_sni = false;
    let name = ServerName::try_from(NAME).map_err(|_| Error::Encryption)?;
    let connection =
        ClientConnection::new(Arc::new(config), name).map_err(|_| Error::Encryption)?;
    Ok(StreamOwned::new(connection, stream))
}

pub(super) fn prepare(stream: &TcpStream, patience: Duration) -> Result<()> {
    let set = || {
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(patience))?;
        stream.set_write_timeout(Some(patience))
    };
    set().map_err(|_: std::io::Error| Error::ConnectionLost)
}

/// Accepts one certificate, the one that the code describes. Names, dates, and
/// authorities have no meaning for a certificate that is used once.
#[derive(Debug)]
struct OnlyThisOne {
    expected: [u8; 16],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for OnlyThisOne {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if fingerprint(certificate) == self.expected {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        // Never offered.
        Err(CertificateError::BadSignature.into())
    }

    /// Proves that the other side has the key, not only the certificate.
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
