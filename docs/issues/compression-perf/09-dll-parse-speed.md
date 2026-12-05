# 09 — DLL single-thread parse speed (m3): measurements & levers

Type: task Status: closed 2026-12-05 — every lever on this issue is measured.
Candidate-source levers (near finder, chains, short tables) are implemented
behind env knobs and measured closed; the step budget has a measured frontier
(`RAR_RS_CUT`); the last lever, a per-step descent scheduler, was measured via
its ceiling — interleaving independent descents — and buys nothing. The sections
below record where the frontier stands and why each door closed.

## Where the time goes (13 MB ntoskrnl, m3 seq, this machine)

Phase timers on the encode path (temporary instrumentation):

- plain path: collect 5.3 s (67%), dp 2.4 s (p1 1.1 + p2 1.3), encode 0.09 s
- x86-filtered path (the user-facing one): collect ~5.3 s, dp ~3.2 s (the
  transform makes the data more repetitive -> longer tree chains)

WinRAR 7.23 does the whole 13 MB in 1.8 s (mt1) / 0.42 s (mt8).

## Root cause of the collect cost

The BT4 descent runs ~5.5 steps per query (12 M queries), each step = one
dependent random read into the multi-MiB son array (~85-100 ns, DRAM): the
descent is latency-bound, not compute-bound. Depth histogram: spike at depth 0
(10%, empty hash buckets), tail to 32; the floor guard bounds the depth
(newer-child links), so the chain budget (96 at m3) is never the limit — budget
8 == budget 96 output-wise.

## Measured levers (all ratio-checked)

| change                               | dll speed         | dll ratio                    | verdict                                |
| ------------------------------------ | ----------------- | ---------------------------- | -------------------------------------- |
| u64 word compare in descent          | -10% (8799→7904)  | identical                    | LANDED (dd2d01c)                       |
| tree window cap 4 MiB                | -27% collect      | +0.9%                        | rejected (ratio)                       |
| tree window cap 2 MiB                | -37% total (1.6x) | +1.9% (plain) / +2.2% (x86f) | rejected (ratio)                       |
| DP pass 2 at m3 dropped              | -1.3 s            | +0.47% dll, +1.7% text64     | rejected (ratio)                       |
| prefetch son/input (T0)              | regression ~+15%  | identical                    | rejected (cache pollution)             |
| mid-range via LR (cap + LR min_dist) | not built         | —                            | LR full-cadence probes would cost ~4 s |

## Closed: cache-resident near finder (two-tier)

