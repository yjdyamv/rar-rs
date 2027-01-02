//! Parallel execution pools for the `parallel` feature.
//!
//! Mirrors the reference layout's `parallel` module: thread-pool plumbing
//! lives here so the format modules stay focused on the format. A small
//! dedicated compression pool keeps many-small-member batches fast; the
//! extraction pool sizes itself with [`set_extraction_threads`].
/// Compression thread count set with [`set_compression_threads`]
/// (like `rar -mt`); 0 = automatic sizing.
static COMPRESSION_THREADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Extraction thread count set with [`set_extraction_threads`];
/// 0 = automatic sizing.
static EXTRACTION_THREADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Set the compression thread count used by the `parallel` feature
/// (like `rar -mt<N>`). `0` restores automatic sizing.
///
/// Without the `parallel` feature this stores the value but no encoder reads
/// it, so the call is a no-op.
pub fn set_compression_threads(threads: usize) {
    COMPRESSION_THREADS.store(threads, std::sync::atomic::Ordering::Relaxed);
}

/// Set the extraction thread count used by the `parallel` feature when a run
/// does not ask for its own (`ExtractOptions::threads` takes precedence).
/// `0` restores automatic sizing.
///
/// Without the `parallel` feature this stores the value but no extractor reads
/// it, so the call is a no-op.
pub fn set_extraction_threads(threads: usize) {
    EXTRACTION_THREADS.store(threads, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "parallel")]
pub(crate) fn configured_threads() -> Option<usize> {
    let n = COMPRESSION_THREADS.load(std::sync::atomic::Ordering::Relaxed);
    (n > 0).then_some(n)
}

#[cfg(feature = "parallel")]
pub(crate) fn configured_extraction_threads() -> Option<usize> {
    let n = EXTRACTION_THREADS.load(std::sync::atomic::Ordering::Relaxed);
    (n > 0).then_some(n)
}

/// Dedicated Rayon pools for batch compression, one per thread count.
///
/// Pools are cached by worker count so concurrent archives with different
/// `-mt` settings each run on their own pool (a single resizable pool would
/// make them stomp each other: one archive's `set_compression_threads`
/// would resize the pool out from under another in flight). The global
/// default setting selects the pool for archives without an override.
///
/// Compression uses *all* host cores by default: the dedicated pool is sized
/// from the host's available parallelism so
/// medium/large members get the full parallel win. Low-core machines
/// naturally get fewer workers. The host may cap the count explicitly with
/// `SA_RAR5_WASM_WORKERS` (wasm) / `set_compression_threads` (native) if a
/// smaller pool is desired; an archive may also pass a per-archive `threads`
/// override.
#[cfg(feature = "parallel")]
pub(crate) fn pool_threads(default: usize) -> usize {
    #[cfg(not(target_family = "wasm"))]
    {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(default)
    }
    // WASM cannot query the host CPU count (WASI reports 1 core), so follow
    // the emnapi worker-pool sizing and let the host override explicitly.
    // Precedence: SA_RAR5_WASM_WORKERS > NAPI_RS_ASYNC_WORK_POOL_SIZE >
    // UV_THREADPOOL_SIZE > `default`. The wasm loader sets SA_RAR5_WASM_WORKERS
    // from Node's os.availableParallelism() so the encoder uses every core.
    #[cfg(target_family = "wasm")]
    {
        let from_env = |key: &str| {
            crate::tuning::var(key)
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
        };
        from_env("SA_RAR5_WASM_WORKERS")
            .or_else(|| from_env("NAPI_RS_ASYNC_WORK_POOL_SIZE"))
            .or_else(|| from_env("UV_THREADPOOL_SIZE"))
            .unwrap_or(default)
            .max(1)
    }
}

#[cfg(feature = "parallel")]
fn resolve_compression_threads(
    archive_threads: Option<usize>,
    global_threads: Option<usize>,
    automatic_threads: usize,
) -> usize {
    match archive_threads {
        Some(0) => automatic_threads,
        Some(threads) => threads,
        None => global_threads.unwrap_or(automatic_threads),
    }
}

