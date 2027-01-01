//! The official marketplace of a build of Wrapt: a file that is compiled into the server. The
//! release tools read the same file, so this is the one place that says what it may contain.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::signing::{OFFICIAL_KIND, fingerprint};

/// Address and keys of the official marketplace. They come from the program and from nowhere else:
/// neither an index nor an administrator nor the database can change them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfficialMarketplace {
    /// The id, which its index has too. Nobody can add another marketplace with it.
    pub id: String,
    /// The name people see.
    pub name: String,
    /// The git repository of the index.
    pub url: String,
    /// The public keys that may sign the index: none in a build that has no official marketplace,
    /// else the one that signs and a spare.
    pub keys: Vec<String>,
}

impl OfficialMarketplace {
    /// Reads the file.
    ///
    /// # Errors
    /// What is wrong with it: a field that nobody reads, a line that is not a public key, a key of
    /// a kind that we do not sign with, or only one key. With one, a lost key would leave every
    /// installation without updates.
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let different = file.fingerprints()?.len();
        let mut kinds = file.keys.iter().filter_map(|k| k.split_whitespace().next());
        if let Some(other) = kinds.find(|kind| *kind != OFFICIAL_KIND) {
            return Err(format!("the key is {other}, not {OFFICIAL_KIND}"));
        }
        if different != file.keys.len() {
            return Err("the same key is there twice".to_owned());
        }
        if different == 1 {
            return Err("there is only one key: the spare is missing".to_owned());
        }
        Ok(file)
    }

    /// The fingerprints of the keys.
    ///
    /// # Errors
    /// The first line that is not a public key.
    pub fn fingerprints(&self) -> Result<BTreeSet<String>, String> {
        self.keys
            .iter()
            .map(|k| fingerprint(k).map_err(|e| e.to_string()))
            .collect()
    }
}
