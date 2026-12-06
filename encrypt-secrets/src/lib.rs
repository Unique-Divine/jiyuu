//! Prompt-free storage for small credentials under a user- or service-owned
//! state directory. A process that can read both the key and entries can
//! decrypt them.

use std::fs::{DirBuilder, File, Metadata};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::PathBuf;

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use rustix::fs::{self, AtFlags, Dir, Mode, OFlags};
use rustix::io::Errno;
use rustix::process::geteuid;
use thiserror::Error;
use zeroize::Zeroizing;

const KEY_FILE: &str = "store.key";
const ENTRY_SUFFIX: &str = ".enc";
const MAGIC: &[u8; 4] = b"LSS\x01";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const HEADER_LEN: usize = MAGIC.len() + NONCE_LEN;
const TAG_LEN: usize = 16;
const MAX_ENTRY: usize = HEADER_LEN + MAX_SECRET_BYTES + TAG_LEN;

/// Maximum size of the decrypted payload for one entry.
pub const MAX_SECRET_BYTES: usize = 1024 * 1024;

type Key = Zeroizing<[u8; KEY_LEN]>;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("entry name must start with an ASCII letter or digit and contain at most 100 ASCII letters, digits, dots, underscores, or hyphens")]
    InvalidName,
    #[error("secret exceeds the store's payload limit")]
    SecretTooLarge,
    #[error(
        "store directory must be a mode-0700 directory owned by the caller"
    )]
    UnsafeDirectory,
    #[error("store files must be mode-0600 regular files owned by the caller")]
    UnsafeFile,
    #[error("encrypted entry does not exist")]
    EntryMissing,
    #[error("encrypted entry already exists")]
    EntryExists,
    #[error("store key is missing. Restore the original key before writing")]
    KeyMissing,
    #[error("store key is invalid")]
    InvalidKey,
    #[error("entry format or authentication is invalid")]
    InvalidEntry,
    #[error("operating system random source failed")]
    Random,
    #[error("cannot access the local secret store: {0}")]
    Io(#[from] io::Error),
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    /// Point at a private state directory. The first successful write creates
    /// the directory and key if needed. Reads never initialize a store.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        Self {
            // Strip trailing slashes before opening the final directory without
            // following symlinks.
            path: path.components().collect(),
        }
    }

    /// Read and authenticate an entry. The returned buffer zeroizes on drop.
    pub fn read(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, StoreError> {
        let filename = entry_filename(name)?;
        let directory = match self.open_directory() {
            Err(StoreError::Io(error))
                if error.kind() == io::ErrorKind::NotFound =>
            {
                return Err(StoreError::EntryMissing);
            }
            result => result?,
        };
        let file = open_private(&directory, &filename)?
            .ok_or(StoreError::EntryMissing)?;
        let key = read_key(&directory)?.ok_or(StoreError::KeyMissing)?;
        decrypt(file, &key, filename.as_bytes())
    }

    /// List entry names in lexical order without decrypting their values.
    pub fn names(&self) -> Result<Vec<String>, StoreError> {
        match self.open_directory() {
            Err(StoreError::Io(error))
                if error.kind() == io::ErrorKind::NotFound =>
            {
                Ok(Vec::new())
            }
            result => entry_names(&result?),
        }
    }

    /// Remove one encrypted entry. The store key and other entries remain.
    pub fn remove(&self, name: &str) -> Result<bool, StoreError> {
        let filename = entry_filename(name)?;
        let directory = match self.open_directory() {
            Err(StoreError::Io(error))
                if error.kind() == io::ErrorKind::NotFound =>
            {
                return Ok(false)
            }
            result => result?,
        };
        let Some(_entry) = open_private(&directory, &filename)? else {
            return Ok(false);
        };
        match fs::unlinkat(&directory, &filename, AtFlags::empty()) {
            Ok(()) => {
                directory.sync_all()?;
                Ok(true)
            }
            Err(Errno::NOENT) => Ok(false),
            Err(error) => Err(io::Error::from(error).into()),
        }
    }

    /// Encrypt and atomically replace one entry.
    pub fn write(&self, name: &str, secret: &[u8]) -> Result<(), StoreError> {
        self.write_entry(name, secret, true)
    }

    /// Encrypt and publish an entry only if its name is still unused.
    pub fn create(&self, name: &str, secret: &[u8]) -> Result<(), StoreError> {
        self.write_entry(name, secret, false)
    }

    fn write_entry(
        &self,
        name: &str,
        secret: &[u8],
        replace: bool,
    ) -> Result<(), StoreError> {
        let filename = entry_filename(name)?;
        if secret.len() > MAX_SECRET_BYTES {
            return Err(StoreError::SecretTooLarge);
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.path)?;
        let directory = self.open_directory()?;

        let existing = open_private(&directory, &filename)?;
        if !replace && existing.is_some() {
            return Err(StoreError::EntryExists);
        }
        let key = match read_key(&directory)? {
            Some(key) => key,
            None => {
                if existing.is_some() || !entry_names(&directory)?.is_empty() {
                    // Another writer can have published the key and entry
                    // while this writer was scanning.
                    read_key(&directory)?.ok_or(StoreError::KeyMissing)?
                } else {
                    create_key(&directory)?
                }
            }
        };
        if let Some(file) = existing {
            decrypt(file, &key, filename.as_bytes())?;
        } else if let Some(other) = entry_names(&directory)?.first() {
            let other = entry_filename(other)?;
            // Verify the key belongs to this store before adding a new entry.
            let file = open_private(&directory, &other)?
                .ok_or(StoreError::EntryMissing)?;
            decrypt(file, &key, other.as_bytes())?;
        }
        // A writer can see a concurrently published key before its creator has
        // synced the directory. Make the key durable before publishing data.
        directory.sync_all()?;

        let mut nonce = XNonce::default();
        random_bytes(&mut nonce)?;
        let encrypted = XChaCha20Poly1305::new((&*key).into())
            .encrypt(
                &nonce,
                Payload {
                    msg: secret,
                    aad: filename.as_bytes(),
                },
            )
            .map_err(|_| StoreError::InvalidEntry)?;
        let mut entry = Vec::with_capacity(HEADER_LEN + encrypted.len());
        entry.extend_from_slice(MAGIC);
        entry.extend_from_slice(&nonce);
        entry.extend_from_slice(&encrypted);
        let staged = StagedFile::new(&directory, &entry)?;
        if replace {
            fs::renameat(&directory, &staged.name, &directory, &filename)
                .map_err(io::Error::from)?;
        } else {
            fs::linkat(
                &directory,
                &staged.name,
                &directory,
                &filename,
                AtFlags::empty(),
            )
            .map_err(|error| match error {
                Errno::EXIST => StoreError::EntryExists,
                _ => io::Error::from(error).into(),
            })?;
        }
        drop(staged);
        directory.sync_all()?;
        Ok(())
    }

    fn open_directory(&self) -> Result<File, StoreError> {
        let fd = fs::open(
            &self.path,
            OFlags::RDONLY
                | OFlags::DIRECTORY
                | OFlags::NOFOLLOW
                | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| match error {
            Errno::NOTDIR | Errno::LOOP => StoreError::UnsafeDirectory,
            _ => io::Error::from(error).into(),
        })?;
        let file = File::from(fd);
        if !is_private(&file.metadata()?, 0o700) {
            return Err(StoreError::UnsafeDirectory);
        }
        Ok(file)
    }
}

