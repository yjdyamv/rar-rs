//! Locks the construction ergonomics of the types a caller builds.
//!
//! Input options with `pub` fields are built with functional update
//! (`Type { ..Default::default() }`), as the `ExtractOptions` `# Stability`
//! section and `docs/PITFALLS.md` describe. `#[non_exhaustive]` would forbid
//! that syntax (E0639) from every other crate; input enums stay exhaustively
//! matchable so a new variant is a compiler error at the caller's switch.
//! Sealing belongs on data the library returns (`FileHeader`, `StreamInfo`,
//! reports) and on error enums, not on what the caller hands in.

use rar_rs::*;

#[test]
fn input_options_use_functional_update() {
    let extract = ExtractOptions {
        threads: Some(2),
        ..ExtractOptions::default()
    };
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
    // The writer-side options are sealed the other way: private fields and
    // builder methods, so a new field cannot break a caller's literal either.
    let entry = EntryWriteOptions::new().compression_level(CompressionLevel::GOOD);

    assert_eq!(extract.threads, Some(2));
    assert_eq!(filter.delta, FilterMode::Disabled);
    assert!(motw.all_fields);
    assert_eq!(encode.method, 3);
    assert_eq!(entry.level(), CompressionLevel::GOOD);
    assert_eq!(u8::from(CompressionLevel::GOOD), 4);
    assert_eq!(
        usize::from(ThreadCount::try_from(4).unwrap()),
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
    assert_eq!(solid(SolidMode::Disabled), 0);
    assert_eq!(scan(ScanStrategy::Full), 0);
}