/// Effective worker count for an archive-local override. In particular,
/// `Some(0)` selects automatic sizing without consulting the global override.
#[cfg(feature = "parallel")]
pub(crate) fn compression_threads_for(archive_threads: Option<usize>) -> usize {
    resolve_compression_threads(archive_threads, configured_threads(), pool_threads(4))
}

/// Default compression worker count: the `-mt` override when set,
/// otherwise automatic sizing to *all* host cores (maximum parallelism).
#[cfg(feature = "parallel")]
pub(crate) fn default_compression_threads() -> usize {
    compression_threads_for(None)
}

#[cfg(feature = "parallel")]
fn host_thread_cap() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1)
}

/// Clamp a requested worker count to what this host can actually run.
///
/// Pool maps are keyed by the *clamped* value, so an archive-local `threads`
/// override cannot grow the cache with arbitrarily many near-identical pools.
#[cfg(feature = "parallel")]
fn capped_threads(threads: usize) -> usize {
    threads.clamp(1, host_thread_cap())
}

/// Pool with exactly `threads` workers, cached per thread count (see the
/// module docs on why the pools are keyed by size).
#[cfg(feature = "parallel")]
pub(crate) fn compression_pool_for(threads: usize) -> std::sync::Arc<rayon::ThreadPool> {
    let threads = capped_threads(threads);
    use std::sync::{Mutex, OnceLock};
    static POOLS: OnceLock<
        Mutex<std::collections::HashMap<usize, std::sync::Arc<rayon::ThreadPool>>>,
    > = OnceLock::new();
    let pools = POOLS.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let mut map = pools.lock().expect("compression pools lock");
    map.entry(threads)
        .or_insert_with(|| std::sync::Arc::new(build_compression_pool(threads)))
        .clone()
}

/// The pool for the process-global default thread count (what
/// [`set_compression_threads`] selects for archives without an override).
#[cfg(feature = "parallel")]
pub(crate) fn compression_pool() -> std::sync::Arc<rayon::ThreadPool> {
    compression_pool_for(default_compression_threads())
}

/// The pool for one archive's encode step: `threads` is that archive's
/// effective worker count (`-mt` / `WriterOptions::thread_count`), and `0` means
/// "no archive-local override", so the process-global default applies.
///
/// Every member-level MT path resolves its pool through this instead of
/// [`compression_pool`], so an archive's thread count bounds *all* of its
/// workers — the batch wave and the slices a member fans out into — and both
/// run on the same pool, which keeps a nested `install` from blocking a wave
/// worker on a second, larger pool.
#[cfg(feature = "parallel")]
pub(crate) fn compression_pool_scoped(threads: usize) -> std::sync::Arc<rayon::ThreadPool> {
    if threads == 0 {
        compression_pool()
    } else {
        compression_pool_for(threads)
    }
}

/// The worker count [`compression_pool_scoped`] resolves `threads` to.
#[cfg(feature = "parallel")]
pub(crate) fn compression_threads_scoped(threads: usize) -> usize {
    if threads == 0 {
        default_compression_threads()
    } else {
        capped_threads(threads)
    }
}

#[cfg(feature = "parallel")]
fn build_compression_pool(threads: usize) -> rayon::ThreadPool {
    build_pool(threads, "rar5-compress")
}

/// Effective worker count for an extraction-local override, mirroring
/// [`compression_threads_for`]: `Some(0)` selects automatic sizing without
/// consulting the global override, `Some(n)` uses `n`, and `None` falls back to
/// [`set_extraction_threads`] and then to automatic sizing.
#[cfg(feature = "parallel")]
fn resolve_extraction_threads(
    run_threads: Option<usize>,
    global_threads: Option<usize>,
    automatic_threads: usize,
) -> usize {
    match run_threads {
        Some(0) => automatic_threads,
        Some(threads) => threads,
        None => global_threads.unwrap_or(automatic_threads),
    }
}

#[cfg(feature = "parallel")]
fn extraction_threads_for(run_threads: Option<usize>) -> usize {
    resolve_extraction_threads(
        run_threads,
        configured_extraction_threads(),
        pool_threads(4),
    )
}

