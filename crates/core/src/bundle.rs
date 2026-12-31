//! Opens bundles. Everything in them is treated as hostile: knowing the
//! passphrase does not make the sender or their computer trustworthy.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::path::Path;

use age::DecryptError;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::hash::{Hashed, hex};
use crate::manifest::{Entry, FORMAT_VERSION, MANIFEST_NAME, Manifest};
use crate::pack::Limits;
use crate::passphrase::Passphrase;
use crate::{Error, Result};

/// The strongest key derivation that is accepted. It needs 1 GiB of memory.
const MAX_SCRYPT_LOG_N: u8 = 20;
/// 128 MiB, the most that zstd uses unless asked for more.
const MAX_WINDOW_LOG: u32 = 27;
const MAX_HEADER: u64 = 64 * 1024;
pub(crate) const MAX_MANIFEST: u64 = 128 * 1024 * 1024;
const MAX_NAME: u64 = 4096 + 64;

/// A bundle that was read completely once and passed every check.
#[derive(Debug)]
pub struct Bundle {
    file: File,
    passphrase: Passphrase,
    manifest: Manifest,
    manifest_hash: String,
    limits: Limits,
}

/// The list of contents alone. It passed the same checks as the one in a bundle.
#[derive(Debug)]
pub struct Listing {
    manifest: Manifest,
    hash: String,
}

impl Listing {
    pub(crate) fn read(json: &[u8], limits: Limits) -> Result<Self> {
        Ok(Self {
            manifest: parse(json, limits)?,
            hash: hex(&Sha256::digest(json)),
        })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
}

fn refuse(reason: impl Into<String>) -> Error {
    Error::UnsafeBundle(reason.into())
}

impl Bundle {
    /// Decrypts and checks the whole file. Writes nothing to disk.
    pub fn open(path: &Path, passphrase: Passphrase, limits: Limits) -> Result<Self> {
        let file = File::open(path).map_err(Error::io("open", path))?;
        Self::from_file(file, path, passphrase, limits)
    }

    /// The same for a file without a usable name. `path` is only for messages.
    pub(crate) fn from_file(
        mut file: File,
        path: &Path,
        passphrase: Passphrase,
        limits: Limits,
    ) -> Result<Self> {
        file.rewind().map_err(Error::DamagedBundle)?;
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err(Error::NotABundle(path.to_path_buf()));
        }
        check_header(&file).map_err(|()| Error::NotABundle(path.to_path_buf()))?;
        let mut tar = decrypt(&file, &passphrase, path)?;
        let mut entries = Entries::new(&mut tar)?;
        let (json, manifest_hash) = entries.manifest()?;
        let manifest = parse(&json, limits)?;
        entries.read(&manifest, |_, _| Ok(()))?;
        check_end(tar)?;
        Ok(Self {
            file,
            passphrase,
            manifest,
            manifest_hash,
            limits,
        })
    }

    /// Whether this is the bundle that the list came from.
    pub(crate) fn has_list(&self, list: &Listing) -> bool {
        self.manifest_hash == list.hash
    }

    pub(crate) fn limits(&self) -> Limits {
        self.limits
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Reads the contents again, with the same checks. `f` gets data before its
    /// hash is known to be right, so results must be dropped on an error.
    pub(crate) fn read(&self, f: impl FnMut(&Entry, &mut dyn BufRead) -> Result<()>) -> Result<()> {
        let mut tar = decrypt(&self.file, &self.passphrase, Path::new(MANIFEST_NAME))?;
        let mut entries = Entries::new(&mut tar)?;
        if entries.manifest()?.1 != self.manifest_hash {
            return Err(refuse("it changed while it was being read"));
        }
        entries.read(&self.manifest, f)?;
        check_end(tar)
    }
}

/// Looks at the start only, so a large file of another kind is not read into
/// memory as a header.
fn check_header(file: &File) -> Result<(), ()> {
    let mut start = Vec::new();
    let read = file.take(MAX_HEADER).read_to_end(&mut start);
    read.map_err(|_| ())?;
    let end = b"\n--- ";
    let valid = start.starts_with(b"age-encryption.org/v1\n-> scrypt ")
        && start.windows(end.len()).any(|w| w == end);
    valid.then_some(()).ok_or(())
}

type Tar<'a> = tar::Archive<zstd::Decoder<'static, BufReader<Box<dyn Read + 'a>>>>;

fn decrypt<'a>(mut file: &'a File, passphrase: &Passphrase, path: &Path) -> Result<Tar<'a>> {
    file.rewind().map_err(Error::DamagedBundle)?;
    let mut identity = age::scrypt::Identity::new(passphrase.secret());
    identity.set_max_work_factor(MAX_SCRYPT_LOG_N);
    let decrypted = age::Decryptor::new_buffered(BufReader::new(file))
        .and_then(|d| d.decrypt(std::iter::once(&identity as _)))
        .map_err(|e| match e {
            DecryptError::DecryptionFailed | DecryptError::KeyDecryptionFailed => {
                Error::WrongPassphrase
            }
            DecryptError::ExcessiveWork { .. } => {
                refuse("opening it would need far too much memory")
            }
            DecryptError::Io(e) => Error::DamagedBundle(e),
            DecryptError::InvalidMac => {
                Error::DamagedBundle(io::Error::other("the header was changed"))
            }
            _ => Error::NotABundle(path.to_path_buf()),
        })?;
    let decrypted: Box<dyn Read + 'a> = Box::new(decrypted);
    let mut plain = zstd::Decoder::new(decrypted).map_err(Error::DamagedBundle)?;
    plain
        .window_log_max(MAX_WINDOW_LOG)
        .map_err(Error::DamagedBundle)?;
    Ok(tar::Archive::new(plain.single_frame()))
}

