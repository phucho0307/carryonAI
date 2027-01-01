//! An encrypted connection between two computers that know nothing about each
//! other yet: TLS 1.3 with a certificate that is made for one use.
//!
//! Until both have shown that they know the number, this connection can lead to
//! anyone. So nothing but that proof goes through it before.

use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::version::TLS13;
use rustls::{
    CertificateError, ClientConfig, ClientConnection, ConnectionCommon, DigitallySignedStruct,
    ServerConfig, ServerConnection, SignatureScheme, StreamOwned,
};

use crate::download::provider;
use crate::{Error, Result};

/// Longer than every pause in a working connection.
pub(super) const PATIENCE: Duration = Duration::from_secs(30);
/// Time for the two computers to show that they know the number. People have
/// nothing to do in it.
pub(super) const INTRODUCTION: Duration = Duration::from_secs(10);
const NAME: &str = "carryon.invalid";
const PROTOCOL: &[u8] = b"carryon/2";

pub(super) type Server = StreamOwned<ServerConnection, TcpStream>;
pub(super) type Client = StreamOwned<ClientConnection, TcpStream>;

/// Makes a new certificate.
pub(super) fn server_config() -> Result<Arc<ServerConfig>> {
    let failed = |_| Error::Encryption;
    let made = rcgen::generate_simple_self_signed([NAME.to_owned()]).map_err(failed)?;
    let certificate = made.cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into());
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&TLS13])
        .and_then(|c| {
            c.with_no_client_auth()
                .with_single_cert(vec![certificate], key)
        })
        .map_err(|_| Error::Encryption)?;
    config.alpn_protocols = vec![PROTOCOL.to_vec()];
    Ok(Arc::new(config))
}

/// A value that only the two ends of this connection can know, as RFC 9266
/// describes. It is different in every connection.
pub(super) fn binding<Data>(connection: &ConnectionCommon<Data>) -> Result<[u8; 32]> {
    let label = b"EXPORTER-Channel-Binding";
    connection
        .export_keying_material([0; 32], label, Some(b""))
        .map_err(|_| Error::Encryption)
}

pub(super) fn accept(config: Arc<ServerConfig>, stream: TcpStream) -> Result<Server> {
    prepare(&stream, PATIENCE)?;
    let connection = ServerConnection::new(config).map_err(|_| Error::Encryption)?;
    let mut stream = StreamOwned::new(connection, stream);
    complete(&mut stream.conn, &mut stream.sock)?;
    Ok(stream)
}

/// Agrees on the keys of the connection. Before this there is no [`binding`].
fn complete<Data>(connection: &mut ConnectionCommon<Data>, socket: &mut TcpStream) -> Result<()>
where
    Data: rustls::SideData,
{
    while connection.is_handshaking() {
        let done = connection.complete_io(socket);
        done.map_err(|_| Error::ConnectionLost)?;
    }
    Ok(())
}

/// Connects to anyone who answers.
pub(super) fn connect(stream: TcpStream) -> Result<Client> {
    prepare(&stream, INTRODUCTION)?;
    let provider = provider();
    let verifier = Arc::new(Anyone {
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
    let mut stream = StreamOwned::new(connection, stream);
    complete(&mut stream.conn, &mut stream.sock)?;
    Ok(stream)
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

/// Accepts every certificate, because nobody could vouch for this one. The
/// number shows who is there, and [`binding`] ties it to this connection.
#[derive(Debug)]
struct Anyone {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Anyone {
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
