//! Archive and per-member comments.

use crate::args::{CommentArgs, CommentWriteArgs, FileCommentArgs};
use crate::edit::open_editor_bad_archive;
use crate::error::CliError;
use crate::error::CliResult;
use crate::parse;
use crate::runtime::CliContext;
use rar_cli::info;

/// Read a `-z<file>` comment source. A missing or unreadable file is
/// WinRAR's open error (exit 6), not a generic fatal failure.
pub(crate) fn read_comment_file(file: &str) -> CliResult<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    std::fs::File::open(file)
        .and_then(|mut handle| handle.read_to_end(&mut data))
        .map_err(|e| {
            CliError::with_fixed_code(format!("Cannot open {file}: {e}"), crate::error::EXIT_OPEN)
        })?;
    Ok(data)
}

/// Read and transcode a requested comment once, before opening a writer.
pub(crate) fn read_comment(file: &str) -> CliResult<Vec<u8>> {
    let data = if file.is_empty() {
        use std::io::Read;
        let mut data = Vec::new();
        std::io::stdin()
            .read_to_end(&mut data)
            .map_err(|e| CliError::from(e).context("stdin"))?;
        data
    } else {
        read_comment_file(file)?
    };
    Ok(crate::charset::comment_input(data))
}

/// Set the archive comment (like `rar c`), from stdin or `-z<file>`;
/// empty input removes the comment.
pub(crate) fn cmd_comment_set(
    args: &CommentArgs,
    misc: &parse::MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    let comment = read_comment(misc.comment_file.as_deref().unwrap_or_default())?;
    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.archive);
    let Some(mut editor) = crate::edit::open_editor_or_optional(
        &resolved_archive,
        args.password.password.as_deref(),
        crate::error::EXIT_NO_FILES,
        ctx,
    )?
    else {
        return Ok(());
    };
    let remove = comment.is_empty();
    editor
        .apply(rar_rs::EditPlan::new().set_comment(comment))
        .map_err(|e| CliError::from(e).context("comment"))?;
    if remove {
        info!("Comment removed from {archive}", archive = resolved_archive);
    } else {
        info!("Comment added to {archive}", archive = resolved_archive);
    }
    Ok(())
}

/// Set a member's file comment (like `rar cf`), from stdin or `-z<file>`;
/// empty input removes the member's comment. RAR 1.5–4.x only (RAR5 has no
/// per-member comment block).
pub(crate) fn cmd_file_comment_set(
    args: &FileCommentArgs,
    misc: &parse::MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    use std::io::Read;
    let mut comment = Vec::new();
    // A bare `-z` (empty value) reads stdin, like WinRAR.
    if let Some(file) = misc.comment_file.as_deref().filter(|file| !file.is_empty()) {
        comment = read_comment_file(file)?;
    } else {
        std::io::stdin()
            .read_to_end(&mut comment)
            .map_err(|e| format!("stdin: {e}"))?;
    }
    let mut editor = open_editor_bad_archive(
        &args.archive,
        args.password.password.as_deref(),
        crate::error::EXIT_NO_FILES,
        ctx,
    )?;
    let comment = crate::charset::comment_input(comment);
    let id = editor
        .unique_entry(&args.member)
        .map_err(|e| CliError::from(e).context(format!("cf: {}", args.member)))?;
    let remove = comment.is_empty();
    editor
        .apply(rar_rs::EditPlan::new().set_member_comment(id, comment))
        .map_err(|e| CliError::from(e).context("cf"))?;
    if remove {
        info!(
            "Comment removed from {member} in {archive}",
            member = args.member,
            archive = args.archive
        );
    } else {
        info!(
            "Comment added to {member} in {archive}",
            member = args.member,
            archive = args.archive
        );
    }
    Ok(())
}

/// Write the archive comment to stdout or a file (like `rar cw`).
pub(crate) fn cmd_comment_write(args: &CommentWriteArgs, ctx: &mut CliContext) -> CliResult<()> {
    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.archive);
    let mut options = rar_rs::OpenOptions::new();
    if let Some(pw) = &args.password.password {
        options = options.password(pw);
    }
    if let Some(token) = ctx.cancel() {
        options = options.with_cancel(token.clone());
    }
    let mut rar = match rar_rs::ArchiveReader::open_with(&resolved_archive, options) {
        Ok(rar) => rar,
        // A set with a missing part still carries its comment in the volumes
        // that are present, and WinRAR prints it (`cw` never decodes a
        // member); fall back to the tolerant scan for that case.
        Err(error) if error.missing_volume_member().is_some() => {
            let mut salvage = rar_rs::SalvageOptions::new();
            if let Some(password) = args.password.password.as_deref() {
                salvage = salvage.password(password);
            }
            if let Some(token) = ctx.cancel() {
                salvage = salvage.with_cancel(token.clone());
            }
            rar_rs::ArchiveReader::open_salvage_with(&resolved_archive, salvage)
                .map_err(|error| CliError::from_rar(error, crate::error::FailureSite::OpenRead))?
        }
        Err(error) if error.is_not_rar_archive() => {
            return Err(CliError::bad_archive(std::path::Path::new(
                &resolved_archive,
            )));
        }
        Err(error)
            if error
                .io_error()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            crate::archive_ops::report_cannot_open(
                std::path::Path::new(&resolved_archive),
                error.io_error(),
            );
            return Err(CliError::silent(crate::error::EXIT_NO_FILES));
        }
        Err(error) => {
            return Err(CliError::from_rar(
                error,
                crate::error::FailureSite::OpenRead,
            ));
        }
    };
    let Some(comment) = rar.comment().map_err(|e| CliError::from(e).context("cw"))? else {
        info!("Comment is not present");
        return Ok(());
    };
    let comment = crate::charset::comment_output(&comment).unwrap_or(comment);
    if let Some(file) = &args.output {
        std::fs::write(file, &comment).map_err(|e| format!("write comment file {file}: {e}"))?;
        info!("Write comment to {file}");
    } else {
        use std::io::Write;
        std::io::stdout()
            .write_all(&comment)
            .map_err(|e| format!("stdout: {e}"))?;
    }
    Ok(())
}
