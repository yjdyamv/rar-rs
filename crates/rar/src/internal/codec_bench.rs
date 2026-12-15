//! Benchmark/analysis-only codec seams.

/// The `analyze_stream` example walks one member's block tables.
pub use crate::codec::modern::lzss_huff::decode::{
    BlockStat, StreamAnalysis, TraceSymbol, analyze_stream,
};
/// The five benchmark examples continue a parallel encode across calls.
#[cfg(feature = "parallel")]
pub use crate::codec::modern::lzss_huff::encode::EncoderState;
/// The no-options packer the codec's own tests and timing examples use.
pub use crate::codec::modern::lzss_huff::encode::encode_raw;
/// The entry points the timing examples drive directly, and the filter-probe
/// vocabulary their signatures name.
pub use crate::codec::modern::lzss_huff::encode::{
    FilterSpec, encode_chunked_mt, encode_with_auto_delta_filter, encode_with_auto_x86_filter,
    encode_with_filters_continue, encode_with_filters_mt,
};
