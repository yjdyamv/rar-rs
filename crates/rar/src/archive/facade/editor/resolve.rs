//! Translate public operations to catalog indices before the engines perform I/O.
//! Check container capabilities before handing operations to the transaction runners.

use super::{ArchiveEditor, EditOp, EditOptions, EditPlan};
use crate::archive::edit::rar4::{self, RecoveryChange};
use crate::archive::edit::rar5::{self, OriginChange, Replacement};
use crate::error::{RarError, RarResult};
use crate::version::ContainerCapabilities;

pub(super) enum ResolvedPlan {
    Legacy(rar4::ResolvedEdit),
    Modern(rar5::ResolvedEdit),
}

impl EditPlan {
    /// Normalize the legacy options entry point before counting operations.
    pub(super) fn merge_origin(&mut self, options: &EditOptions) -> RarResult<()> {
        if let Some((enabled, time)) = options.archive_origin {
            if self
                .ops
                .iter()
                .any(|op| matches!(op, EditOp::SetArchiveOrigin { .. }))
            {
                return Err(RarError::invalid_option(
                    "archive origin was requested both on the edit plan and in EditOptions",
                ));
            }
            self.ops.push(EditOp::SetArchiveOrigin { enabled, time });
        }
        Ok(())
    }
}

fn set_once<T>(slot: &mut Option<T>, value: T, field: &str) -> RarResult<()> {
    if slot.is_some() {
        return Err(RarError::invalid_option(format!(
            "an edit plan can carry only one {field} change"
        )));
    }
    *slot = Some(value);
    Ok(())
}

impl EditOp {
    fn check_support(&self, caps: &ContainerCapabilities) -> RarResult<()> {
        match self {
            Self::Delete { .. } | Self::Rename { .. } | Self::SetComment { .. } => Ok(()),
            Self::Replace { .. } => caps.replace_member.require(),
            Self::SetMemberComment { .. } => caps.edit_member_comment.require(),
            Self::SetFileVersion { .. } => caps.file_version.require(),
            Self::SetArchiveOrigin { .. } => caps.archive_origin.require(),
            Self::SetRecovery { .. } => caps.recovery_record.require(),
            Self::SetRecoverySectors { .. } => caps.recovery_sectors.require_option(),
        }
    }
}

impl ArchiveEditor {
    pub(super) fn resolve_plan(
        &self,
        plan: EditPlan,
        options: &EditOptions,
    ) -> RarResult<ResolvedPlan> {
        self.archive.family.capabilities().edit.require()?;
        if self.archive.is_rar15_to40() {
            return self.resolve_rar4(plan).map(ResolvedPlan::Legacy);
        }
        let mut edit = self.resolve_rar5(plan, options)?;
        edit.archive.quick_open = options.quick_open;
        edit.allow_replacement_password_change = options.allow_replacement_password_change;
        if options.encrypt_replacements && !edit.replacements.is_empty() {
            if self.archive.password.as_deref().is_none_or(str::is_empty) {
                return Err(RarError::invalid_option(
                    "encrypted replacement requires a password",
                ));
            }
            for replacement in edit.replacements.values_mut() {
                replacement.encrypt = true;
            }
        }
        Ok(ResolvedPlan::Modern(edit))
    }

    fn resolve_rar4(&self, plan: EditPlan) -> RarResult<rar4::ResolvedEdit> {
        if plan.is_empty() {
            return Err(RarError::format("no members to edit"));
        }
        let mut edit = rar4::ResolvedEdit::default();
        let caps = self.archive.family.capabilities();
        for op in plan.ops {
            op.check_support(caps)?;
            match op {
                EditOp::Delete { id } => edit.deletes.push(self.resolve_id(id)?),
                EditOp::Rename { id, new_name } => {
                    edit.renames.push((self.resolve_id(id)?, new_name))
                }
                EditOp::SetComment { comment } => set_once(&mut edit.comment, comment, "comment")?,
                EditOp::SetMemberComment { id, comment } => {
                    let value = (!comment.is_empty()).then_some(comment);
                    edit.member_comments.push((self.resolve_id(id)?, value));
                }
                EditOp::SetRecovery { percent } => set_once(
                    &mut edit.recovery,
                    RecoveryChange::Percent(percent),
                    "recovery-record",
                )?,
                EditOp::SetRecoverySectors { count } => set_once(
                    &mut edit.recovery,
                    RecoveryChange::Sectors(count),
                    "recovery-record",
                )?,
                EditOp::SetFileVersion { .. }
                | EditOp::Replace { .. }
                | EditOp::SetArchiveOrigin { .. } => {
                    return Err(RarError::invalid_state("missing RAR4 edit translation"));
                }
            }
        }
        Ok(edit)
    }