fn entry_filename(name: &str) -> Result<String, StoreError> {
    if name.len() > 100
        || !name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err(StoreError::InvalidName);
    }
    // Preserve distinct names on case-insensitive filesystems.
    Ok(format!("{}{ENTRY_SUFFIX}", hex(name.as_bytes())))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for &byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0xf)]));
    }
    out
}

fn is_private(metadata: &Metadata, mode: u32) -> bool {
    metadata.uid() == geteuid().as_raw() && metadata.mode() & 0o777 == mode
}

fn entry_names(directory: &File) -> Result<Vec<String>, StoreError> {
    let mut names = Vec::new();
    for entry in Dir::read_from(directory).map_err(io::Error::from)? {
        let entry = entry.map_err(io::Error::from)?;
        if let Some(name) =
            entry.file_name().to_str().ok().and_then(decode_entry_name)
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn decode_entry_name(filename: &str) -> Option<String> {
    let encoded = filename.strip_suffix(ENTRY_SUFFIX)?;
    if encoded.len() % 2 != 0 {
        return None;
    }
    let bytes = encoded
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let high = char::from(pair[0]).to_digit(16)?;
            let low = char::from(pair[1]).to_digit(16)?;
            Some(((high << 4) | low) as u8)
        })
        .collect::<Option<Vec<_>>>()?;
    let name = String::from_utf8(bytes).ok()?;
    (entry_filename(&name).ok()?.as_str() == filename).then_some(name)
}

