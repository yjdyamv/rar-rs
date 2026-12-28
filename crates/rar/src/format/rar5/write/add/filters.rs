//! Automatic and solid filter selection for RAR5 members.

use crate::codec::lzss_huff;
use crate::engine::WriteEngine;
use crate::error::RarResult;
use crate::format::rar5::write::filter_policy;
use crate::format::rar5::write::layout::{SOLID_DICT_FLOOR, dict_params_for};

/// Clamp a member's dictionary to the current RAR5 solid chain's window.
///
/// The reader builds one shared `DecoderState` from the chain head's
/// declared dictionary, so the window never grows across a solid run
/// (WinRAR's archiver guarantees the same). A later member whose own
/// size selects a larger dictionary would let the encoder emit
/// distances that window cannot resolve, so it inherits the chain-start
/// parameters instead. A chain head (or a non-solid member) records its
/// own selection as the window for the run.
///
/// The head itself is sized from the **largest member of the set**, not from
/// the first member written: WinRAR caps a solid dictionary at twice the
/// biggest member (`add_batch` records it as `CompressionSettings::dict_basis`),
/// and the run's one window comes from this head, so a head-sized window would
/// starve every larger member that follows. Without a basis (the single-member
/// streaming API) the member's own selection stands.
pub(super) fn solid_dict_params(
    cx: &mut dyn WriteEngine,
    dsl: u8,
    dict_bytes: Option<u64>,
) -> (u8, Option<u64>) {
    const SOLID_FLOOR_LOG: u8 = 3; // 128 KiB << 3 = 1 MiB
    if !cx.write_ctx().solid.mode {
        return (dsl, dict_bytes);
    }
    if cx.write_ctx().solid.encoder_state.is_none() {
        let basis = cx.write_ctx().compression.dict_basis;
        let (dsl, dict_bytes) = match basis {
            // WinRAR floors a solid run's dictionary *cap* at 1 MiB — a 40 KiB
            // run still declares 1 MiB (measured on 6.23: 40K and 600K -> 1M,
            // 1.5M -> 2M, 5M -> 8M) — but still honours an explicit `-md`
            // below the floor: the head is `min(requested, max(1 MiB, cap))`.
            // `dict_params_for` applies `SOLID_DICT_FLOOR` to the cap.
            Some(basis) => dict_params_for(
                usize::try_from(basis).unwrap_or(usize::MAX),
                cx.write_ctx().compression.dict_size_log,
                cx.write_ctx().compression.dict_size_bytes,
                0,
                cx.write_ctx().compression.force_v70,
                SOLID_DICT_FLOOR,
            ),
            // No basis (the single-member streaming API): keep the member's own
            // selection, floored at the same solid minimum.
            None => (
                dsl.max(SOLID_FLOOR_LOG),
                dict_bytes.map(|bytes| bytes.max(SOLID_DICT_FLOOR)),
            ),
        };
        cx.write_ctx_mut().solid.chain_dict = Some((dsl, dict_bytes));
        return (dsl, dict_bytes);
    }
    let Some(head) = cx.write_ctx().solid.chain_dict else {
        // Chain state seeded by a path that did not record a head (surgical
        // rewrite): keep the member's own selection, but a solid chain still
        // declares at least 1 MiB (see the floor above).
        return (
            dsl.max(SOLID_FLOOR_LOG),
            dict_bytes.map(|bytes| bytes.max(SOLID_DICT_FLOOR)),
        );
    };
    // Every member of the run uses the head's parameters, matching WinRAR
    // (which declares one dictionary for the whole set): the reader builds the
    // run's single window from the head, so a member that declared its own
    // larger dictionary could emit distances that window cannot resolve, and a
    // member that declared a smaller one would cap its own encoder window below
    // the shared one — silently losing the cross-member reach the chain exists
    // for (the head is already the largest member's selection, so it is never
    // too small).
    head
}