    /// Preserve rename order for directory expansion. Repeated versions and
    /// replacements keep their last value, unlike singleton archive changes.
    fn resolve_rar5(&self, plan: EditPlan, options: &EditOptions) -> RarResult<rar5::ResolvedEdit> {
        let mut edit = rar5::ResolvedEdit::default();
        let caps = self.archive.family.capabilities();
        for op in plan.ops {
            op.check_support(caps)?;
            match op {
                EditOp::Delete { id } => edit.deletes.push(self.resolve_id(id)?),
                EditOp::Rename { id, new_name } => {
                    edit.renames.push((self.resolve_id(id)?, new_name))
                }
                EditOp::SetFileVersion { id, version } => {
                    edit.versions.insert(self.resolve_id(id)?, version);
                }
                EditOp::Replace {
                    id,
                    data,
                    mtime,
                    mtime_ns,
                } => {
                    edit.replacements.insert(
                        self.resolve_id(id)?,
                        Replacement {
                            encrypt: false,
                            encoding: options.replacement_encoding.get(&id).copied(),
                            data,
                            mtime,
                            mtime_ns,
                        },
                    );
                }
                EditOp::SetComment { comment } => {
                    set_once(&mut edit.archive.comment, comment, "comment")?
                }
                EditOp::SetRecovery { percent } => {
                    set_once(&mut edit.archive.force_rr, percent, "recovery-record")?
                }
                EditOp::SetMemberComment { .. } | EditOp::SetRecoverySectors { .. } => {
                    return Err(RarError::invalid_state("missing RAR5 edit translation"));
                }
                EditOp::SetArchiveOrigin { enabled, time } => {
                    let change = if enabled {
                        OriginChange::Save(time)
                    } else {
                        OriginChange::Remove
                    };
                    set_once(&mut edit.archive.origin, change, "archive-origin")?;
                }
            }
        }
        Ok(edit)
    }
}

#[cfg(test)]
mod tests {
    use super::{ArchiveEditor, EditPlan, RarError};
    use crate::{ArchiveVersion, ArchiveWriter, WriterOptions};

    #[test]
    fn family_gates_match_for_editor_queries_validation_and_apply() {
        for version in [ArchiveVersion::V29, ArchiveVersion::V50] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("edit.rar");
            let mut writer =
                ArchiveWriter::create_with(&path, WriterOptions::new().compression(version))
                    .unwrap();
            writer.add_bytes("a", b"a").unwrap();
            writer.finish().unwrap();
            let mut editor = ArchiveEditor::open(&path).unwrap();
            let id = editor.unique_entry("a").unwrap();
            let modern = version == ArchiveVersion::V50;
            assert_eq!(editor.member_is_replaceable(id).unwrap(), modern);
            let unsupported = if modern {
                let sectors = EditPlan::new().set_recovery_sectors(1);
                assert!(matches!(
                    editor.validate(&sectors),
                    Err(RarError::InvalidOption(_))
                ));
                assert!(matches!(
                    editor.apply(sectors),
                    Err(RarError::InvalidOption(_))
                ));
                vec![EditPlan::new().set_member_comment(id, "comment")]
            } else {
                vec![
                    EditPlan::new().replace_raw(id, b"new", 0, 0),
                    EditPlan::new().set_file_version(id, 1),
                    EditPlan::new().set_archive_origin(true),
                ]
            };
            for plan in unsupported {
                assert!(matches!(
                    editor.validate(&plan),
                    Err(RarError::Unsupported(_))
                ));
                assert!(matches!(editor.apply(plan), Err(RarError::Unsupported(_))));
            }
        }
    }
}