/// Nothing may follow the archive. Reading to the very end also proves that
/// the encrypted file was not cut off.
fn check_end(tar: Tar<'_>) -> Result<()> {
    let mut plain = tar.into_inner();
    let mut rest = Vec::new();
    let read = (&mut plain).take(MAX_HEADER).read_to_end(&mut rest);
    read.map_err(Error::DamagedBundle)?;
    if rest.len() as u64 == MAX_HEADER || rest.iter().any(|b| *b != 0) {
        return Err(refuse("there is hidden data after its contents"));
    }
    let mut encrypted = plain.finish();
    let left = encrypted.read(&mut [0]).map_err(Error::DamagedBundle)?;
    if left > 0 {
        return Err(refuse("there is hidden data after its contents"));
    }
    Ok(())
}

fn parse(json: &[u8], limits: Limits) -> Result<Manifest> {
    #[derive(Deserialize)]
    struct Version {
        format_version: u32,
    }
    let broken = |_| refuse("its list of contents cannot be read");
    let version: Version = serde_json::from_slice(json).map_err(broken)?;
    if version.format_version > FORMAT_VERSION {
        return Err(Error::NewerFormat {
            found: version.format_version,
            supported: FORMAT_VERSION,
        });
    }
    let manifest: Manifest = serde_json::from_slice(json).map_err(broken)?;
    if manifest.count() > limits.entries {
        return Err(Error::TooManyEntries {
            found: manifest.count(),
            limit: limits.entries,
        });
    }
    let total = manifest.entries.iter().try_fold(0u64, |sum, e| {
        sum.checked_add(e.size).filter(|sum| *sum <= limits.size)
    });
    if total.is_none() {
        return Err(Error::TooLarge {
            found: manifest
                .entries
                .iter()
                .fold(0, |sum, e| sum.saturating_add(e.size)),
            limit: limits.size,
        });
    }
    manifest.validate().map_err(Error::UnsafeBundle)?;
    Ok(manifest)
}

/// Walks through the archive and accepts only plain files, in the order of the
/// manifest.
struct Entries<'t, 'a> {
    raw: tar::Entries<'t, zstd::Decoder<'static, BufReader<Box<dyn Read + 'a>>>>,
}

type RawEntry<'t, 'a> = tar::Entry<'t, zstd::Decoder<'static, BufReader<Box<dyn Read + 'a>>>>;

impl<'t, 'a> Entries<'t, 'a> {
    fn new(tar: &'t mut Tar<'a>) -> Result<Self> {
        // Raw, because the convenient mode reads long names of any size into
        // memory and applies extensions that are not allowed here.
        let raw = tar.entries().map_err(Error::DamagedBundle)?.raw(true);
        Ok(Self { raw })
    }

    /// The next file with its name and size.
    fn next(&mut self) -> Result<Option<(String, RawEntry<'t, 'a>)>> {
        let mut long_name = None;
        loop {
            let Some(entry) = self.raw.next() else {
                return match long_name {
                    Some(_) => Err(refuse("a file name has no file")),
                    None => Ok(None),
                };
            };
            let mut entry = entry.map_err(Error::DamagedBundle)?;
            match entry.header().entry_type() {
                tar::EntryType::Regular => {
                    let name = match long_name {
                        Some(name) => name,
                        None => entry.header().path_bytes().into_owned(),
                    };
                    let name = String::from_utf8(name)
                        .map_err(|_| refuse("a file name is not valid text"))?;
                    return Ok(Some((name, entry)));
                }
                tar::EntryType::GNULongName if long_name.is_none() => {
                    let mut name = Vec::new();
                    let read = (&mut entry).take(MAX_NAME).read_to_end(&mut name);
                    if read.map_err(Error::DamagedBundle)? as u64 == MAX_NAME {
                        return Err(refuse("a file name is too long"));
                    }
                    if name.last() == Some(&0) {
                        name.pop();
                    }
                    long_name = Some(name);
                }
                _ => {
                    return Err(refuse(
                        "it contains something that is not a plain file, such as a link",
                    ));
                }
            }
        }
    }

    fn manifest(&mut self) -> Result<(Vec<u8>, String)> {
        let Some((name, entry)) = self.next()? else {
            return Err(refuse("it is empty"));
        };
        if name != MANIFEST_NAME {
            return Err(refuse("it does not start with its list of contents"));
        }
        let mut json = Vec::new();
        let mut input = Hashed::new(entry.take(MAX_MANIFEST));
        input.read_to_end(&mut json).map_err(Error::DamagedBundle)?;
        if json.len() as u64 == MAX_MANIFEST {
            return Err(refuse("its list of contents is too long"));
        }
        Ok((json, input.finish().1))
    }

    fn read(
        &mut self,
        manifest: &Manifest,
        mut f: impl FnMut(&Entry, &mut dyn BufRead) -> Result<()>,
    ) -> Result<()> {
        for expected in &manifest.entries {
            let next = self.next()?;
            let matches = |(name, entry): &(String, RawEntry<'t, 'a>)| {
                *name == expected.path && entry.header().entry_size().ok() == Some(expected.size)
            };
            let Some((_, entry)) = next.filter(matches) else {
                return Err(refuse("its files do not match its list of contents"));
            };
            let mut input = Hashed::new(entry);
            let mut buffered = BufReader::with_capacity(1 << 16, &mut input);
            f(expected, &mut buffered)?;
            // Read what the caller did not, to check all of it.
            io::copy(&mut buffered, &mut io::sink()).map_err(Error::DamagedBundle)?;
            if input.finish() != (expected.size, expected.sha256.clone()) {
                return Err(refuse("a file does not match its checksum"));
            }
        }
        if self.next()?.is_some() {
            return Err(refuse("it contains files that are not in its list"));
        }
        Ok(())
    }
}
