//! Downloads of tools, from their official servers only. Nothing about the
//! user or the project is sent.

use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tempfile::NamedTempFile;
use ureq::tls::{RootCerts, TlsConfig};

use crate::hash::Hashed;
use crate::{APP_NAME, Error, Result};

/// Larger than every tool. A broken server could otherwise fill the disk.
const MAX_SIZE: u64 = 1 << 30;

/// Opens a file on a server.
pub fn open(url: &str) -> Result<Box<dyn Read>> {
    #[expect(
        deprecated,
        reason = "public files need no protection against future computers, and the other one is \
                  hard to build"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(5)
        .user_agent(APP_NAME)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_mins(1)))
        .timeout_per_read(Some(Duration::from_mins(1)))
        .tls_config(tls)
        .build()
        .new_agent();
    match agent.get(url).call() {
        Ok(response) => Ok(Box::new(
            response
                .into_body()
                .into_with_config()
                .limit(MAX_SIZE)
                .reader(),
        )),
        Err(e) => Err(failed(url, reason(&e))),
    }
}

pub(crate) fn failed(url: &str, reason: &'static str) -> Error {
    Error::Download {
        url: url.to_owned(),
        reason,
    }
}

/// In own words, because some messages repeat the address of a proxy, which
/// can hold a password.
fn reason(e: &ureq::Error) -> &'static str {
    match e {
        ureq::Error::StatusCode(404) => "the server does not have it",
        ureq::Error::StatusCode(_) => "the server refused it",
        ureq::Error::Timeout(_) => "it took too long",
        ureq::Error::HostNotFound => "is this computer online?",
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => "the connection is not secure",
        ureq::Error::ConnectProxyFailed(_) => "the proxy refused the connection",
        _ => "the connection failed",
    }
}

/// Saves a download as a temporary file. Refuses it when its contents are not
/// the expected ones.
pub(crate) fn save(
    data: Box<dyn Read>,
    url: &str,
    sha256: &str,
    folder: &Path,
) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(folder).map_err(Error::io("create a file in", folder))?;
    let mut data = Hashed::new(data);
    let mut buffer = vec![0; 1 << 16];
    loop {
        let n = data
            .read(&mut buffer)
            .map_err(|_| failed(url, "the connection was lost"))?;
        if n == 0 {
            break;
        }
        std::io::Write::write_all(&mut file, &buffer[..n]).map_err(Error::io("write", folder))?;
    }
    if data.finish().1 == sha256 {
        Ok(file)
    } else {
        Err(failed(url, "its contents are not the expected ones"))
    }
}
