//! Pure upload arithmetic (plan D6, D7): which mode a size gets, how many parts, how long a URL
//! lives, and the size every part of a multipart upload must have.

use std::time::Duration;

use wrapt_core::{FieldError, Timestamp};
use wrapt_files_api::UploadMode;

use crate::config::FilesLimits;

/// How an upload of a given size travels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadPlan {
    /// Single PUT or multipart.
    pub mode: UploadMode,
    /// The size of every part but the last. For a single upload it is the declared size, at
    /// least 1 so the stored value satisfies `part_size > 0` (an empty file is legal).
    pub part_size: u64,
    /// The number of parts, from 1.
    pub part_count: u32,
}

impl FilesLimits {
    /// Plans an upload of `size` bytes.
    ///
    /// # Errors
    /// `/size` above the attachment limit; `/sha256` when a digest is declared for a
    /// multipart upload (multipart integrity is a follow-up, D7).
    pub fn plan(&self, size: u64, has_sha256: bool) -> Result<UploadPlan, Vec<FieldError>> {
        if size > self.attachment_max {
            return Err(vec![FieldError::new(
                "/size",
                "too_large",
                format!("a file may be at most {} bytes", self.attachment_max),
            )]);
        }
        if size <= self.single_max {
            return Ok(UploadPlan {
                mode: UploadMode::Single,
                part_size: size.max(1),
                part_count: 1,
            });
        }
        if has_sha256 {
            return Err(vec![FieldError::new(
                "/sha256",
                "not_supported",
                format!(
                    "a sha256 can be declared only for files up to {} bytes",
                    self.single_max
                ),
            )]);
        }
        let part_size = if size > self.large_threshold {
            self.large_part_size
        } else {
            self.part_size
        };
        let count = size.div_ceil(part_size);
        let part_count = u32::try_from(count).map_err(|_| {
            vec![FieldError::new(
                "/size",
                "too_large",
                "the file needs too many parts",
            )]
        })?;
        Ok(UploadPlan {
            mode: UploadMode::Multipart,
            part_size,
            part_count,
        })
    }

    /// The lifetime of a URL issued at `now` for an upload that expires at `expires_at`:
    /// `url_ttl_s`, capped so the URL never outlives the upload (and at least one second).
    #[must_use]
    pub fn url_ttl(&self, now: Timestamp, expires_at: Timestamp) -> Duration {
        let remaining = expires_at.as_jiff().as_second() - now.as_jiff().as_second();
        let secs = u64::try_from(remaining).unwrap_or(0);
        Duration::from_secs(self.url_ttl_s.min(secs).max(1))
    }
}

/// The exact size part `n` (from 1) of an upload of `size` bytes must have: `part_size` for
/// every part but the last, the remainder for the last; `None` outside `1..=part_count`.
#[must_use]
pub fn expected_part_size(size: u64, part_size: u64, part_count: u32, n: u32) -> Option<u64> {
    if n == 0 || n > part_count {
        return None;
    }
    if n < part_count {
        Some(part_size)
    } else {
        Some(size - u64::from(part_count - 1) * part_size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;

    fn ts(sec: i64) -> Timestamp {
        Timestamp::from_jiff(jiff::Timestamp::from_second(sec).unwrap())
    }

    #[test]
    fn a_hundred_mib_is_single_and_one_byte_more_is_multipart_with_seven_parts() {
        let l = FilesLimits::default();
        let single = l.plan(100 * MIB, false).unwrap();
        assert_eq!(single.mode, UploadMode::Single);
        assert_eq!((single.part_size, single.part_count), (100 * MIB, 1));
        let multi = l.plan(100 * MIB + 1, false).unwrap();
        assert_eq!(multi.mode, UploadMode::Multipart);
        assert_eq!((multi.part_size, multi.part_count), (16 * MIB, 7));
    }

    #[test]
    fn an_empty_file_is_a_single_upload_with_a_positive_part_size() {
        let p = FilesLimits::default().plan(0, true).unwrap();
        assert_eq!(
            (p.mode, p.part_size, p.part_count),
            (UploadMode::Single, 1, 1)
        );
    }

    #[test]
    fn five_gib_is_the_ceiling() {
        let l = FilesLimits::default();
        assert_eq!(l.plan(5 * GIB, false).unwrap().part_count, 320);
        let err = l.plan(5 * GIB + 1, false).unwrap_err();
        assert_eq!(err[0].pointer, "/size");
    }

    #[test]
    fn the_large_part_size_applies_above_the_threshold() {
        let l = FilesLimits {
            attachment_max: 20 * GIB,
            ..FilesLimits::default()
        };
        assert_eq!(l.plan(10 * GIB, false).unwrap().part_size, 16 * MIB);
        let p = l.plan(10 * GIB + 1, false).unwrap();
        assert_eq!((p.part_size, p.part_count), (64 * MIB, 161));
    }

    #[test]
    fn a_sha256_with_a_multipart_size_is_refused() {
        let l = FilesLimits::default();
        assert!(l.plan(100 * MIB, true).is_ok());
        let err = l.plan(100 * MIB + 1, true).unwrap_err();
        assert_eq!(err[0].pointer, "/sha256");
        // The size error wins over the digest error above the ceiling.
        assert_eq!(l.plan(6 * GIB, true).unwrap_err()[0].pointer, "/size");
    }

    #[test]
    fn url_ttl_is_capped_at_the_upload_expiry() {
        let l = FilesLimits::default();
        assert_eq!(l.url_ttl(ts(0), ts(86_400)), Duration::from_secs(3600));
        assert_eq!(l.url_ttl(ts(0), ts(600)), Duration::from_secs(600));
        assert_eq!(l.url_ttl(ts(0), ts(0)), Duration::from_secs(1));
        assert_eq!(l.url_ttl(ts(10), ts(0)), Duration::from_secs(1));
    }

    #[test]
    fn expected_part_sizes_add_up() {
        let (size, part, count) = (100 * MIB + 1, 16 * MIB, 7);
        let total: u64 = (1..=count)
            .map(|n| expected_part_size(size, part, count, n).unwrap())
            .sum();
        assert_eq!(total, size);
        assert_eq!(expected_part_size(size, part, count, 7), Some(4 * MIB + 1));
        assert_eq!(expected_part_size(size, part, count, 0), None);
        assert_eq!(expected_part_size(size, part, count, 8), None);
    }
}
