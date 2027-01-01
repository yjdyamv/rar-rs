//! Main-header rebuilding and the locator/record helpers.

use std::io::{Seek, SeekFrom};

use super::{OriginChange, RewritePlan};
use crate::archive::RarArchive;
use crate::error::RarResult;
use crate::format::rar5::ARCHIVE_FLAG_RECOVERY;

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
    #[allow(clippy::type_complexity)] // the header position + locator fields
    pub(super) fn write_main_header(
        &mut self,
        plan: &RewritePlan,
    ) -> RarResult<(u64, Option<usize>, Option<usize>, Vec<u8>)> {
        self.write_ctx_mut().locator.quick_open = plan.quick_open.reserves_locator();
        self.write_ctx_mut().locator.quick_open_auto = plan.quick_open.is_automatic();
        self.recovery_percent = plan.rr_percent;
        let mut flags = plan.flags & !ARCHIVE_FLAG_RECOVERY;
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
        let main_start = self.stream.as_mut().unwrap().stream_position()?;
        self.write_block_header(&hdr)?;
        Ok((main_start, qo_field_pos, rr_field_pos, hdr))
    }

    /// Patch the rewritten main header with the real quick-open and/or
    /// recovery-record offsets and rewrite it in place (the offset fields were
    /// preallocated when the header was built, so the header length never
    /// changes).
    pub(crate) fn patch_main_header(
        &mut self,
        qo_offset: Option<u64>,
        rr_offset: Option<u64>,
        main_start: u64,
        qo_field_pos: Option<usize>,
        rr_field_pos: Option<usize>,
        main_hdr: &[u8],
    ) -> RarResult<()> {
        // ENCR, when present, precedes the main header. Locator offsets
        // start at the main block itself, just as in the creation writer.
        let base = main_start;
        let mut hdr = main_hdr.to_vec();
        crate::format::rar5::headers::locator::patch_locator_fields(
            &mut hdr,
            qo_offset,
            rr_offset,
            qo_field_pos,
            rr_field_pos,
            base,
        )?;
        self.stream
            .as_mut()
            .unwrap()
            .seek(SeekFrom::Start(main_start))?;
        self.write_block_header(&hdr)?;
        self.stream.as_mut().unwrap().seek(SeekFrom::End(0))?;
        Ok(())
    }
}
