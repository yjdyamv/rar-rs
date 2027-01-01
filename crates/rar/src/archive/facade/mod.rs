//! Public role API types: reader, writer, editor and their option/report
//! structs. Facades delegate to the private session engine and never touch
//! container bytes directly.

pub(crate) mod editor;
pub(crate) mod entries;
pub(crate) mod info;
pub(crate) mod open_options;
mod operation;
pub(crate) mod reader;
pub(crate) mod writer;

pub use editor::{ArchiveEditor, EditOp, EditOptions, EditPlan, EditReport};
pub use entries::{Entries, Entry, EntryId, EntryMatches};
pub use info::{ArchiveHealth, ArchiveInfo, ArchiveOrigin};
pub use open_options::{OpenOptions, RecoveryRecord, SalvageOptions, ScanStrategy};
pub use reader::{ArchiveReader, VerificationFailure, VerificationReport, VolumeOwnershipReport};
pub use writer::{
    AppendOptions, ArchiveWriter, CompressionLevel, EntryWriteOptions, RedirectMember, SolidMode,
    ThreadCount, WriteEntry, WriteReport, WriterOptions,
};
