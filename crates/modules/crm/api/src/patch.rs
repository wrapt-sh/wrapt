//! Merge-patch serde helpers kept here so the public contract needs no HTTP dependency.

use serde::{Deserialize, Deserializer};

/// A supplied nullable member becomes `Some(None)` for null; serde's default handles absence.
pub(crate) fn nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// A supplied non-nullable member must decode as its value type, including when it is null.
pub(crate) fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}