The idea (a small L3-resident chain consulted first, the big tree as the far
fallback) was implemented in two shapes and measured on 2026-12-05; the
results are in `docs/adr/0011-official-shaped-matcher.md` ("试过：四字节表当主
候选") and `docs/PITFALLS.md` ("四字节表当主候选只买到比例"):

- `RAR_RS_HASH4=1` (`ShortFinder::head4`, 4 Mi slots, 16 MiB, first use) gives
  one O(1) candidate per position and descends only when the candidate is
  shorter than `RAR_RS_HASH4_TAPER` (default 24). Every shape loses: table+tree
  is slower for the same ratio, table alone is fast but 4-5 pp worse.
- `RAR_RS_CHAIN=<depth>` (official-shaped 3/4/5-byte chains, `Chains::probe`)
  is not cheaper either: the chains need `link_through` on every position,
  covered ones included, and every candidate pays a full-length
  `match_length_at` where one tree step compares one byte and tightens the
  bound.

Single-candidate feeding cannot satisfy the priced DP: it needs several
distances and lengths at the same position. That is a parse-form question, not
a candidate-source one — see the ADR's "真实瓶颈" paragraph.

## Note

Ratio is the contract: every candidate speed change was byte-diffed on the
corpora; the tree-window caps and pass reductions all violated it and were
rejected. The DLL ratio itself now wins vs WinRAR (43.90% vs 44.81%
x86-filtered); the speed gap (3.6x mt1, ~7x mt8) is the open item.

## 2026-09-01 follow-up: the levers tried and rejected, and what's left

The session landed hash 20 bits (byte-identical, -4-15%) and adaptive MT slices
(dll mt8 -50%) and then tried several further collect speedups. All measured on
this machine, all rejected because the speed did not pay for the ratio cost (the
plan's ratio contract; the user accepts a modest ratio hit but these were
steep):

- BT4 nice_len early exit (stop descending at a match >= N): at 32 it almost
  never fires on the DLL (matches are 4-15 bytes) so no speed; at 8 the DLL was
  -23% at +4% ratio, text64 +3.5% — steep.
- Cache-resident chain near-finder (head + prev ring, the tree as far fallback):
  three configs (T=4 break-first, T=8 break-first, K=16 longest) were all
  net-negative. T=4 gave the DLL -46% but +8.8% ratio (the chain's first-match
  bias loses the longer matches the tree's descent finds) and broke the
  random-data fast path (rand64 15 s + compressed). T=8 held the DLL ratio
  (+0.37%) but gave no speed (the >=8 first-matches are rare) and the chain's
  per-position find overhead slowed rand64 to 10 s.
- Tree window caps (8 MiB, 4 MiB): the L3 is 16 MiB and the working set (13 MiB
  input + son + 4 MiB head + LR) overflows it, so a smaller son barely helps; 8
  MiB gave ~0 speed at +0.09% ratio, 4 MiB -27% collect at +0.9%.
- DP pass-2 dropped at m3 (1 pass): -15% speed but xml +4.8%, text64 +1.7%.

Verdict: the BT4 descent is genuinely DRAM-latency-bound (12 M queries x ~5.5
dependent reads into a 32 MiB son). WinRAR's per-byte parse is ~3x faster and is
likely hand-assembly-tuned; matching it in pure Rust needs software pipelining
(batch several positions' descents so one position's DRAM read overlaps
another's compute) — the designed but unbuilt next lever. Also on the list at
the time was a claimed ~1 s CLI overhead over the library core (batch-wave +
nested MT pool nesting); that was **disproven on 2026-09-07** and re-measured on
2026-09-11 — see the last section.

## 2026-09-08: son-pair prefetch extension — measured negative, keeps the BT4 ceiling (issue 11 already killed the interleaved batch on the insertion-order invariant; this was the last untried value-neutral lever)

Tried the one remaining byte-identical pipelining step: within `descent`, after
reading the current node's `(child_less, child_greater)` pair, prefetch BOTH
children's son pairs (`T1`/L2 hint, son-only — the rejected `T0` run prefetched
son+input together) so whichever the byte compare picks is already in L2 next
iteration. Value-neutral by construction (prefetch touches nothing),
byte-identity trivially preserved: 210 lib tests green, seq/mt1 ratio identical,
decode byte-identical.

A/B on tsc.exe 6 MiB x86 prefix (m3, dict 32 MiB), 20 interleaved samples each,
release: baseline median 3048 ms vs prefetch median 3078 ms (≈ +1% slower,
inside the ±10% machine noise but not a win on either median or min). On full
24.5 MiB tsc.exe it flip-flopped with the same signature. The untaken-branch
line pollutes L2 on dense binaries, and the dependent `input[current+len]`
compare reads (the other ~50% of step traffic) are not prefetchable ahead of the
branch. Consistent with the earlier `T0` son+input rejection — the MLP issued
ahead of the branch is 50% wasted, and every level of cache here is already
contended by the 13-24 MiB working set.

Closing: the pipelined-first-step value-carry (landed −3.6%) is the full extent
of byte-identical BT4 pipelining. The interleaved batch (issue 11) and both
prefetch variants are measured negative. Any further per-position step reduction
requires the tradeoffs settled in the issue 13 verdict (MT-only low-step search
became the MT default; `RAR_RS_FAR_BAND` is a dormant seq opt-in) — neither is
byte-identical, so both are explicit-tradeoff options.

## 2026-09-11: CLI orchestration overhead re-measured — not reproducible

The ~1 s CLI overhead claimed above does not reproduce. Release build, 16-core
host, three runs each (`clioverhead` = raw codec vs full typed writer; `rar` =
the whole process), m3, `-mt8` unless noted:

| workload                      | codec   | writer  | CLI     | CLI - writer |
| ----------------------------- | ------- | ------- | ------- | ------------ |
| 64 MiB text                   | ~200 ms | ~260 ms | ~328 ms | ~70 ms       |
| 5.7 MiB DLL (auto x86 filter) | ~320 ms | ~580 ms | ~655 ms | ~75 ms       |

Extra checks: 256 x 256 KiB text files (many batch waves) m3 mt8 ~620 ms vs mt1
~1900 ms (clean 3x scaling, identical packed size); re-adding the same set over
the existing archive ~630 ms (the editor/append path adds nothing measurable); a
256-file solid chain gives mt8 ~= mt1 (~4.15 s) — structural (issue 06), not
waste.

The CLI tracks the typed writer within ~15%, and the wave pool and the inner MT
pool are the same cached pool (`compression_pool_for(threads)` ==
`compression_pool()` once `-mt` sets the global), so there is no nested spawn.
An archive-local `WriterOptions::threads` override that differs from the global
would still pair `compression_pool_for(override)` with the default
`compression_pool()`; that is a library-only configuration (the CLI always sets
the global), so it is not part of this claim. The residue over the raw codec is
container/hash/pipeline cost every caller pays. No fix is warranted; the map
verdict (2026-09-07) stands.

## 2026-09-11: design — per-bucket software-pipelined collector

**Status: prototyped, not pursued — see the result and disposition at the end.
The implementation was reverted; only this record remains.**

### Why the obvious batching failed

Issue 11 rejected interleaved batch descents: a position's descent reads the
tree state that _every earlier position's insertion_ wrote, so processing
positions out of order changes which candidates they see. The prefetch variants
(T0 son+input, the son-pair T1 follow-up) were measured negative: the untaken
branch's line pollutes L2, and half the step traffic (`input[current+len]`)
cannot be fetched ahead of the compare that chooses it. The pipelined-first-step
value-carry (`seed_for` / `matches_seeded`) is the full extent of
_within-one-descent_ byte-identical pipelining.

### The lever that is left: overlap independent descents

Each BT4 bucket (positions sharing `hash4`) is its own binary tree. A descent
that starts from `head[h]` only ever visits positions whose hash is `h` (every
node is reachable only through the bucket it was inserted into), so the `son`
slots it reads and rewrites are disjoint from every other bucket's. The only
tree writes that can affect a descent from bucket `h` are insertions of
positions whose hash is `h`. Therefore:

- descents with **different hashes are fully independent** and may be
  interleaved with byte-identical results;
- descents with the **same hash must stay strictly ordered**.

That is the correctness argument the earlier batch attempts lacked. Keeping `W`
descents in flight gives the CPU's out-of-order window `W` independent
`son[pair]` loads to overlap, instead of one dependent chain of ~5.5 loads per
query (~85-100 ns each, the measured 46 ns/step DRAM latency).

Simple prefetch hints did not help because they do not create independent
_dependent_ chains; interleaving whole descents in one instruction stream does,
because each slot's next load is independent of the others'.

### Shape

`collect_block_matches` currently runs, per position: `seed_for(pos)` then
`matches_seeded(pos, ...)` then emits. Replace the serial loop with a small
window scheduler:

- one slot per in-flight position holding the resumable descent state
  (`current`, `(child_less, child_greater)`, `ptr0`/`ptr1`, `len0`/`len1`,
  `budget`, `out`, and `depends_on` = the previous in-flight position with the
  same hash);
- a slot may start once its `depends_on` has completed (same-bucket order);
  otherwise it starts immediately;
- each outer iteration advances every runnable slot by exactly one node, so the
  compiler emits the loads back to back and the OoO engine overlaps them;
  results are written back in position order.

The existing `seed_for` / `matches_seeded` first-step pipeline is the depth-1
special case and stays.

### Cost / risk

- **Complexity**: `TreeMatchFinder::descent` must be split into "load the next
  pair" and "consume the pair" without changing a single decision
  (floor/budget/far-band guards, the child choice, attachment-point rewiring).
- **Memory**: `W` slot states of a few tens of bytes — negligible; `out` vectors
  are per position either way.
- **Ratio**: byte-identical by construction (same tree, same per-bucket order).
  The `matchless_fast_path_is_byte_identical` unit test and the solid/MT byte
  comparisons are the gate.
- **Independence**: consecutive positions collide in a bucket with probability
  ~2^-20, so ~W independent descents are available except in pathological
  repetitive data (already covered by the fast paths).

### Validation plan

1. Prototype behind `RAR_RS_PIPE_DEPTH` (env, default 0 = current serial path),
   no default behavior change;
2. byte-identity: `cargo test --lib` plus decode-and-diff on the A/B corpora
   (tsc.exe prefix, ntoskrnl, text64, xml, random);
3. speed: `collectbench` / `perfbench` A/B, 20 interleaved samples, medians;
   success bar >= 15% collect on the dense DLL with identical bytes;
4. only then wire it into the default path and decide the MT interaction (MT
   slices reset the tree per slice, so the same collector applies inside a
   slice).

## 2026-09-11: prototype result — probes are byte-identical, the probe ring

## is a regression (the per-step scheduler is still unbuilt)

Implemented the first half of the design behind `RAR_RS_PIPE_DEPTH` (default `1`
= the serial path):

- `TreeMatchFinder::plan_for` is a read-only twin of `matches`: it computes the
  same matches and records the exact `son` writes without touching the tree;
- `apply_probe` replays that plan after re-checking the bucket head, so a
  same-hash insertion in between forces the serial fallback;
- the collector keeps up to `depth` probes in a ring and replays them in place
  of the serial descent.

**Correctness.** `planned_descent_matches_serial_byte_for_byte` compares the
whole `head` table and `son` array against the serial finder over 96 KiB of
random plus repeated data; `pipelined_collector_is_byte_identical_to_serial`
encodes four corpora at four level/dictionary/variant settings at depth 1 vs 6
and asserts identical packed bytes that decode back. All identical.

**Speed** (`collectbench`, ntoskrnl 12.5 MiB, m3, dict 32 MiB, 3 rounds,
medians):

| depth      | seq ms | ratio  |
| ---------- | ------ | ------ |
| 1 (serial) | 6405   | 46.65% |
| 2          | 7595   | 46.65% |
| 4          | 7676   | 46.65% |
| 8          | 7745   | 46.65% |

~+19% slower with identical bytes. Two causes, in order of size:

1. The ring probes whole descents **sequentially** (`plan_for` runs a complete
   descent per position), so there is no instruction-level interleaving and
   therefore no memory-level parallelism — the only thing the design was for. It
   pays the plan/replay bookkeeping and loses the depth-1 `seed_for` first-step
   pipeline (landed at -3.6%).
2. Per-position `Vec` allocation: the first version was +48%; reusing the
   plan/matches buffers behind a free list brought it to +19%.

**Conclusion.** The lever cannot be evaluated without the per-step scheduler
described above — a resumable `descent` state advanced one node per slot per
outer iteration, so `W` descents' loads are in flight together. Given every
prefetch A/B so far was negative and this probe-ring variant is itself a
regression, the expected value is uncertain and this is not on the critical
path.

**Disposition (2026-09-11).** The prototype code (`TreeMatchFinder::plan_for` /
`apply_probe`, the `RAR_RS_PIPE_DEPTH` probe ring in the collector, and the
`set_pipe_depth` test seam) was **reverted**; the tree carries none of it and
there is no environment knob. This section is the only record, so a future
attempt starts from the conclusion instead of re-deriving it. Re-adding the
lever means building the per-step scheduler first; the probe/replay primitives
are straightforward to re-create from this record and are not a reason to carry
a default-off regression path.

## 2026-11-22: skip the post-descent report verify when the frame never slid (−24% seq on ntoskrnl)

The collector re-measured every tree report with `match_length_at` before pushing
it. That guard exists only for a **frame slide** (`TreeMatchFinder::rebase`): a
link that survived a slide can name bytes that changed, so the report must be
checked against the input. A member that fits the dictionary never slides, and
there the descent's report is already exact — it compared the bytes — so the
re-measure returns the same length and only costs a second (often random) read
per match.

Added `TreeMatchFinder::frame_slid`, set by `rebase` when `sub != 0`, and gated
the verify on `links_are_exact()`: exact → push the descent's length as-is; slid
→ keep re-measuring. Byte-identical by construction (the verify only ever shrinks
a report, and an exact report cannot shrink); 602 lib tests (including the
split/multi-chunk stale-link guard) and unchanged packed ratios validate it.

`collectbench` ntoskrnl 13.3 MiB, m3, release:

|      | seq ms | seq MiB/s | seq ratio | mt8 ratio |
| ---- | ------ | --------- | --------- | --------- |
| before | 4604 | 2.9 | 44.59% | 48.07% |
| after  | 3502 | 3.8 | 44.59% | 48.07% |

`decode OK (byte-identical)`. Slowdown vs WinRAR mt1 drops from ~2.6x to ~1.9x
on this corpus; the DRAM-bound descent remains the ceiling for the rest
(per-step scheduler still unbuilt).

## 2026-12-05: step-cap frontier re-measured (`RAR_RS_CUT`), near finder closed

The candidate-source levers were re-measured on the shipped default (ntoskrnl
13.3 MiB, m3, dict 32 MiB, seq) and the near finder is confirmed closed:

| config                                | steps     | collect | seq    | ratio  |
| ------------------------------------- | --------- | ------- | ------ | ------ |
| default (tree only)                   | 72.82 M   | 3052 ms | 4461   | 44.56% |
| `RAR_RS_HASH4=1` (taper 24)           | —         | —       | 4416   | 44.50% |
| `RAR_RS_HASH4=1 RAR_RS_HASH4_TAPER=0` | —         | 771 ms  | 1856   | 49.28% |
| `RAR_RS_CHAIN=45`                     | —         | —       | 4189   | 45.63% |

The table-only row is the fastest configuration measured on this corpus and it
costs 4.7 pp; adding the tree back costs the time it saved. Nothing in between
beats simply spending fewer tree steps, so the frontier question is now only
"how many steps per byte".

New measurement knob `RAR_RS_CUT=<steps>` clamps one descent's budget below the
level's own (`stall_cut(...).min(cut)` in
`crates/rar/src/codec/modern/lzss_huff/encoder/parse/collect.rs`; absent or 0 =
no cap, the shipped path). Unlike the stall tier it does not wait for a miss
run; the cap applies at every position, including the ones that find matches.

| config                    | steps    | vs default | collect | seq    | ratio  |
| ------------------------- | -------- | ---------- | ------- | ------ | ------ |
| `RAR_RS_STALL=4`          | 71.20 M  | −2.2%      | 2953 ms | 4338   | 44.63% |
| `RAR_RS_CUT=16`           | 64.32 M  | −11.7%     | 2760 ms | 4145   | 44.76% |
| `RAR_RS_CUT=8`            | 46.04 M  | −36.8%     | 2169 ms | 3496   | 45.40% |
| `RAR_RS_CUT=4`            | 29.31 M  | −59.7%     | 1551 ms | 2791   | 46.27% |
| `RAR_RS_COMMIT=16`        | 46.75 M  | −35.8%     | 2990 ms | 4255   | 45.09% |
| `RAR_RS_COMMIT=24`        | 56.91 M  | −21.8%     | 3426 ms | 4748   | 44.80% |
| `RAR_RS_COMMIT=32`        | 64.83 M  | −11.0%     | 3319 ms | 4717   | 44.66% |

Read: the price of steps is ~0.2 pp per 12% of steps in the gentle range
(`CUT=16`), and ~0.8 pp per third of the steps in the aggressive one (`CUT=8`).
`COMMIT` reaches the same step count as `CUT=8` at the same ratio cost but a
*worse* collect time (2990 vs 2169 ms): skipping whole positions concentrates
the remaining searches on the expensive ones, while capping every descent
spreads the loss. `COMMIT=24`/`32` keep a slightly better ratio than `CUT=16`
but at 3.3–3.4 s of collect for two thirds of the steps — the same point on the
frontier costs more wall time.

Also worth stating for anyone re-measuring: wall time on this host drifted by
±30% between identical runs of the same binary (base 3857–5600 ms over four
interleaved rounds), so single-sample timings here are noise. Step counts are
deterministic and track the collect phase linearly (~42 ns/step on this
machine); ratios are deterministic too. A/B claims need the step counter
(`RAR_RS_PROFILE=1`) plus interleaved rounds, not two timings.

What is left is unchanged and is *not* a knob: per-step latency. The descent is
one dependent DRAM read per step into a 32 MiB `son` array. The only design that
attacks it without touching the output is the per-step scheduler above
(interleave W independent descents, same-hash ones kept ordered); every
prefetch-only variant and the probe-ring prototype were regressions. That was
measured directly on 2026-12-05 and is closed below.

## 2026-12-05: per-step scheduler measured, not worth building

The scheduler was the last open lever, so its ceiling was measured before a day
of plumbing. The descent is now a resumable state machine —
`TreeMatchFinder::start` links the position into its bucket and returns a
`Descent` suspended before its first node, `step` advances it by one node, and
the serial `matches`/`matches_seeded` drive exactly those two functions. That
refactor is behaviour-identical: same 72,817,889 steps, same 44.56 % ratio, same
bytes, on ntoskrnl m3 seq.

The probe is `walk_cost_interleaved` in
`crates/rar/src/codec/common/match_finder.rs`: `lanes` independent descents
advanced round robin, each walking its own slice of the file, against one lane
running the same work. Interleaving independent descents *is* the scheduler's
whole idea, so whatever gap it shows is all the scheduler could ever collect.

Marginal step cost first (`walk_cost_breakdown`, ntoskrnl 13.3 MiB, 32 MiB
window, one lane):

| cut | ns/pos | steps/pos | ns/step |
| --- | ------ | --------- | ------- |
| 4   | 95.6   | 2.21      | 43.3    |
| 16  | 166.9  | 4.83      | 34.6    |
| 48  | 173.7  | 5.48      | 31.7    |
| 96  | 172.9  | 5.51      | 31.4    |
| 192 | 173.8  | 5.51      | 31.5    |

The slope between `cut=4` and `cut=96` is 23.5 ns/step against a 43.6 ns/position
intercept, and a dependent DRAM read is 80–100 ns here. The steps are not
latency-bound any more: `prefetch_children` plus the hardware prefetcher already
cover most of the miss, and steps/pos saturates at 5.5 well before `cut=48`,
which is why a larger budget buys nothing. (These are single quiet-run numbers;
the same host drifts ±30 % between runs, so re-measure interleaved before
quoting them — the numbers on this machine are now 20–40 % higher than this
run.)

Interleaving then says the same thing in ns/step:

| lanes | ntoskrnl | src.rs | ntdll.dll | docs.md |
| ----- | -------- | ------ | --------- | ------- |
| 1     | 33.2     | 16.9   | 17.6      | 27.0    |
| 2     | 31.3     | 21.0   | 22.3      | 39.6    |
| 4     | 33.4     | 22.6   | 28.6      | 65.4    |
| 8     | 38.6     | 25.2   | 36.0      | 83.7    |

(Lane slices differ in length, so the step totals differ; the ns/step column is
the comparison.) No corpus gains anything, and past two lanes the round-robin
bookkeeping and the extra cache pressure make it worse. The premise of the
scheduler — "5.5 steps/query, each a dependent 85–100 ns miss" — described the
2026-09 code, not this one.

Where the collect phase's 2.4 s goes now, by the same decomposition:
23.5 ns × 72.8 M steps ≈ 1.7 s, plus 43.6 ns × 13.9 M positions ≈ 0.6 s. Both
terms are instruction and bandwidth work; neither is a stall to hide. The
levers left in this phase are therefore *fewer* instructions per step or per
position, not more concurrency — and the DP phase (0.96 s) is the other half of
seq time. Both are separate problems from this issue, which is now closed.

### Why the serial form is still the default

`RAR_RS_PIPE` was never wired up: with a zero ceiling there is nothing to gate.
The `start`/`step` split stays because it is behaviour-identical, it is what the
probe drives, and it is the seam any future attempt needs. `Descent` is
`pub(crate)`; nothing outside the module can start one.
