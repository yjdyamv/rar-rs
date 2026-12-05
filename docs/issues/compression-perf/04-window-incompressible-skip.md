# 04 — window-level incompressible skip for MT encode

Type: task Status: closed (2026-12-05) — the skip shipped behind `RAR_RS_SKIP_PCT`
(default 99) with a member-level repeat guard; see "Shipped" below.

## Question

On fully incompressible members the MT encode still costs ~486 ms (mt8, 64 MiB)
— collect (tree/LR descents) + Huffman encoding of literal-only blocks that the
member-level STORE fallback throws away anyway. Can the window path detect an
incompressible window cheaply and skip the parse?

## Analysis

- The member-level fallback (`packed_size >= file_size` → STORE) makes all this
  output disposable for fully-incompressible members.
- A window-level probe (sampled 4-byte-window distinctness, like
  `mt_tail_is_incompressible`) can gate the skip. A skipped window emits
  literal-only blocks (~1.05-1.1× input) — the same ballpark the parse produces
  on random data, so the member decision is preserved.
- **The ratio risk:** a window ≥99.5% random with a small compressible patch
  parses ~0.3-0.7% smaller than literal-only. A member hovering within that band
  of the 100% boundary could flip compressed → STORE. Any member that ends up
  compressed has ≤ ~93% random content per window (else output ≥ ~1.05× ≥ 1.0),
  so a ≥99.5% threshold never fires on windows of a compressed member — the flip
  is bounded to members sitting within ~0.5% of the boundary with a
  ≥99.5%-random tail. Rare, but violates strict "ratio not worse".

## Options

- Ship it with a strict threshold (≥99.5% distinct) and document the bounded
  flip risk; validate on ratiocheck + a boundary-case corpus.
- Reject: keep the honest parse; the current 486 ms is mostly unavoidable
  per-block work.
- Middle ground: skip only collect, keep encode, when the head block of a window
  is matchless AND the probe passes (still heuristic).

## Shipped (2026-12-05)

Implemented in the chunked encoder (`crates/rar/src/codec/modern/lzss_huff/encoder/`):

- `chunked.rs`: `chunk_is_incompressible()` calls `distinct_window_percent` on the
  chunk; `skip_percent()` reads `RAR_RS_SKIP_PCT` (default **99**, `0` disables,
  clamped to 100). Sequential chunks and MT slices both consult it.
- `emit.rs`: `encode_literal_blocks(data, lead, is_last, variant)` writes the
  chunk as literal-only blocks *in place* of the parse. It carries the chunk's
  filter records in the leading block (the streaming writer's records would
  otherwise be lost), which was the bug that made the first attempt a no-op:
  every 4 MiB chunk owns 16 records at `MAX_FILTER_BLOCK_LENGTH`.
- `mod.rs`: `EncoderState::absorb_skipped()` makes the skipped bytes enter the
  long-range table (a table that is otherwise built lazily inside the parse),
  keeps the near-window tail, and drops the near-finder frame (it cannot be
  rebased across a chunk it never saw).
- **Ratio guard, two halves.** `member_has_repeats(data)` rejects the whole
  member when coarse 64-byte samples repeat (a copy of earlier random bytes
  measures ≥99% distinct on its own, and the long-range table only covers the
  current window — this is what kept the 16 MiB-copy case compressible), and
  `EncoderState::chunk_repeats_history()` probes 32 sampled positions of the
  chunk in the long-range table for the remaining cases (solid chains, where the
  state does carry history). Skipping requires a long-range table to exist
  (`has_long_range()`); without one the chunk cannot be checked and is parsed.

Measured (this host, 3 rounds, min; identical bytes unless noted):

| case | before | after |
| --- | --- | --- |
| 64 MiB random, `-s -m3 -mt1` | 3131 ms | 1032 ms |
| 64 MiB random, `-s -m3 -mt8` | 6022 ms | 585 ms |
| 64 MiB random, `-s -m5 -mt8` | 6523 ms | 1274 ms |
| 32 MiB random, `-s -m3 -mt8` | 4584 ms | 653 ms |
| 39 MiB (5.7 MB source + 33 MB random), `-s -m3 -mt8` | 2772 ms / 34,810,069 B | 517 ms / 34,772,344 B |
| `ntoskrnl.exe`, `-s -m3 -mt8` | 429 ms | 408 ms, byte-identical |

`ntoskrnl.exe`, `ntdll.dll`, `docs.md`, `src.rs` encode byte-identically with the
screen on and off (random data is the only input the screen changes, and then
slightly smaller). The official comparison for the same input: `Rar.exe 7.23
-s -m3 -mt8` = 1737 ms / 67,235,412 B (it keeps a grown compressed stream; we
store, which is the documented deviation).

## Decisions so far

Shipped with the strict default (99) plus the repeat guard, which removes the
flip the "Options" section worried about: a member whose windows are copies of
each other is never screened. The remaining flip is bounded to members above
99% distinct *without* repeats, where literal-only blocks measured slightly
*smaller* than the parse (32 MiB random: 33,554,750 vs 33,559,523), so the
direction is compressed → smaller, not compressed → STORE.
