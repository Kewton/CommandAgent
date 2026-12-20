//! Writing `~/.commandagent/credentials.env` and validating a key value.
//!
//! Only one new line is ever written, into a file that does not exist yet.
//! An existing file is never opened for writing, replaced, or appended to.
//! The value lives in a zeroizing fixed-capacity buffer and never appears in a
//! refusal, a message, or `Debug`.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::sensitive_data::{MAX_DOTENV_BYTES, SecretCatalog, parse_dotenv};

pub(crate) const MAX_SECRET_VALUE_BYTES: usize = 512;
pub(crate) const SECRET_INPUT_CAPACITY: usize = 4096;
pub(crate) const SECRET_LINE_CAPACITY: usize = 1024;

/// Fixed-capacity bytes that are zeroed on drop and never printed in `Debug`.
pub(crate) struct SecretBuffer<const N: usize> {
    bytes: Box<[u8; N]>,
    len: usize,
}

impl<const N: usize> SecretBuffer<N> {
    pub(crate) fn new() -> Self {
        Self {
            bytes: Box::new([0_u8; N]),
            len: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn from_bytes(raw: &[u8]) -> Option<Self> {
        if raw.len() > N {
            return None;
        }
        let mut buffer = Self::new();
        for byte in raw {
            buffer.push(*byte);
        }
        Some(buffer)
    }

    pub(crate) fn push(&mut self, byte: u8) -> bool {
        if self.len == N {
            return false;
        }
        self.bytes[self.len] = byte;
        self.len += 1;
        true
    }

    pub(crate) fn pop(&mut self) {
        if self.len > 0 {
            self.len -= 1;
            self.bytes[self.len] = 0;
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(self.as_bytes()).ok()
    }
}

impl<const N: usize> Default for SecretBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> fmt::Debug for SecretBuffer<N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("<redacted>")
    }
}

impl<const N: usize> Drop for SecretBuffer<N> {
    fn drop(&mut self) {
        for byte in self.bytes.iter_mut() {
            // SAFETY: `byte` is a valid mutable reference for a volatile write.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
    }
}

pub(crate) type SecretInput = SecretBuffer<SECRET_INPUT_CAPACITY>;
type SecretLine = SecretBuffer<SECRET_LINE_CAPACITY>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueRefusal {
    Empty,
    TooLong,
    Character,
    Registration,
    DotenvMismatch,
}

impl ValueRefusal {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Empty => "the entered value is empty",
            Self::TooLong => "the entered value is too long for an API key",
            Self::Character => {
                "the entered value cannot be used as an API key (invalid character or length)"
            }
            Self::Registration => {
                "the entered value cannot be registered as an API key (too short or reserved)"
            }
            Self::DotenvMismatch => {
                "the entered value cannot be represented as a single credentials.env line"
            }
        }
    }
}

pub(crate) fn is_allowed_key_name(key_name: &str) -> bool {
    matches!(
        key_name,
        "OPENAI_API_KEY" | "GEMINI_API_KEY" | "ANTHROPIC_API_KEY"
    )
}

fn strip_line_ending_once(value: &str) -> &str {
    value
        .strip_suffix("\r\n")
        .or_else(|| value.strip_suffix('\n'))
        .or_else(|| value.strip_suffix('\r'))
        .unwrap_or(value)
}

fn credential_line(key_name: &str, value: &str) -> Option<SecretLine> {
    let mut line = SecretLine::new();
    for byte in key_name.bytes() {
        if !line.push(byte) {
            return None;
        }
    }
    if !line.push(b'=') {
        return None;
    }
    for byte in value.bytes() {
        if !line.push(byte) {
            return None;
        }
    }
    if !line.push(b'\n') {
        return None;
    }
    Some(line)
}