fn open_private(
    directory: &File,
    filename: &str,
) -> Result<Option<File>, StoreError> {
    let file = match fs::openat(
        directory,
        filename,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => return Err(StoreError::UnsafeFile),
        Err(error) => return Err(io::Error::from(error).into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || !is_private(&metadata, 0o600) {
        return Err(StoreError::UnsafeFile);
    }
    Ok(Some(file))
}

fn read_key(directory: &File) -> Result<Option<Key>, StoreError> {
    let Some(mut file) = open_private(directory, KEY_FILE)? else {
        return Ok(None);
    };
    let mut key = Zeroizing::new([0; KEY_LEN]);
    match file.read_exact(&mut *key) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(StoreError::InvalidKey);
        }
        result => result?,
    }
    if file.read(&mut [0])? != 0 {
        return Err(StoreError::InvalidKey);
    }
    Ok(Some(key))
}

fn create_key(directory: &File) -> Result<Key, StoreError> {
    let mut key = Zeroizing::new([0; KEY_LEN]);
    random_bytes(&mut *key)?;
    let staged = StagedFile::new(directory, &*key)?;
    match fs::linkat(
        directory,
        &staged.name,
        directory,
        KEY_FILE,
        AtFlags::empty(),
    ) {
        Ok(()) => Ok(key),
        Err(Errno::EXIST) => read_key(directory)?.ok_or(StoreError::KeyMissing),
        Err(error) => Err(io::Error::from(error).into()),
    }
}

fn random_bytes(bytes: &mut [u8]) -> Result<(), StoreError> {
    getrandom::fill(bytes).map_err(|_| StoreError::Random)
}

fn decrypt(
    file: File,
    key: &Key,
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>, StoreError> {
    let mut entry = Vec::new();
    file.take((MAX_ENTRY + 1) as u64).read_to_end(&mut entry)?;
    if !(HEADER_LEN + TAG_LEN..=MAX_ENTRY).contains(&entry.len())
        || !entry.starts_with(MAGIC)
    {
        return Err(StoreError::InvalidEntry);
    }
    XChaCha20Poly1305::new((&**key).into())
        .decrypt(
            XNonce::from_slice(&entry[MAGIC.len()..HEADER_LEN]),
            Payload {
                msg: &entry[HEADER_LEN..],
                aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| StoreError::InvalidEntry)
}

/// Stage and sync data in the same directory, so publication never exposes a
/// partial file. All file operations stay relative to the open directory.
struct StagedFile<'a> {
    directory: &'a File,
    name: String,
}

impl<'a> StagedFile<'a> {
    fn new(directory: &'a File, bytes: &[u8]) -> Result<Self, StoreError> {
        let mut id = [0; 16];
        random_bytes(&mut id)?;
        let name = format!(".pending-{}", hex(&id));
        let fd = fs::openat(
            directory,
            &name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(io::Error::from)?;
        let staged = Self { directory, name };
        let mut file = File::from(fd);
        fs::fchmod(&file, Mode::RUSR | Mode::WUSR).map_err(io::Error::from)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(staged)
    }
}

impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        let _ = fs::unlinkat(self.directory, &self.name, AtFlags::empty());
    }
}
