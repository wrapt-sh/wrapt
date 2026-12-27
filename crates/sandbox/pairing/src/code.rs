//! The one-time pairing code (D2).

use std::{fmt, time::Duration};

use crate::{key::Error, wire::random};

/// How long a code is valid.
pub const CODE_TTL: Duration = Duration::from_secs(10 * 60);
/// Wrong attempts after which the machine replaces the code.
pub const MAX_WRONG: u32 = 5;

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const LEN: usize = 10;

/// A code of 10 Crockford base32 characters (50 bits). `Debug` is redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingCode(String);

/// The typed code is not 10 Crockford characters.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("a pairing code has 10 letters and digits")]
pub struct InvalidCode;

impl PairingCode {
    /// A new random code.
    ///
    /// # Errors
    /// [`Error::Randomness`] when the OS has no randomness.
    pub fn generate() -> Result<Self, Error> {
        let bytes = random::<LEN>()?;
        // 256 is a multiple of 32, so masking is uniform.
        let text = bytes
            .iter()
            .map(|b| char::from(ALPHABET[usize::from(b & 31)]))
            .collect();
        Ok(Self(text))
    }

    /// Reads a typed code: case, spaces and dashes are ignored; `O` is `0`, `I` and `L` are `1`.
    ///
    /// # Errors
    /// [`InvalidCode`] for other characters or a wrong length.
    pub fn parse(input: &str) -> Result<Self, InvalidCode> {
        let mut text = String::with_capacity(LEN);
        for c in input.chars() {
            let c = match c.to_ascii_uppercase() {
                ' ' | '-' => continue,
                'O' => '0',
                'I' | 'L' => '1',
                other => other,
            };
            if !c.is_ascii() || !ALPHABET.contains(&(c as u8)) {
                return Err(InvalidCode);
            }
            text.push(c);
        }
        if text.len() == LEN {
            Ok(Self(text))
        } else {
            Err(InvalidCode)
        }
    }

    /// `XXXXX-XXXXX`.
    #[must_use]
    pub fn display(&self) -> String {
        format!("{}-{}", &self.0[..5], &self.0[5..])
    }

    /// The 10 normalized characters (the key-derivation input).
    #[must_use]
    pub fn normalized(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingCode(<redacted>)")
    }
}