/// Pool for one extraction, sized by its own
/// [`ExtractOptions::threads`](crate::options::ExtractOptions::threads) when
/// given, otherwise by [`set_extraction_threads`] and then by the host's core
/// count. Cached per worker count (like the compression pools), so two
/// extractions asking for different counts do not rebuild each other's pool.
#[cfg(feature = "parallel")]
pub(crate) fn extraction_pool(run_threads: Option<usize>) -> std::sync::Arc<rayon::ThreadPool> {
    let threads = capped_threads(extraction_threads_for(run_threads));
    use std::sync::{Mutex, OnceLock};
    static POOLS: OnceLock<
        Mutex<std::collections::HashMap<usize, std::sync::Arc<rayon::ThreadPool>>>,
    > = OnceLock::new();
    let pools = POOLS.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let mut map = pools.lock().expect("extraction pools lock");
    map.entry(threads)
        .or_insert_with(|| std::sync::Arc::new(build_pool(threads, "rar5-extract")))
        .clone()
}

#[cfg(feature = "parallel")]
fn build_pool(threads: usize, prefix: &'static str) -> rayon::ThreadPool {
    // A caller-supplied count can be absurd (e.g. `-mt18446744073709551615`).
    // Cap it to the workers this host can actually run — more than the core
    // count cannot help CPU-bound work and can exhaust the OS thread limit —
    // then fall back to a single thread if the OS still refuses, so no count
    // can panic the process.
    let threads = capped_threads(threads);
    let make = |n: usize| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .thread_name(move |i| format!("{prefix}-{i}"))
            .build()
    };
    make(threads)
        .or_else(|_| make(1))
        .expect("a single-thread rayon pool always builds")
}

// Set while a Rayon worker is preparing batch members. BLAKE2sp consults it
// (`format/rar5/blake2sp.rs`) to keep the leaf hashes of a small member on
// the worker that is already preparing it: the wave parallelizes across
// members, and a nested `install` would only queue leaves behind each other.
// Codec paths that fan out on their own pool do not consult it — they resolve
// their pool through `compression_pool_scoped`, which is the archive's pool.
#[cfg(feature = "parallel")]
thread_local! {
    static IN_BATCH_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "parallel")]
pub(crate) fn in_batch_worker() -> bool {
    IN_BATCH_WORKER.with(|flag| flag.get())
}

#[cfg(feature = "parallel")]
pub(crate) struct BatchWorkerGuard;

#[cfg(feature = "parallel")]
impl BatchWorkerGuard {
    pub(crate) fn new() -> Self {
        IN_BATCH_WORKER.with(|flag| flag.set(true));
        BatchWorkerGuard
    }
}

#[cfg(feature = "parallel")]
impl Drop for BatchWorkerGuard {
    fn drop(&mut self) {
        IN_BATCH_WORKER.with(|flag| flag.set(false));
    }
}

