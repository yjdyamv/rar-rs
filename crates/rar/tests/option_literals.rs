//! Locks the construction ergonomics of the types a caller builds.
//!
//! Operation options (Open/Extract/Writer/Append/Edit/Recovery) are opaque
//! builders: private fields, `Default`/`new()`, and chainable setters so new
//! policies stay source-compatible. Fixed value types keep public fields and
//! functional update (`Type { ..Default::default() }`). Input enums stay
//! exhaustively matchable so a new variant is a compiler error at the caller's
//! switch; returned data and errors stay `#[non_exhaustive]`.

use rar_rs::*;

#[test]
fn operation_options_are_builders_and_value_types_keep_functional_update() {
    let extract = ExtractOptions::new()
        .thread_count(ThreadCount::from(2))
        .existing_files(ExistingFilePolicy::Skip)
        .path_layout(PathLayout::Flat)
        .unlimited_unpacked_bytes();
    let filter = FilterOptions {
        delta: FilterMode::Disabled,
        ..FilterOptions::default()
    };
    let motw = MarkOfTheWeb {
        all_fields: true,
        ..MarkOfTheWeb::default()
    };
    let encode = EncodeOptions {
        method: 3,
        ..EncodeOptions::default()
    };
    let entry = EntryWriteOptions::new().compression_level(CompressionLevel::GOOD);
    let writer = WriterOptions::new()
        .time_precision(TimePrecision::Seconds)
        .with_cancel(CancelToken::new());
    let read = ReadOptions::new()
        .unlimited_unpacked_bytes()
        .max_metadata_bytes(Some(1 << 20));
    let edit = EditOptions::new().with_cancel(CancelToken::new());
    let append = AppendOptions::new()
        .save_archive_origin(true)
        .with_progress(|_, _| {});
    let recovery = RecoveryOptions::new()
        .without_password()
        .with_cancel(CancelToken::new());
    let decode = DecodeOptions::new(3, 1024, DictionarySize::from_rar5_log(4).unwrap());

    let rendered = format!("{extract:?} {writer:?} {read:?} {edit:?} {append:?} {recovery:?}");
    assert_eq!(decode.method, 3);
    assert_eq!(decode.unpacked_size, 1024);
    assert_eq!(decode.dict_size_log, 4);
    assert!(rendered.contains("path_layout: Flat"), "{rendered}");
    assert!(rendered.contains("existing_files: Skip"), "{rendered}");
    assert!(rendered.contains("time_precision"), "{rendered}");
    assert_eq!(filter.delta, FilterMode::Disabled);
    assert!(motw.all_fields);
    assert_eq!(encode.method, 3);
    assert_eq!(entry.level(), CompressionLevel::GOOD);
    assert_eq!(u8::from(CompressionLevel::GOOD), 4);
    assert_eq!(
        "4".parse::<CompressionLevel>().unwrap(),
        CompressionLevel::GOOD
    );
    assert_eq!(CompressionLevel::GOOD.to_string(), "4");
    assert_eq!(
        usize::from(ThreadCount::from(4)),
        4,
        "thread count converts to the raw usize"
    );

    let motw = MarkOfTheWeb::new()
        .all_fields(true)
        .extensions([" .JPG ", "png", ""]);
    assert!(motw.all_fields);
    assert_eq!(
        motw.extensions,
        Some(vec!["jpg".to_string(), "png".to_string()])
    );
}

#[test]
fn input_enums_are_exhaustively_matchable() {
    fn version(v: ArchiveVersion) -> &'static str {
        match v {
            ArchiveVersion::V14 => "1.4",
            ArchiveVersion::V15 => "1.5",
            ArchiveVersion::V20 => "2.0",
            ArchiveVersion::V26 => "2.6",
            ArchiveVersion::V29 => "2.9",
            ArchiveVersion::V36 => "3.6",
            ArchiveVersion::V50 => "5.0",
            ArchiveVersion::V70 => "7.0",
        }
    }
    fn policy(p: ExtractErrorPolicy) -> bool {
        match p {
            ExtractErrorPolicy::Abort => true,
            ExtractErrorPolicy::Collect => false,
        }
    }
    fn existing(p: ExistingFilePolicy) -> bool {
        match p {
            ExistingFilePolicy::Overwrite => true,
            ExistingFilePolicy::Skip => false,
            ExistingFilePolicy::Rename => false,
            ExistingFilePolicy::Freshen => false,
            ExistingFilePolicy::Update => false,
            ExistingFilePolicy::Ask(_) => false,
        }
    }
    fn solid(s: SolidMode) -> u8 {
        match s {
            SolidMode::Disabled => 0,
            SolidMode::Continuous => 1,
            SolidMode::PerVolume => 2,
            SolidMode::PerExtension => 3,
        }
    }
    fn scan(s: ScanStrategy) -> u8 {
        match s {
            ScanStrategy::Full => 0,
            ScanStrategy::PreferQuickOpen => 1,
            ScanStrategy::QuickOpenComplete => 2,
        }
    }

    assert_eq!(version(ArchiveVersion::V50), "5.0");
    assert!(policy(ExtractErrorPolicy::Abort));
    assert!(existing(ExistingFilePolicy::Overwrite));
    assert_eq!(solid(SolidMode::Disabled), 0);
    assert_eq!(scan(ScanStrategy::Full), 0);
}