/// Validate a value for `credentials.env`. Returns the value with one trailing
/// newline removed; every refusal is a fixed message that names no byte, no
/// length, and no position.
pub(crate) fn validate_credential_value<'a>(
    key_name: &str,
    raw: &'a str,
) -> Result<&'a str, ValueRefusal> {
    if !is_allowed_key_name(key_name) {
        return Err(ValueRefusal::Registration);
    }
    let value = strip_line_ending_once(raw);
    if value.is_empty() {
        return Err(ValueRefusal::Empty);
    }
    if value.len() > MAX_SECRET_VALUE_BYTES {
        return Err(ValueRefusal::TooLong);
    }
    if value
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(ValueRefusal::Character);
    }
    if value
        .chars()
        .any(|character| matches!(character, '=' | '#' | '"' | '\'' | '`' | '$'))
    {
        return Err(ValueRefusal::Character);
    }
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential(key_name, value)
        .map_err(|_| ValueRefusal::Registration)?;
    let line = credential_line(key_name, value).ok_or(ValueRefusal::Character)?;
    let line_text = line.as_str().ok_or(ValueRefusal::Character)?;
    if line_text.len() > MAX_DOTENV_BYTES {
        return Err(ValueRefusal::TooLong);
    }
    let parsed = parse_dotenv(line_text);
    if parsed.len() != 1 || parsed[0].0 != key_name || parsed[0].1 != value {
        return Err(ValueRefusal::DotenvMismatch);
    }
    Ok(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CredentialsOutcome {
    Written(PathBuf),
    Existing(PathBuf),
    Unsupported(PathBuf),
}

pub(crate) fn credentials_path(home: &Path) -> PathBuf {
    home.join(".commandagent").join("credentials.env")
}

/// Whether `credentials.env` exists and satisfies the regular-private-file
/// requirement. A symlink, directory, FIFO, foreign owner, permissive mode, or
/// hard link is reported as an error instead of `false`.
#[cfg(unix)]
pub(crate) fn credentials_state(home: &Path) -> anyhow::Result<bool> {
    use std::os::fd::AsRawFd;

    let path = credentials_path(home);
    let base = super::secure_fs::open_base(home)?;
    let Some(dir) = super::secure_fs::open_existing_commandagent_dir(home, base.as_raw_fd())?
    else {
        return Ok(false);
    };
    Ok(
        super::secure_fs::open_existing(dir.as_raw_fd(), c"credentials.env", &path, true)?
            .is_some(),
    )
}

#[cfg(not(unix))]
pub(crate) fn credentials_state(home: &Path) -> anyhow::Result<bool> {
    Ok(credentials_path(home).exists())
}

#[cfg(unix)]
pub(crate) fn write_credentials(
    home: &Path,
    key_name: &str,
    value: &SecretInput,
    ops: &super::secure_fs::CreateOps,
) -> anyhow::Result<CredentialsOutcome> {
    use std::os::fd::AsRawFd;

    let path = credentials_path(home);
    let text = value
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("{}: value is not valid UTF-8", path.display()))?;
    let checked = validate_credential_value(key_name, text)
        .map_err(|refusal| anyhow::anyhow!("{}: {}", path.display(), refusal.message()))?;
    let line = credential_line(key_name, checked).ok_or_else(|| {
        anyhow::anyhow!("{}: {}", path.display(), ValueRefusal::Character.message())
    })?;
    let base = super::secure_fs::open_base(home)?;
    let (dir, _) = super::secure_fs::open_or_create_commandagent_dir(home, base.as_raw_fd())?;
    let name = c"credentials.env";
    if super::secure_fs::open_existing(dir.as_raw_fd(), name, &path, true)?.is_some() {
        return Ok(CredentialsOutcome::Existing(path));
    }
    match super::secure_fs::create_new_file(dir.as_raw_fd(), name, &path, line.as_bytes(), ops)? {
        super::secure_fs::CreateOutcome::Created => Ok(CredentialsOutcome::Written(path)),
        super::secure_fs::CreateOutcome::AlreadyExists => {
            if super::secure_fs::open_existing(dir.as_raw_fd(), name, &path, true)?.is_some() {
                Ok(CredentialsOutcome::Existing(path))
            } else {
                Err(anyhow::anyhow!(
                    "{}: could not create the file atomically",
                    path.display()
                ))
            }
        }
        super::secure_fs::CreateOutcome::Unsupported => Ok(CredentialsOutcome::Unsupported(path)),
    }
}

#[cfg(not(unix))]
pub(crate) fn write_credentials(
    home: &Path,
    key_name: &str,
    value: &SecretInput,
    _ops: &(),
) -> anyhow::Result<CredentialsOutcome> {
    let path = credentials_path(home);
    let text = value
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("{}: value is not valid UTF-8", path.display()))?;
    validate_credential_value(key_name, text)
        .map_err(|refusal| anyhow::anyhow!("{}: {}", path.display(), refusal.message()))?;
    Ok(CredentialsOutcome::Unsupported(path))
}
