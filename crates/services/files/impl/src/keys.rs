//! Store keys (plan D9). Served keys follow ADR-0014's layout with UUIDs only: no filename and
//! nothing a client chooses ever appears in a key. Staging keys name no owner.

use uuid::Uuid;
use wrapt_files_api::Purpose;

/// Where a single upload's presigned PUT writes: `incoming/<file_id>`.
#[must_use]
pub fn staging_key(file_id: Uuid) -> String {
    format!("incoming/{file_id}")
}

/// A path segment made of `[a-z0-9_-]` only (module and entity-type names already are).
fn segment(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `<module>/<entity_type>/<owner_id>/`: everything the service writes for an owner.
#[must_use]
pub fn owner_prefix(module: &str, entity_type: &str, owner_id: Uuid) -> String {
    format!("{}/{}/{owner_id}/", segment(module), segment(entity_type))
}

fn file_prefix(
    module: &str,
    entity_type: &str,
    owner_id: Uuid,
    purpose: Purpose,
    file_id: Uuid,
) -> String {
    format!(
        "{}{}/{file_id}/",
        owner_prefix(module, entity_type, owner_id),
        purpose.as_str()
    )
}

/// A completion attempt's private copy of a single upload:
/// `<module>/<entity_type>/<owner_id>/<purpose>/<file_id>/<attempt_id>`.
#[must_use]
pub fn attempt_key(
    module: &str,
    entity_type: &str,
    owner_id: Uuid,
    purpose: Purpose,
    file_id: Uuid,
    attempt_id: Uuid,
) -> String {
    format!(
        "{}{attempt_id}",
        file_prefix(module, entity_type, owner_id, purpose, file_id)
    )
}

/// The key a multipart upload assembles:
/// `<module>/<entity_type>/<owner_id>/<purpose>/<file_id>/multipart`.
#[must_use]
pub fn multipart_key(
    module: &str,
    entity_type: &str,
    owner_id: Uuid,
    purpose: Purpose,
    file_id: Uuid,
) -> String {
    format!(
        "{}multipart",
        file_prefix(module, entity_type, owner_id, purpose, file_id)
    )
}

/// The `<file_id>` segment of a key under an owner prefix, when it has the layout above.
#[must_use]
pub fn file_id_of_key(key: &str) -> Option<Uuid> {
    let mut parts = key.split('/');
    let (_module, _type, _owner, _purpose, file, _last) = (
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
    );
    if parts.next().is_some() {
        return None;
    }
    Uuid::parse_str(file).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_keys_name_no_owner_and_no_filename() {
        let id = Uuid::now_v7();
        let key = staging_key(id);
        assert_eq!(key, format!("incoming/{id}"));
    }

    #[test]
    fn served_keys_follow_the_layout_with_uuids_only() {
        let (owner, file, attempt) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let a = attempt_key("tasks", "task", owner, Purpose::Attachment, file, attempt);
        assert_eq!(a, format!("tasks/task/{owner}/attachment/{file}/{attempt}"));
        let m = multipart_key("notes", "page", owner, Purpose::Image, file);
        assert_eq!(m, format!("notes/page/{owner}/image/{file}/multipart"));
        assert!(a.starts_with(&owner_prefix("tasks", "task", owner)));
        assert_eq!(file_id_of_key(&a), Some(file));
        assert_eq!(file_id_of_key(&m), Some(file));
        assert_eq!(file_id_of_key(&staging_key(file)), None);
        assert_eq!(file_id_of_key(&format!("{a}/extra")), None);
    }

    #[test]
    fn odd_module_or_type_names_cannot_add_path_segments() {
        let owner = Uuid::now_v7();
        assert_eq!(
            owner_prefix("a/b", "../c", owner),
            format!("a_b/___c/{owner}/")
        );
    }
}