/// Try the compression filters under the `-mc` policy, returning the
/// packed bytes of the chosen filter — or `None` when plain LZSS should
/// handle the member.
pub(super) fn try_auto_filters(
    cx: &dyn WriteEngine,
    data: &[u8],
    method: u8,
    dsl: u8,
    dict_bytes: Option<u64>,
) -> RarResult<Option<Vec<u8>>> {
    let variant = crate::version::ArchiveVersion::v50_or_v70(dict_bytes.is_some());
    let threads = cx.effective_threads();
    let cancel_token = cx.cancel_token();
    let cancel = cancel_token
        .as_ref()
        .map(crate::hooks::CancelToken::as_atomic);
    filter_policy::encode_with_filter_policy(
        data,
        method,
        dsl,
        variant,
        cx.write_ctx().compression.filters,
        threads,
        cancel,
    )
}

/// Solid counterpart of [`try_auto_filters`].
///
/// The chosen records transform the member in place; the transformed bytes
/// continue the shared LZ window, which the decoder mirrors (its pending
/// filters add the member start to the recorded positions).
///
/// The default automatic policy uses the same per-64 KiB-block picker as the
/// non-solid path ([`crate::codec::lzss_huff::best_combined_specs`]): delta, x86 or plain per block. A
/// filtered member advances the shared chain state (its transformed bytes are
/// part of the run's window), which is what makes sub-region records legal
/// here at all — the reader resolves each record against the position it has
/// produced, so the records must be emitted where their region starts. The
/// dangerous case is a candidate that *loses*: the chain head cannot roll a
/// member back out, so a losing encode leaves the state advanced while the
/// caller's unfiltered pass runs from it, and the packer then emits distances
/// into a member the decoder never saw. That produced archives the reader
/// rejects with "match distance 262144 exceeds the 65536-byte window" (a
/// near-random member whose first 64 KiB block spuriously wins a delta trial).
/// The losing case resets the chain state in place instead. Forced/disabled
/// `-mc` modes, and the `-m1`/`-m2` rungs (where the scan's cost is not worth
/// it), keep the whole-member picker.
pub(super) fn try_solid_filters(
    cx: &mut dyn WriteEngine,
    data: &[u8],
    method: u8,
    dsl: u8,
    dict_bytes: Option<u64>,
    threads: usize,
) -> RarResult<Option<Vec<u8>>> {
    use crate::options::FilterMode;
    let variant = crate::version::ArchiveVersion::v50_or_v70(dict_bytes.is_some());
    let filters = cx.write_ctx().compression.filters;
    let scan = crate::tuning::var("RAR_RS_FILTER_SCAN")
        .map(|value| value != "0")
        .unwrap_or(method >= 3);
    let auto = filters.delta == FilterMode::Auto && filters.x86 == FilterMode::Auto;
    // Prefer the per-block picker, then the whole-member probe when it declines
    // every block: coverage heuristics miss some x86 runs the trial-based probe
    // still takes (a member of `E8 rel32` call sites is declined per block but
    // filtered whole-member). Both decisions are state-independent, so a
    // fallback re-decides without disturbing the chain.
    let per_block = (auto && scan).then(|| {
        lzss_huff::best_combined_specs(
            data,
            method,
            dsl,
            variant,
            None,
            lzss_huff::FILTER_E8E9,
            1,
            threads,
        )
    });
    let specs = match per_block {
        Some(specs) if !specs.is_empty() => specs,
        _ => match lzss_huff::solid_filter_specs(data, method, dsl, variant, &filters)? {
            Some(specs) if !specs.is_empty() => specs,
            _ => return Ok(None),
        },
    };
    let cancel_token = cx.cancel_token();
    let cancel = cancel_token
        .as_ref()
        .map(crate::hooks::CancelToken::as_atomic);
    let packed = {
        let state = cx
            .write_ctx_mut()
            .solid
            .encoder_state
            .as_mut()
            .expect("encoder state seeded");
        lzss_huff::encode_with_filters_continue(
            data, method, dsl, &specs, variant, threads, state, cancel,
        )?
    };
    if packed.len() as u64 >= data.len() as u64 {
        // The filtered candidate lost against STORE. Reset the shared chain
        // state in place (the head dictionary stays, so the run's declarations
        // still match the reader's one window) so the caller's unfiltered pass
        // starts from a clean window rather than history the decoder never saw.
        cx.write_ctx_mut()
            .solid
            .encoder_state
            .as_mut()
            .expect("encoder state seeded")
            .reset();
        return Ok(None);
    }
    Ok(Some(packed))
}