#[cfg(all(test, feature = "parallel", not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn archive_auto_threads_ignore_global_override() {
        assert_eq!(resolve_compression_threads(Some(0), Some(2), 7), 7);
        assert_eq!(resolve_compression_threads(None, Some(2), 7), 2);
        assert_eq!(resolve_compression_threads(Some(3), Some(2), 7), 3);
    }

    /// Extraction mirrors the compression rule: the run's own count wins,
    /// `Some(0)` means automatic sizing even with a global override set, and
    /// only `None` consults the global.
    #[test]
    fn extraction_run_threads_win_over_the_global_override() {
        assert_eq!(resolve_extraction_threads(Some(0), Some(2), 7), 7);
        assert_eq!(resolve_extraction_threads(None, Some(2), 7), 2);
        assert_eq!(resolve_extraction_threads(Some(3), Some(2), 7), 3);
        assert_eq!(resolve_extraction_threads(None, None, 7), 7);
    }

    /// The default pool must size itself to every available host core (like
    /// `rar -mt0`), never the old hard-capped 4.
    ///
    /// A single-core host is skipped rather than failed: there
    /// `default_compression_threads()` is 1 whether or not the cap is gone,
    /// so the assertion cannot tell the two apart — and package/repro builds
    /// routinely run on one CPU (`nr_cpus=1`).
    #[test]
    fn default_compression_uses_all_host_cores() {
        // No per-process override set.
        let want = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        if want < 2 {
            eprintln!("SKIP: single-core host cannot distinguish all-cores from the old cap");
            return;
        }
        assert_eq!(
            default_compression_threads(),
            want,
            "compression did not default to all host cores"
        );
        // Extraction default must also be all cores on native.
        assert_eq!(
            configured_extraction_threads(),
            None,
            "unexpected global extraction override in test"
        );
    }

    /// An absurd thread count (e.g. from a hostile `-mt`) must never panic: the
    /// pool clamps to the host core count and otherwise falls back to one
    /// worker.
    #[test]
    fn absurd_thread_counts_do_not_panic() {
        let pool = build_pool(usize::MAX, "test");
        assert!(pool.current_num_threads() >= 1);
        let pool = build_compression_pool(usize::MAX);
        assert!(pool.current_num_threads() >= 1);
    }

    /// Two absurd-but-distinct requests must share one cached pool: the map
    /// key is the clamped count, not the raw request.
    #[test]
    fn pools_are_keyed_by_the_clamped_thread_count() {
        let a = compression_pool_for(usize::MAX);
        let b = compression_pool_for(usize::MAX - 1);
        assert!(std::sync::Arc::ptr_eq(&a, &b));
    }

    /// `threads == 0` means "no archive-local override", so a scoped lookup
    /// must resolve to the process-global pool/count; a positive count must
    /// resolve to exactly the pool `compression_pool_for` builds for it. Every
    /// codec MT path relies on this to stay inside one archive's worker
    /// budget instead of fanning out on the global pool.
    #[test]
    fn scoped_lookup_uses_the_archive_count_or_the_default() {
        let scoped = compression_pool_scoped(0);
        assert!(std::sync::Arc::ptr_eq(&scoped, &compression_pool()));
        assert_eq!(compression_threads_scoped(0), default_compression_threads());

        let scoped = compression_pool_scoped(2);
        assert!(std::sync::Arc::ptr_eq(&scoped, &compression_pool_for(2)));
        assert_eq!(compression_threads_scoped(2), capped_threads(2));
    }
}

/// Parallel batch compression: members up to this size are compressed whole
/// in Rayon waves; larger non-solid files use parallel chunks instead.
///
/// This is the same size `add_file_rar5` starts streaming at
/// (`crate::engine::STREAM_COMPRESS_THRESHOLD`): one member either fits in
/// memory whole or is worked on in pieces, and both decisions must turn over
/// together. That constant owns the number — this file is a root vocabulary
/// module and may not name `engine` — so the value is repeated here and a test
/// below holds the two equal.
#[cfg(feature = "parallel")]
pub(crate) const PARALLEL_COMPRESS_MAX_MEMBER: u64 = 64 * 1024 * 1024;

#[cfg(all(test, feature = "parallel"))]
mod compress_threshold {
    #[test]
    fn parallel_batch_limit_is_the_streaming_threshold() {
        assert_eq!(
            super::PARALLEL_COMPRESS_MAX_MEMBER,
            crate::engine::STREAM_COMPRESS_THRESHOLD,
            "a member must switch from a whole-member wave to parallel chunks \
             at the same size the writer starts streaming at"
        );
    }
}

/// Wave admission budget. RAR5 charges input plus the largest retained
/// payload (including encryption padding); RAR4 charges input only. This
/// is not an RSS limit: dictionaries and encoder scratch are separate.
#[cfg(feature = "parallel")]
pub(crate) const PARALLEL_COMPRESS_WAVE_BUDGET: u64 = 256 * 1024 * 1024;

/// Effective worker count for one archive: per-archive override, else global.
pub(crate) fn effective_threads(override_threads: Option<usize>) -> usize {
    #[cfg(feature = "parallel")]
    {
        compression_threads_for(override_threads)
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = override_threads;
        1
    }
}
