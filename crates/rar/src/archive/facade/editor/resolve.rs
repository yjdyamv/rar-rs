//! Translate public operations to catalog indices before the engines perform I/O.
//! Keep format policy here; the transaction runners only see supported operations.

use super::{ArchiveEditor, EditOp, EditOptions, EditPlan};
use crate::archive::edit::rar4::{self, RecoveryChange};
use crate::archive::edit::rar5::{self, OriginChange, Replacement};
use crate::error::{RarError, RarResult};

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

impl ArchiveEditor {
    pub(super) fn resolve_plan(
        &self,
        plan: EditPlan,
        options: &EditOptions,
    ) -> RarResult<ResolvedPlan> {
        if self.archive.is_rar13() {
            return Err(RarError::unsupported(
                "editing RAR 1.3/1.4 archives is not supported",
            ));
        }
        if self.archive.is_rar15_to40() {
            return self.resolve_rar4(plan).map(ResolvedPlan::Legacy);
        }
        let mut edit = self.resolve_rar5(plan)?;
        edit.allow_replacement_password_change = options.allow_replacement_password_change;
        Ok(ResolvedPlan::Modern(edit))
    }

    fn resolve_rar4(&self, plan: EditPlan) -> RarResult<rar4::ResolvedEdit> {
        if plan.is_empty() {
            return Err(RarError::format("no members to edit"));
        }
        let mut edit = rar4::ResolvedEdit::default();
        for op in plan.ops {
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
                EditOp::SetFileVersion { .. } => {
                    return Err(RarError::unsupported(
                        "file versions are only supported for RAR5 archives; RAR 1.5-4.x keeps ;N in the name",
                    ));
                }
                EditOp::Replace { .. } => {
                    return Err(RarError::unsupported(
                        "in-place member replacement is only supported for RAR5 archives",
                    ));
                }
                EditOp::SetArchiveOrigin { .. } => {
                    return Err(RarError::unsupported(
                        "archive-origin metadata (-ams) is only supported for RAR5 archives",
                    ));
                }
            }
        }
        Ok(edit)
    }

    /// Preserve rename order for directory expansion. Repeated versions and
    /// replacements keep their last value, unlike singleton archive changes.
    fn resolve_rar5(&self, plan: EditPlan) -> RarResult<rar5::ResolvedEdit> {
        let mut edit = rar5::ResolvedEdit::default();
        for op in plan.ops {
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
                            data,
                            mtime,
                            mtime_ns,
                        },
                    );
                }
                EditOp::SetComment { comment } => {
                    set_once(&mut edit.archive.comment, comment, "comment")?
                }
                EditOp::SetMemberComment { .. } => {
                    return Err(RarError::unsupported(
                        "per-member comments are only supported for RAR 1.5-4.x archives",
                    ));
                }
                EditOp::SetRecovery { percent } => {
                    set_once(&mut edit.archive.force_rr, percent, "recovery-record")?
                }
                EditOp::SetRecoverySectors { .. } => {
                    return Err(RarError::invalid_option(
                        "an exact recovery-sector count is a legacy RAR4 option; a RAR5 recovery record is sized by percent",
                    ));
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
