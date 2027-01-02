//! Main-header rebuilding and the locator/record helpers.

use super::{OriginChange, RewritePlan};
use crate::archive::RarArchive;
use crate::error::RarResult;
use crate::format::rar5::{ARCHIVE_FLAG_RECOVERY, ARCHIVE_FLAG_SOLID};

impl RarArchive {
    /// A rewrite without `-ams` drops the old record (WinRAR 6.23).
    pub(super) fn rewrite_main_extra(&self, extra: &[u8], origin: Option<OriginChange>) -> Vec<u8> {
        let mut extra = crate::format::rar5::headers::retain_extra_records(
            extra,
            &[crate::format::rar5::EXTRA_ARCHIVE_METADATA],
        );
        if let Some(OriginChange::Save(time)) = origin {
            let name = self
                .path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            extra.extend(crate::format::rar5::headers::archive_metadata_record(
                &name,
                time.unwrap_or_else(std::time::SystemTime::now),
            ));
        }
        extra
    }

    /// Write the planned main header, reserving fields for locator patching.
    pub(super) fn write_main_header(&mut self, plan: &RewritePlan) -> RarResult<()> {
        self.write_ctx_mut().locator.quick_open = plan.quick_open.reserves_locator();
        self.write_ctx_mut().locator.quick_open_auto = plan.quick_open.is_automatic();
        self.recovery_percent = plan.rr_percent;
        let mut flags = plan.flags & !ARCHIVE_FLAG_RECOVERY;
        // A CLI rewrite can append a new Solid run after a copied prefix.
        if self.write_ctx().solid.mode {
            flags |= ARCHIVE_FLAG_SOLID;
        }
        if plan.rr_percent.is_some() {
            flags |= ARCHIVE_FLAG_RECOVERY;
        }
        let (hdr, qo_field_pos, rr_field_pos) =
            crate::format::rar5::headers::locator::build_main_header(
                flags,
                &plan.extra,
                plan.quick_open.reserves_locator(),
                plan.rr_percent.is_some(),
                None,
                crate::format::rar5::headers::locator::DEFAULT_OFFSET_WIDTH,
            );
        self.write_locator_header(&hdr, qo_field_pos, rr_field_pos)
    }
}
