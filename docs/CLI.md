# Command-Line Reference

> Last verified: 2026-12-30 @ `7a79b322`; switch coverage is checked against the
> clap surface, behavior against the tests and the official WinRAR 7.30 tools,
> and the exit-code table against `crates/rar-cli/src/cli/error.rs`.

**WinRAR 7.x-compatible command-line tools.** rar-rs ships three binaries: `rar`
and `unrar`, modelled on the WinRAR 7.x console tools, plus the bundled console
self-extractor stub `rar-sfx`. Every official command is implemented (plus our
RAR4-only `cf` extension); switches follow WinRAR 7.30 semantics, and unsupported
switches are rejected or accepted as no-ops where WinRAR does the same. This page
is the usage reference.

Besides WinRAR's single-letter spellings, most switches also accept a GNU-style
long alias (`--level`, `--overwrite`, `--after`, `--dict-size`, …). `rar --help`
and `unrar --help` list the exact set for each binary.

| Binary    | Purpose                                       |
| --------- | --------------------------------------------- |
| `rar`     | Create and modify archives                    |
| `unrar`   | Extract, list, test and print archive members |
| `rar-sfx` | Bundled console self-extractor stub           |

---

## `rar` — create and modify archives

### Usage

```
rar <command> [switches] archive[.rar] [files...]
```

For extract commands (`x`/`e`), every `files...` argument is a **member
selector**: a non-mask name must match the full stored path or name a
directory (selecting its subtree), while `*`/`?` masks match the basename
when the mask has no path separator and the full stored path when it has
one (a `*` that starts a mask segment also crosses separators, so
`src\*b.txt` finds `src/d/sub/b.txt`). The destination directory is set with
`--dest <path>` (default `.`). A name matching nothing is a hard error,
never a silent dump into a `<name>/` folder.

### Commands

| Command             | Alias | Action                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| ------------------- | ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `a`                 |       | Add files (creates the archive if missing); `a -f`/`a -u` behave like the `f`/`u` commands, `-k` locks the result and `-z<file>` sets the comment; appending to a multi-volume set repacks the whole set (RAR4 and RAR5), keeping the volume size (`-v` is ignored on an existing archive, as the official tools do), numbering, comment, per-volume RR and `.rev` count; a rebuild that replaces every member preserves format, volume size, solid flag, comment, `-hp` and RR                                                                                                                                                                                                                                                                                                                                                                  |
| `u`                 |       | Update: add missing files, replace newer ones                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `f`                 |       | Freshen: update existing members only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `m`                 |       | Move: add files, then erase the sources                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `mf`                |       | Move files only: the tree is archived like `m`, but directories are left on disk                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `d`                 |       | Delete members without rebuilding the archive. Every `files...` argument is a member **mask**, like `x`/`t`: `*`/`?` work, `\` is accepted as a separator, and a plain directory name deletes its whole subtree together with the directory entry. Names that match nothing are skipped (WinRAR reports `No files to delete` and exits 10 only when _no_ name matched, and exits 0 when a mix of present and missing names leaves something to delete). WinRAR additionally erases the archive file itself when the last member goes, as do we                                                                                                                                                                                                                                                                                                   |
| `rn`                |       | Rename archived members. Pairs whose old name matches nothing are skipped — WinRAR treats the list as a filter and still exits 0 — and a trailing unpaired name is ignored. An archive with no complete pair is still opened (a missing archive still exits 10), then left untouched. The old side accepts both `\` and `/`, so a name copied out of `lb` works as printed. Renaming a directory member renames its whole subtree                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `ch`                |       | Change archive parameters. `-cl`/`-cu` convert stored name case; `-z[file]` replaces the archive comment (bare `-z` reads stdin); `-rr<N>`/`-rr<N>%` rebuilds the inline recovery record (`-rr0` removes it; RAR5 accepts strengths above 100); `-tl` sets the archive file time to its newest member and `-tk[date]` keeps the original (or a given) time. With no switches the archive is copied unchanged, like WinRAR. Modifying `ch` cannot recompress, encrypt or decrypt, and cannot merge volumes                                                                                                                                                                                                                                                                                                                                                                                              |
| `k`                 |       | Lock the archive (read-only)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `rr`                |       | Add an inline recovery record (WinRAR's 3% default, or an explicit percentage/legacy parity-sector count). See **Recovery record details (`rr`)** below for units, the trailing-argument extension, volume-set behavior and `ch` surgery                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `rv[N]`             |       | Create `.rev` recovery volumes for an existing set (`rv3` / `rv10%`, default 10%)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `r`                 |       | Repair the archive with its recovery record, reporting WinRAR's per-sector line `Sector N (offsets XXX...YYY) damaged - data recovered` (hex offsets) for every damaged sector; damage parity cannot rebuild reads `cannot recover data`, then it asks `Reconstruct archive structure ? [Y]es, [N]o` (quiet mode rebuilds without asking) and exits 3, like WinRAR. With no record it reconstructs `rebuilt.<name>` by copying eligible RAR5 blocks or re-storing decodable files and directories. Verbatim copies can retain encrypted members without verifying their plaintext. STORE refuses encrypted headers or members even with a password rather than emitting plaintext. Header resynchronization requires plaintext headers. Exit 3 whenever a member was lost or nothing was produced, 0 when everything was recovered — one rule for every container (WinRAR answers 0 for a legacy loss, a container fork we do not copy). RAR 1.3/1.4 prints the banner, says `Cannot repair archive with old format` and produces nothing (exit 3) |
| `rc`                |       | Rebuild missing volumes from `.rev` files                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `s`                 |       | Convert the archive to self-extracting (SFX); WinRAR's inline `s<module>` spelling (`rar sDefault.SFX data.rar`) names the module in the command token. Replacing an existing `<base>.exe` asks WinRAR's console question `Overwrite <name> ?` / `[Y]es, [N]o, [A]ll, n[E]ver, [R]ename, [Q]uit`; `-y` skips it, and a run with no console to answer aborts with `Program aborted` and exit 255, like the official tool                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `s-`                |       | Strip the SFX module from an SFX archive; a plain archive is a no-op (exit 0), a non-RAR input reports `ERROR: Bad archive` and exits 0, and a missing input exits 10                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `c`                 |       | Set the archive comment (stdin, or `-z<file>`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `cw`                |       | Write the archive comment to stdout, or to a file with `cw archive file`. `-hp` archives store the comment encrypted, so reading one requires `-p<password>` or `-hp<password>`; RAR4 `-p`-only archives keep it in the clear. Non-ASCII comments are stored as UTF-16LE and printed as UTF-8 (the official tool prints them through the console code page, so piping its output yields different bytes)                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `cf`                |       | Set/remove a per-member comment (RAR4 only; our extension — WinRAR 7.30 has no `cf` command — and the library rejects RAR5, which has no member-comment block)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `p`                 |       | Print a member to stdout                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `x`                 |       | Extract with full paths                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `e`                 |       | Extract without paths (flat)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `t`                 |       | Test archive contents                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `v`                 |       | Verbose list (WinRAR's `Attributes/Size/Packed/Ratio/Date/Time/Checksum/Name` table; on a volume set only the opened volume's members, with `-->`/`<->`/`<--` fragment ratios and per-fragment `Pack-CRC32`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `l`                 |       | List contents (WinRAR's `Attributes/Size/Date/Time/Name` table; volume sets list only the opened volume's members)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `lb`                |       | List bare (names only)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `lt`                |       | List technical (WinRAR's per-member block: type, sizes, ratio, nanosecond mtime, attributes, CRC32, host OS, compression); `lta` accepted as an alias. The `Details:` line carries WinRAR's annotations (`solid`, `recovery record`, `encrypted headers`, volume number)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `vb` / `vt`         |       | Verbose bare / verbose technical (`vta` alias accepted)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `i`                 |       | Find a string inside members. Bare `i` uses an empty needle, which marks every member (`Found  <archive> / <member>`), exactly like WinRAR. Use `info` for the archive statistics summary (a rar-rs extension; WinRAR has no such command); it also prints `Quick open: yes/no` from the main header locator, which WinRAR's CLI cannot report.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `i[ic\|h\|t]=<str>` |       | Find a string inside members: `i=<str>` (simplified `i<str>`), `ic=` case sensitive, `ih=<hex>` for hex bytes, `it=` also searches UTF-16. Output matches WinRAR: `Found  archive / member` then one context line (text: 69 bytes from the line start with control bytes as spaces; hex: five bytes either side with the matched run dash-joined). Trailing member masks restrict the search; no match exits 0.                                                                                                                                                                                                                                                                                                                                                                                                                                  |

### Service records

The technical modes show a member's NTFS streams (`-os`) as their own blocks
(`rar lt`/`vt` by default), `lta`/`vta` add the trailing `Service: EOF` marker,
and `rar la`/`va`/`lba`/`vba` add one `STM:name` row per stream. UnRAR differs:
only its `lta`/`vta` list streams (also with the EOF marker), while `lt`/`vt`
and the single-line modes stay stream-free — we match both tools.

### Global flags & verbosity

**Global flags** — `-y` (assume yes), `--quiet` (`-idq`), `--silent` (`-inul`),
`--err` (`-ierr`), `--work-dir <path>` (`-w<path>`; the directory WinRAR uses
for temporary files — a missing one is ignored like WinRAR, and it never changes
where outputs are written). `--help` (`-h`, and WinRAR's `-?`) prints the
command/switch help and exits 0; `-iver` prints the version.

**`-idq` vs `-inul`** — `-idq` and `-inul` are not the same switch. `-idq`
suppresses informational output but keeps errors on stderr; `-inul` disables
_every_ message, errors included, while the exit code still reports the outcome
— WinRAR's "Disable all messages". Callers that read data back from stdout
depend on the difference: `unrar p -inul` on a member whose CRC does not match
still streams the bytes and exits 3 with an empty stderr, which is how rarfile
recovers the old-style comment of a RAR 1.5/2.0 archive (those members carry a
16-bit header CRC and always end in a CRC error). `-idq` would leave
`unrar: <member>: CRC mismatch …` on stderr and corrupt the stream.

**Quiet-mode prompts** — Quiet mode follows each official tool: `rar -idq`
answers its own prompts with Yes (an existing destination is replaced without
asking), while `unrar -idq` still asks — and, without a console, keeps the
non-interactive default of skipping. With a terminal and no
`-y`/`-o±`/`-or`/`-f`/`-u`, extraction asks `Y/N/A/R/Q` per existing file, like
WinRAR's console mode.

### Input syntax (WinRAR parity)

- **List files**: any file/member argument starting with `@` names a plain text
  list (`rar a arc @files.lst`, `unrar x arc @members.lst`); `@` alone reads the
  list from stdin. `//` starts a comment, blank lines are ignored, and `-@`
  disables list processing (`-@+` re-enables). Lists are decoded as UTF-8 with a
  Latin-1 fallback; UTF-16 lists are detected by BOM. `-sc<charset>l` overrides
  the guessing (see `-sc`).
- **Implicit `*.*`**: `rar a archive` with no files (and no `-si`) archives
  the top-level files in the current directory (hidden and extensionless files
  included; directories are not selected), like WinRAR. `u`/`f`/`m`/`mf` use
  the same implicit `*.*`, and a trailing `.*` mask also matches extensionless
  names (`*.*` selects `noext`, `f.*` selects `f`).
- **Stream input**: on `a`, `m`, `mf`, `u`, `f`, `a -u` and `a -f`, `-si<name>`
  selects just the stream, even with additional file arguments. The label is a
  member name, not a path to read or delete. Neither moving nor `-df` removes
  a disk file with that name. Do not combine it with `-as`, a bare `-z` or
  masks from stdin (`-x@`/`-n@`). On these write commands, an empty `-n@`
  include list is an error, not permission to select the working directory.
  Disk size and time filters apply before
  same-name matching, so an excluded source consumes no replacement slot.
- **Archive-name resolution**: `rar a foo f.txt` writes `foo.rar` — a missing
  extension is filled in with `.rar`. Other archive-taking commands resolve an
  extensionless argument that is not an existing regular file to
  `<name>.rar` (directories and missing names included); existing extensionless
  regular files are opened literally. Read/list/test commands also probe
  `<name>.part1.rar` before reporting the inferred `<name>.rar`. `--` ends
  switch parsing: tokens after it are literal (`rar a arc.rar -- -weird`
  archives `-weird`, not `-w eird`).
- **Member filters**: `t`, `v`, `l`, `lb`, `lt`, `vb`, `vt` (and the UnRAR
  equivalents) accept member names after the archive and process only the
  matches; a filter matching nothing is an error for `t` (exit 10) while the
  listing commands print an empty table and exit 0, like WinRAR.
- **Archive-name masks**: every archive-taking command (`x`, `e`, `t`, `l`,
  `lb`, `lt`, `v`, `vb`, `vt`, `p`) accepts a wildcard in the archive name
  (`unrar x 'a*.rar' out\`) and processes every match in one run. The good
  archives carry on past a bad one — official prints `ERROR: Bad archive <name>`
  on stderr and, when the mask produced more than one name, ends the stdout
  report with `Total errors: <n>` (or `No files to extract` when none of them
  opened) and with the first error's code (13 for a non-archive; measured
  against 7.30) — while the listing commands report a bad archive on stderr but
  always exit 0. A mask matching no archive exits 10 for `x`/`e`/`t`/`p`; the
  listing commands treat it as an empty listing and exit 0 (6.23/7.30). A volume
  set covered by the mask — bare or behind a directory prefix — is extracted
  once through its first volume (`x set.part*.rar` and `x sub/set.part*.rar` do
  not re-extract the set per part).
- **Non-RAR inputs**: for an existing `.rar` path (case-insensitive suffix),
  `t`/`x`/`e`/`p` report `ERROR: Bad archive <name>` and exit 13. Any other
  suffix or extensionless existing file reports `<name> is not RAR archive`
  (verbose `t`/`x` also print `No files to extract`) and exits 10.
  `a`/`u`/`f`/`m`/`mf`/`d`/`cw` (and our `cf` extension) report
  `ERROR: Bad archive <name>` and exit 13 regardless of suffix;
  `ch`/`rn`/`k`/`rr`/`c`/`rc`/`rv`/`s`/`s-` report
  `ERROR: Bad archive <name>` and exit 0 without changing the file; `r` exits
  10 with `Unexpected end of archive` / `Corrupt header is found` /
  `No files found`. A file containing only a stray RAR signature is still
  rejected by `s-` without writing output (exit 1 for RAR5, 3 for RAR4, matching
  WinRAR's corrupt-header diagnostics).
- **Missing archive arguments**: `k`/`r`/`rc`/`rv`/`s`/`s-` and the
  `ch`/`rn`/`c`/`cw`/`cf`/`rr` commands exit 10 after `Cannot open <path>`; `d`
  exits 6. `rv`/`rc` on an existing single-volume archive or one without `.rev`
  files are exit-0 no-ops.
- **Extraction destination**: the trailing argument is the destination when it
  ends with a path separator (`rar x arc.rar dest\`) or names an existing
  directory (`rar x arc.rar existing-dir`, like WinRAR 6.23); an explicit
  `--dest` wins.
- `rar d archive` without members deletes every member and removes the archive
  once it is empty (measured against WinRAR 6.23), not a no-op.
- `u` on a missing archive creates it (like `a`); `f` prints
  `Creating archive …` + `WARNING: No files` and exits 10 without writing, as
  Rar.exe 6.23 does.
- `u`/`f` with nothing to change prints `Updating archive …` and
  `WARNING: No files` on stdout and exits 10 (Rar.exe 6.23/7.30 do the same);
  `-idq` silences both lines.
- Invalid switch values are rejected where Rar.exe 6.23 silently falls back to a
  default: `-mdabc` and `-ta2020-13-40` still create an archive there,
  `-v0`/`-v5`/`-vabc` become a single-volume archive, and `-e+Q` (unknown
  attribute letter) becomes an empty mask that matches nothing. We exit 2/7 with
  a message instead. `-tk<date>` is supported by 7.30 (6.23 ignores the date and
  only honours bare `-tk`).

### Switches

#### Compression & format

| Switch                                                   | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| -------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `-m0` … `-m5`                                            | Compression level (Store … Best)                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `-ma5`                                                   | RAR5 format (default; v50, with a > 4 GiB `-md` keeping WinRAR's auto v50/v70 semantics)                                                                                                                                                                                                                                                                                                                                                                   |
| `-ma7`                                                   | Force RAR7 (v70) members at any dictionary size — an extension beyond WinRAR 7.30, which only switches to v70 above a 4 GiB dictionary                                                                                                                                                                                                                                                                                                                     |
| `-ma4`                                                   | Legacy RAR3/4 container (v29): full write-side since 2026-09 — STORE + LZSS m1–m5 + PPMd, VM filters, -hp, RR, solid chains; byte-verified against WinRAR 6.23 (the last RAR4 producer) and read by 7.30/UnRAR; `-md` selects the fixed-width (64 KiB–4 MiB) window, capped at the member-set need                                                                                                                                                         |
| `-ma13` / `-ma14`                                        | DOS-era RAR 1.3/1.4 container (`RE~^`, v14): STORE + Unpack15 m1–m5, solid chains, archive comments, `-p` member encryption and old-style `.rar`/`.r00` volume sets (`-v`, up to 901 volumes); `-hp`/recovery/quick-open/owner/streams/BLAKE2sp/dictionaries are rejected, and `-sfx` is rejected because official tools only recognize the legacy DOS stub. Extension beyond WinRAR 7.30 (which cannot write this container); UnRAR 7.30 reads the output |
| `-ma2`                                                   | Legacy RAR 2.x container (v20) member writer                                                                                                                                                                                                                                                                                                                                                                                                               |
| `-ma15`                                                  | Legacy RAR 1.5 container (v15) member writer                                                                                                                                                                                                                                                                                                                                                                                                               |
| `-md<size>`                                              | Dictionary size (incl. RAR7 >4 GiB when `-ma7`); follows `-md`, default 32 MiB, capped at 2× member size; with `-ma4` it sets the fixed-width RAR4 window instead (64 KiB..4 MiB), capped at the member-set need. Units are binary, fractional digits are dropped (`-md1.5` = 1 MiB), and sizes up to 4 GiB follow WinRAR's RAR5 dictionary validation (powers of two, or within the first 1/32 increment above one). On read commands (`x`/`e`/`p`/`t`) it also raises the extraction dictionary cap (no unit = MiB), like WinRAR |
| `-mdx<size>`                                             | Decompression dictionary cap (default 4 GiB; no unit = GiB; same units/fraction/validation rules as `-md`); on refusal the error prints the dictionary size, the 4 GiB cap, and the concrete `-mdx<size>`/`-md<size>` switch to allow it                                                                                                                                                                                                                      |
| `-mt<threads>`                                           | Compression/decompression thread count (any positive; the worker pool clamps to the host's cores)                                                                                                                                                                                                                                                                                                                                                          |
| `-s` / `-s-` / `-ds`                                     | Solid archive / disable solid (last of `-s`/`-s-` wins) / keep the input order: a solid archive sorts its members by extension (case-insensitively, no-extension group first), then by base name, size and full name, and appends the directory entries last, deepest level first; `-m0` keeps the collection order (directory entries still go last, deepest first), and `-ds` also turns off the extension sort `update`/`freshen` otherwise apply to appended files; a source named more than once moves to its last collection position (WinRAR `-o+` semantics) |
| `-s=d` / `-s=v` / `-s=e` (aliases `-sd` / `-sv` / `-se`) | Split the solid statistics: continuously (default), at each volume (`-sv`) or when the member extension changes (`-se`); `-sv` is rejected for RAR4 and both resets are rejected for RAR 1.3–2.x, whose chains cannot carry a reset flag. The switch is accepted (and ignored) on read commands, like WinRAR                                                                                                                                               |
| `-ms<list>`                                              | List of file types to store without compressing                                                                                                                                                                                                                                                                                                                                                                                                            |
| `-mcl`                                                   | Long-distance matching (WinRAR hidden switch) — automatic at `-m2`…`-m5`; the `-mcl` switch is accepted (no-op) because long-range matching is always on for those levels, matching WinRAR 7.30                                                                                                                                                                                                                                                            |
| `-mc[ch][mode][+/-]`                                     | Advanced filter policy: `-mc-` disables every filter, `-mcd-`/`-mce-` disable delta/x86, `-mcd+`/`-mce+` force them on all data (`-mcd<N>+` picks the delta channel count, 1–31); forcing both (`-mcd+ -mce+` / `-mcde+`) emits one non-overlapping filter per 64 KiB block, like WinRAR (an overlapping pair is what a reader rejects); `-mcl±`/`-mcx±` are accepted without effect (long-range always on, exhaustive search not implemented)             |
| filters                                                  | Automatic output filters: x86 `E8`/`E8E9` for code **and delta (multimedia) for correlated multi-channel data** (audio PCM, raw bitmaps, database pages) are applied per-member before LZSS and written as non-solid filter members; both decode byte-for-byte under WinRAR/UnRAR                                                                                                                                                                          |

#### Encryption & integrity

**Updating encrypted files:** Like WinRAR, `u` and `f` can replace a standalone
RAR5 encrypted member **with plaintext** if you omit `-p`. Supply the intended
output password on every update. This does not bypass reading encrypted headers
or decoding solid chains. The Rust `ArchiveEditor` instead checks the member's
original password by default; `EditOptions::allow_replacement_password_change`
relaxes that check but does not encrypt previously plain members.

**Opening an archive:** Outside `a`, `u`, `f`, `m` and `mf`, `-hp<password>`
supplies the same read credential as `-p<password>`. The last explicit value
wins. A bare `-hp` reuses an earlier password or prompts for one. On commands
such as `rn`, `d` and `ch` it does not request a change to header protection.

**Protecting new data:** An explicit CLI password protects the payload of
**each** new or replaced file, including a previously plain slot. It does not
convert untouched plain files. To switch from visible to encrypted headers
with `-hp`, create a new archive or replace all existing members. A partial
upgrade is refused before publication. The CLI checks the affected slots and,
for header protection, every staged data volume even without `-t`. These
checks inspect the stored flags; use `-t` for a full integrity test.

| Switch                 | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| ---------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `-p<password>` / `-p-` | Set / clear password (file-level; AES-256 for RAR5, the legacy per-generation ciphers for RAR 1.5–4.x). A bare `-p` with no value asks for the password — `Enter password:` with echo off when stdin is a terminal, and one line from stdin otherwise, so the official `rar -p texts.rar *.txt < psw.txt` form works; passwords are case-sensitive and truncated to WinRAR's 127 characters; `-p-` disables the prompt entirely                                                                                                                                                                                                               |
| `-hp<password>`        | Encrypt headers too (a bare `-hp` takes the password from `-p`, and asks for it when no password switch is given, like `-p`); multi-volume sets repeat the plaintext encryption header on every volume. RAR5 `-hp` editing re-encrypts every rewritten header, so `rn`/`ch`, archive comments (`c`/`cw`, `a -z`), delete (single- and multi-volume) and `-k`/lock all work, as do RAR4 `-hp` comments. The archive comment is encrypted too: RAR5 stores an ENCR record in the CMT block's extra area, RAR4 appends a salt to the CMT header and AES-encrypts the payload (`FHD_SALT`); `-p` without `-hp` keeps it in the clear, like WinRAR |
| `-htb`                 | BLAKE2sp hash records, **replacing** the CRC32 field (verified on read)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `-htc`                 | CRC32 hash records (the default; accepted on every command, like WinRAR)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |

#### Volumes & recovery

| Switch       | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| ------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `-v<size>`   | Multi-volume (e.g. `-v1m` = 1 MiB, `-v100K` = 100,000 bytes; fractions like `-v1.5m` and `b`/`K`/`M`/`G`/`T` decimal units are accepted, and no suffix means thousands of bytes). Repeating `-v` sizes the first volumes individually (`-v100k -v200k`: volume 1 is 100 KB, every later volume 200 KB), matching WinRAR. Both RAR4 and RAR5 use WinRAR's zero-padded `partNN` names; we choose the width from the final actual volume count (minimal padding: 4 parts are `part1..part4`, 12 are `part01..part12`). WinRAR instead estimates from the input size before compressing (`digits(8 * estimate / 7 / effective_volume_size + 1)`), so its names can be wider than needed (a `-v100k` set compressed to 4 parts can be `part01..part04`); this is an intentional divergence, see `docs/PITFALLS.md`. `-v-` cancels a requested size (WinRAR), leaving a single archive. On an existing archive `-v` is ignored, matching the official tools (6.23 and 7.30): a single file stays single and a set keeps its original volume size and numbering. `-v0` means no split. Positive sizes below 1000 bytes are clamped to exactly 1000 bytes for both RAR4 and RAR5 (matching 6.23 RAR4; 7.30 RAR5 deducts header/tail reserves from its 1000-byte budget and emits slightly smaller `-v1b` volumes, see `docs/PITFALLS.md`), so `-v1b` still splits a large member instead of rejecting the header budget                                                                                                                                                                                                                                           |
| `-v`         | Bare `-v` takes no value. On a create/update it is WinRAR's volume-size autodetection: a fixed disk yields a single archive, which is what we write (a removable target is not probed). On `l`/`v`/`lb`/`lt` and their variants it lists every volume of the set starting from the named one, each volume scanned on its own exactly like WinRAR                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `-vn`        | RAR4 volume sets (`-ma4`) use the old `.rar`/`.rNN` names (and no `MHD_NEWNUMBERING`) instead of the default `.partNN.rar`; ignored by other formats (WinRAR's `-vn`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `-rr[N]`     | Inline recovery record; a bare `N` is the legacy RAR4 parity-sector count — clamped to the prefix's sector count, `-rr0` disables it — `N%` a percentage (rounded up to whole sectors), and bare `-rr` WinRAR's 3% default                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `-rv<N\|N%>` | Recovery volumes; a bare `-rv` asks for WinRAR's 10% default. The write commands and standalone `rv` cap the count at 10× the data-volume count, subject to format limits. Percentages round up. On a write, `-rv0`, `-rv0%` and `-rv-` remove existing recovery volumes. RAR4 sets (`-ma4`) use the trailer `.rev` layout (`base.partNN.rev`; `-vn` → `baseN.rev`), since our volumes end in the 20-byte `ENDARC`'s zero tail; the legacy full-parity format (`base<data>_<rec>_<idx>.rev`) is still **read** for older sets; silently skipped when the archive ends up single-volume                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `-qo[-\|+]`  | Quick-open record. Bare `-qo` spells out WinRAR's default _automatic_ rule: a record is written for a volume whose member data run exceeds 4096 bytes (measured: no record at 4096, one at 4097), which is also what we do by default. `-qo+` forces a record everywhere and `-qo-` disables it (no record, and the main header drops its locator entirely). A volume that earns nothing still reserves the locator with zeroed offsets, exactly like WinRAR. With `-v` **every volume** decides for itself (each record caches that volume's copies of the headers, before the inline `-rr` record), matching WinRAR's layout. Listing commands (`l`/`v`/`lt`/`lb`, and UnRAR's) read it when present and fall back to a full scan otherwise, like WinRAR. The record combines with `-hp`: its header and data area are sealed with the archive key (so nothing of the member list leaks), and both our reader and official 7.30 read it back |

#### Format options on existing archives

`a`, `m`, `mf`, `u` and `f` validate options against the existing container,
even when the last old member will be replaced. `-m`, `-md` and `-htb` apply
to the incoming members, not their retained solid neighbours. `-qo+` and
`-qo-` apply to the final catalog on each RAR5/7 volume; bare `-qo` selects
automatic mode. With encrypted headers, request `-qo` or `-qo+` explicitly.
Without an explicit `-rr` the existing recovery strength is retained;
`-rr0` and `-rr-` remove it.

#### Recovery record details (`rr`)

- **Units and defaults** — WinRAR's `rr` ignores every requested strength and
  always writes its 3% default (measured: 6.23 and 7.30), so we match the
  default but honor an explicit one, with `a`'s units: `-rr20%` is 20 percent,
  `-rr20` is a legacy RAR4 parity-sector count (clamped to the prefix's sector
  count), bare `-rr` is 3%. For RAR5 a bare `-rr<N>` is a percentage too, and
  strengths above 100 (up to the stored byte) are accepted; `-rr0` removes the
  record in both container families. WinRAR's inline token `rr5%` is the same
  command with the strength embedded. A trailing argument (`rr archive.rar 20`
  / `20%`) is our own extension and always a percentage; a malformed trailing
  token is ignored (falling back to 3%) like WinRAR, and when both `-rr<N>%`
  and `-rr<N>` are given the percent form wins. On `a`/`update`, `-rr<N>`
  likewise counts legacy RAR4 parity sectors. Percent forms round **up** to
  whole 512-byte sectors (two-sector floor), so a record never protects less
  than the requested percentage.
- **Volumes** — With `-v`, every data volume carries its own record protecting
  that volume, and `.rev` recovery volumes (`-rv`) may be combined with it. On a
  volume set the record's strength is carried over from the existing volumes, so
  an edit rebuilds them instead of dropping them; an explicit strength
  (`rr <set> N` / `-rr<N>`) overrides the carried one and repacks the whole set.
- **`ch -rr` on sets** — WinRAR's own `ch -rr<size>` on a set only appends the
  record to the volume it was opened on (which then grows past the volume size)
  and leaves the other volumes alone (measured on RAR4 and RAR5 sets). Our RAR5
  `ch -rr<N>%` now does the same header surgery — the opened volume's main
  header gains the recovery flag and an RR locator field, the body shifts, the
  record lands between the data and the end block, and every other volume is
  untouched; the parity payload can differ by a few bytes from WinRAR's sizing,
  and official `r` accepts and repairs it. RAR4 sets get the same treatment —
  the opened volume's main header gains `MHD_RECOVERY`, its 16-bit header CRC is
  recomputed, and the NEWSUB record is inserted before the end block, with the
  other volumes untouched. An SFX set's first volume works too (the stub stays
  and the archive behind it is shifted); WinRAR 7.30 refuses that case
  (`Corrupt header is found` / `Bad archive`, exit 3), so it is our extension.
  `-hp` sets get the same surgery: the main header and the record's service
  header are re-sealed with the archive key (`-p<password>` required), locator
  offsets stay anchored at the main header behind the `ENCR` block, and official
  `lt`/`x`/`r` accept the result.
- **Rebuilds** — `ch` runs that change other parameters still rebuild every
  volume so each part stays within its size. A rebuild that erases the staged
  archive (`u` replacing the last member, `a` replacing the only one) carries
  the record over. Rebuilds and appends use the lengths of the original
  nonfinal parts in order and repeat the last known limit when growing.
  The last part can be nearly empty: its length is not a size limit. A lone
  part does not record the original capacity. Recovery volumes are
  generated only after the final split and all metadata changes. Without an
  explicit `-rv`, `a`, `u`, `f`, `m` and `mf` keep the number of confirmed
  recovery volumes, subject to the usual limits, whether or not old members
  survive. The archive does not record the original `-rv` percentage. This
  preserves an absolute number of repair rows, not a fraction of the set:
  when growing from three to four parts, one row stays one. Pass `-rvN%`
  on each write to scale protection with the final set size.
  A final single part needs no recovery volumes. Legacy `-rv` writes require
  RAR4 with unencrypted headers, equal nonfinal part lengths and a final part
  no longer than those parts. Otherwise an official repair can report success
  with extra padding in a restored part. Use RAR5/7 for unequal part sizes.

#### Paths, time & misc

**Recursion, selection, destination**

- `-r` / `-r0` / `-r-` — recurse into subdirectories (with / without / none)
- `-ep` / `-ep1` / `-ep2` / `-ep3` / `-ep4<path>` — path strip
- `-ap<path>` — archive path prefix
- `-x` / `-x@<list>` — exclude; `-n` / `-n@<list>` — include. A bare `-x@`/`-n@`
  reads the masks from standard input, one per line, like WinRAR. Masks use the
  same rule as member selectors: one without a path separator matches the
  basename (`-n*f1.txt` stores `t/f1.txt`), one with a separator matches the
  whole stored path with a leading `*` crossing separators, and a mask with no
  wildcard also selects a directory's subtree (`-xsub` drops `sub/...`).
  Directory records take part too, so `-n*` keeps the tree while `-n*.txt`
  stores no directory (official 6.23 behavior)
- `-ed` / `-ed1` / `-as` — store no directory records at all / skip only empty
  directories / sync. With `-as -o-`, names skipped because they already
  exist remain in the archive. Their source files are not deleted by `-df`.
- `-sl<size>` / `-sm<size>` — select files smaller / larger than the size.
  Bare numbers are bytes, unlike the thousands of bytes used by `-v`.
- When replacing duplicate names, each incoming file consumes at most one
  old occurrence. A legacy solid or split archive that would need its blocks
  reordered is left unchanged instead of silently changing extraction order.
- `-ad` / `-ad1` / `-ad2` / `-am` — append the archive name to the destination;
  extract into each archive's own directory (with / without a per-archive
  subdirectory)
- `-op<path>` / `-or` — output path / auto-rename

**Links, streams, metadata**

- `-ol` / `-ol-` / `-ola` / `-oh` — store symlinks as redirects / skip links
  when archiving and extracting / extract links with dangerous targets as-is
  (`-ola` disables the link safety checks). A target is resolved the way the
  file system resolves it: links already in the output folder are followed, and
  a `..` may only walk up through an existing real directory (a name that is
  missing, a plain file or a link is not trusted, because a later member can
  still turn it into a link). A link whose target escapes the
  destination is refused **on its own**: the rest of the archive still extracts
  and the run prints `Skipping the potentially unsafe <name> link` and exits
  **1**, like WinRAR. `-o-` skips do not fail the run, but when _every_ selected
  member is skipped the run says `No files to extract` and exits **10**, like
  Rar.exe 6.23/7.30 and UnRAR.exe 7.30. With `-ol` a directory symlink or
  junction is stored as a redirect instead of walking its target — Windows
  writes a Windows symlink (2) or junction (3) like WinRAR. Hard links:
  hard-link groups store the first path and redirect the rest, and every
  redirect keeps the link's modification time (Windows and Unix, RAR5 only).
  Extraction recreates a junction as a real NTFS mount point.
- `-am[s,r]` — archive metadata. `-ams` (and bare `-am`) stores the archive's
  original name and creation time in a main-header record; an append without it
  drops the record and an append with it refreshes it to the archive's current
  name and time, like WinRAR. `lt` prints `Original name:` / `Original time:`
  (with a ninth-digit nanosecond field; `l` shows minutes). `ch -amr` renames
  the file back to the saved name and restores its times; an archive without a
  record makes it a silent no-op. Each volume of a set stores its own name
  (`x.part2.rar`) and its own write time, during creation and during an append
  that rebuilds the set. `-amr` asks `Overwrite <name> ?` before replacing an
  existing file (a closed stdin counts as "no"); the rewrite copies member
  payloads verbatim, so compressed data is never recompressed.
- `-vp` — pause before each next volume while creating a multi-volume set: on a
  console the CLI asks `Create next volume? [Y]es, [N]o, [A]ll`, where `n`/`q`
  cancel the set with exit 255, `a` answers every remaining volume at once, and
  a closed stdin is `Read error in the file stdin` with exit 12 (Rar.exe
  6.23/7.30 semantics). A piped stdin is not a console and keeps creating
  volumes without a prompt, exactly like the official tool; `-idq`/`-inul`
  silence the prompt. Extraction does not pause per volume (the reader has no
  per-volume hook).
- `-ri<P>[:<S>]` — task priority, Windows only: `P` is 0 (leave the default) to
  15 (realtime), mapped onto the Win32 priority classes (1-4 idle, 5-8 below
  normal, 9-11 normal, 12-14 high, 15 realtime). A realtime request without the
  privilege is ignored, like WinRAR. The optional post-I/O sleep `S`
  milliseconds is validated (0-1000) but not enforced: the I/O happens inside
  library threads without such a hook.
- `-sc<charset>[GLCR]` — character set for text files and redirected messages:
  `U` UTF-16 (BOM picks the endianness, missing BOM means LE), `F` UTF-8, `A`
  the native ANSI code page, `O` the OEM/DOS code page. Objects: `G` `-ilog` log
  files, `L` `@listfile`s, `C` comment files (`-z`, `c`, `cf`, `ch`, `cw`), `R`
  messages written to redirected files or pipes; without objects the charset
  applies to all. Comment files and `cw` output carry a BOM like WinRAR's;
  redirected messages do not. Object `R` is Windows-only like Rar.txt says: the
  Unix build accepts the switch but leaves redirected output in the native
  encoding. Conversion to a legacy code page replaces unrepresentable characters
  (`?` on hosts without the Windows code pages).
- `-os` / `-ow` — NTFS streams / owner. On Windows, `-os` refreshes ordinary
  files through the path writer so old streams are replaced. If a duplicate
  or referenced slot cannot be moved, the write is refused instead of keeping
  stale streams.
- `-om[-|1][=ext;ext]` — propagate the archive's Mark of the Web to extracted
  files: zone value only, every field with `1`, optional extension filter
  (Windows only)
- `-oi[0-4][:<minsize>]` — identical files as references: `-oi`/`-oi1` store the
  first file and reference the rest, `-oi2` announces the groups, `-oi3`/`-oi4`
  list them and create no archive; default 64 KiB minimum (RAR5 only).
  File copies and `-oh` hard links must resolve to an unambiguous earlier
  member with data, directly or through other references. `t` checks these
  relationships. `rn` updates references to renamed members; removing a
  target while retaining its references fails without publishing the edit.
  Symbolic link targets are stored literally.
- `-sfx[name]` — create an SFX archive at create time. The module goes on the
  first volume only, named like WinRAR names it: `{base}.exe` for a
  single-volume archive and `{base}.part1.exe` for a set (later volumes stay
  `{base}.partN.rar`); on Linux the first volume takes `.sfx` instead of `.exe`
  (official `rar s` spelling). Both `-sfx` and `s` default to the bundled
  **console** self-extractor built next to `rar` (`rar-sfx`, so no WinRAR
  install is needed; `RAR_SFX_STUB` overrides it), falling back to an official
  console stub (`WinCon.SFX` / `default.sfx`); readers accept either spelling of
  part 1. The stub's own command line follows WinRAR's console SFX: the commands
  `-x` (extract, default) / `-t` / `-v` / `-?`, an archive-password prompt (no
  echo; also settable with `-p<pwd>`, `-p-` disables it) and an interactive
  overwrite prompt (bypassed with `-y`/`-o+`, or `-o-` to skip, `-or` to
  rename). It exits 11 on a wrong password and 12 when a prompt is closed, like
  WinRAR. Run on its own (no archive appended yet), the module prints that usage
  summary and exits 0 instead of scanning its own executable image (PE, ELF, or
  Mach-O) and failing with a bogus header CRC; an appended payload with no
  readable header is still a real error (exit 3). A created SFX is marked
  executable on Unix. Subsequent replacements retain ordinary Unix mode bits.
  The module counts toward the first volume's size and is covered by `-rv`.
  A missing first volume can be rebuilt with the complete module but a `.rar`
  suffix: the recovery rows do not encode the original filename. Legacy split
  SFX sets require part numbering (no `-vn`). With legacy `-rv`, use `-ma4`
  with readable headers and enough room for the module plus 512 bytes in the
  first volume, or choose RAR5. Appending to and updating an existing split
  SFX set are not supported.
- `-z<file>` / `-c-` — comment file / no comment (`-z` is accepted and ignored
  outside the create and comment commands)

**Time**

- `-ta` / `-tb` / `-tn` / `-to` — time filters. `m`/`c`/`a` modifiers name
  mtime/ctime/atime and may be combined (`-tnmc30d`); a later switch naming the
  same kind replaces the earlier one, plain filters must all pass, and the `o`
  modifiers form one OR group (`-tnco30d -tnmo1d`). `-ta` includes a file
  matching the date exactly, `-tb` does not. Dates before 1970 are accepted
  and compared as negative Unix timestamps
- `-tl` / `-tk[<date>]` — set the archive time to newest / keep it, or set it to
  the given local date
- `-ts[mcap][±,1]` — three timestamps; naming kinds **adds** them to the
  defaults, so `-tsc`/`-tsa` keep the modification time and only `-tsm-` removes
  it, like WinRAR; kinds and modifiers combine in one switch, each kind taking
  its own (`-tsm1c1p` is low-precision mtime and ctime plus `-tsp`); `-ts-`
  omits the time field for RAR5 and is ignored for RAR 1.3–4.x, whose fixed
  headers always carry DOS local time
- `-tsp` — preserve source access time

RAR5/7 path replacements apply the same `-ts`, `-ai` and `-ow` settings as
new files. With `-tsa` the saved access time is sampled before content checks
for source deletion or deduplication. This is independent of `-tsp`, which
restores the time on disk. `-tsm-a` stores access time without a modification
time. Updating a member does not apply these switches to its solid neighbors.

**Misc**

- `-da` / `-df` / `-kb` / `-si<name>` — delete the archive after a successful
  extraction (confirmed volumes and `.rev` files only) / delete archived
  sources / keep broken / stdin member. A delete failure exits 14 (WinRAR
  7.30). Mixed RAR 1.3/1.4 numbering such as `set.part1.rar` plus
  `set.part1.r00` is readable but not eligible for `-da`.
- Unlike official 7.30, `rar` and `unrar` keep the archive on a partial or
  skipped extraction, including a selection that omits an empty directory.
  `-da` requires at least one file or link written to disk. It checks the
  actual destinations and the confirmed archive set before deleting any part.
  A member extracted over a recovery volume is kept as an output.
- `-df`, `-dr`, `m` and `mf` check the selected bytes against the decoded
  staged members and recheck the published volumes and sources after logging.
  Reading through a directory link does not grant permission to delete its
  children. These checks cost extra I/O. A failed preflight exits 14 without
  starting deletion; it does not roll back a published archive. Individual
  deletions are not atomic as a group. Do not modify these paths concurrently.
- `u` and `f` pair transformed source names with existing members in occurrence
  order, even when a timestamp or `-o-` skips a pair. `u` adds unmatched
  sources; `f` leaves them on disk. `m` and `mf` use the same transformed
  names for conflict checks and storage. With `-ep`, `m` still tries to remove
  the directories it walked; `mf` leaves them alone.
- `-si` on `x` / `e` / `t` reads the whole archive from stdin (spooled to a
  temporary file; the `ARCHIVE` argument is only a label). Deviation: a
  concatenated multi-volume set on stdin verifies clean here (the parts are read
  as one stream), where official 7.30 fails with `Cannot find volume /rar` and
  exit 6.
- `-df` also removes the source **directories** the run emptied, deepest first;
  a directory that still holds files the archive did not take (an `-x`
  exclusion) is kept with a warning, like WinRAR
- `-dr` implies deletion like WinRAR: the archived sources are moved to the
  Recycle Bin (one `SHFileOperation` per run, files only; emptied source
  directories stay, as official 7.30 leaves them). Windows only; elsewhere the
  switch is rejected before anything is archived
- `-limd<size>` — abort extraction once the cumulative bytes written to disk
  would exceed `<size>` (WinRAR 7.30 semantics: no space after `-limd`,
  fractions allowed, lowercase `k`/`m`/`g`/`t` are binary, uppercase
  `K`/`M`/`G`/`T` are decimal, `b`/`B` are bytes, a bare number is bytes, and
  `0` or an empty value removes the limit). Members are charged in archive
  order before writing; skipped members, directories and refused links do not
  count. The offending member is not created (earlier files remain), the run
  exits 15, and stderr prints `Disk write limit exceeded. Allowed <size> bytes,
  current <n> bytes.` (`-idq` keeps that diagnostic, `-inul` hides it). It
  applies to `x`/`e`/`p`, works in both `rar` and `unrar`, and has no default
  cap. The rule of thumb: official WinRAR has only this option, while
  `--max-unpacked` / `--max-total-unpacked` are optional rar-rs safety
  extensions that also default to unlimited.
- `-limm<size>` — abort extraction/test/print once a compressed member's
  decoding dictionary would exceed `<size>` (WinRAR 7.30: same no-space syntax
  and units as `-limd`, and bare/`0` clears the limit). Stored members and
  directories allocate no dictionary and are not checked. RAR5/7 checks the
  allocated window, rounded up to a power of two. A window equal to the limit
  is allowed. stderr prints `Memory usage limit exceeded.
  Allowed <size> bytes, current <dict> bytes.` (no trailing newline), stdout
  prints `Program aborted`, and the run exits 15. It applies to `x`/`e`/`p`/
  `t`/`-so` in both `rar` and `unrar`; listing commands accept and ignore it
  like WinRAR. `-idq` keeps the stderr diagnostic and drops stdout, `-inul`
  hides both. `-limm` and `-limd` are independent and may be combined: each
  limit is enforced, but the run aborts on the first refusal and prints one
  diagnostic. For the same compressed member the dictionary check runs before
  the disk-write charge, so memory wins when both would trip, like WinRAR 7.30.
- `-limt<sec>` — abort a long operation once that many seconds have elapsed: the
  timer sets a cancel flag installed on every archive the run opens, and a
  timeout exits 15 with `Timeout exceeded.` (rar only; UnRAR rejects the switch,
  like the official binary)
- `-ver[n]` — file versions. On create (`a`), update (`u`) and freshen (`f`),
  `-ver` keeps the replaced member as an old version and `-verN` caps how many
  are retained. On extraction the default writes only the current version,
  `-ver` writes every version as `name;N`, `-verN` writes only version `N` under
  the plain name, and a `name;N` selector picks that version alone. RAR5 stores
  the version in the VERSION extra record (RAR 1.5–4.x keeps `;N` in the name),
  so WinRAR reads our archives the same way. Each update renumbers the chain
  oldest-first like WinRAR: the physically oldest member holds `;1`, the next
  one `;2`, and the unversioned member is the current copy; a cap (`-verN`)
  drops the oldest entries and renumbers what survives. Without `-ver`,
  ordinary writes match current members only, even if older versions come
  first. `u` and `f` compare the input time to the current member before
  rotation. Rotation refuses ambiguous chains (multiple current members of
  the same name or duplicate version numbers).
- `-ag[fmt]` — auto-name from the local time
- `-y` / `-o[±]` — yes / overwrite mode (`-o` alone is the default ask mode and
  takes part in last-wins with `-o+`/`-o-`). On a console (stdin is a terminal),
  extraction without `-y`/`-o±`/`-or` asks before replacing each existing file
  (`Y`es / `N`o / `A`ll / `R`ename / `Q`uit), like WinRAR; a non-interactive run
  (piped stdin, CI) keeps WinRAR's non-interactive outcome and skips. `-o+`
  overwrites, `-o-` skips and `-or` auto-renames — none of them prompt. On
  `a`/`u`/`m`, `-o-` skips source names already present in the archive while
  still adding new members, leaves skipped sources on disk, and exits 10 when
  nothing remains to process; explicit `-o` ask mode is extraction-only, while
  `a`/`u`/`m` treat it as the default overwrite mode. A skipped extraction
  member prints nothing, matching Rar.exe 6.23/7.30: with `-o-` an archive
  whose members all exist ends with `No files to extract` (exit 10). Two
  members whose names collide under Windows case folding are resolved by WinRAR
  before writing (`No files to extract`, exit 10); we write the surviving member
  and report it as extracted
- `-ierr` / `-ilog` / `-iver`, `-cfg-`, `-sc<charset>`
- `--max-unpacked <size>` / `--max-total-unpacked <size>` — optional bounds on
  how much an extraction may write or stream: the first rejects any member
  whose _declared_ uncompressed size exceeds `<size>`, the second rejects a run
  whose total would. Bare sizes are bytes; an optional `k`/`m`/`g`/`t` suffix
  selects binary units. Stdout stops before the first over-budget member
  (exit 8); data already written for earlier members stays on the stream.
  **Extraction is unlimited by default, matching WinRAR 7.30**; pass a positive
  size to opt in to a decompression-bomb guard, or `0` (or omit the switch) to
  leave it unlimited. They apply to `x`/`e` disk output, the `-so` stdout
  stream and `p` (the stdout commands accept the same two switches). A
  per-member cap larger than the total cap is a usage error. Official WinRAR
  has no equivalent switches; its closest option is `-limd<size>` (above),
  which is a cumulative write limit with no default cap and exit code 15.
- `-me<par>` — accepted as a no-op (only WinRAR's `s` parameter exists, and it
  is the separate `-mes` switch). `-mes` skips encrypted members on `x`/`e`/`t`
  instead of failing: members that need a missing password are passed over, an
  all-encrypted selection is `No files to extract` (exit 10), and unencrypted
  members extract/test normally.
- `-log[AFPU]*[=name]` — rar only (UnRAR rejects it, like the official binary):
  writes archive names (`A`), processed member names (`F`), appending with `P`
  and UTF-16LE output with `U` to a log file (default `rarinfo.log`). The log
  must not alias an archive volume or a file just extracted. A log conflict
  can be reported after publication; check the archive before retrying.

- `-e[+]<attr>` — DOS attribute mask over what is added and what `x`/`e`/`t`
  select. `<attr>` is a decimal, octal (`0…`) or hex (`0x…`) number, or the
  letters `D`(directory) `S`(system) `H`(hidden) `A`(archive) `R`(read-only)
  `C`(compressed) `V`(device). `-e+<attr>` keeps only matching items; plain
  `-e<attr>` drops them; the switch is repeatable and both forms combine.
- `-ac` — clear the source's Archive bit after a successful add (Windows; no-op
  elsewhere).
- `-ao` — add only files whose Archive bit is set (Windows; files pass on hosts
  without DOS attributes).
- `-ai` — ignore attributes: an add stores WinRAR's predefined values (`A` for a
  file, `D` for a directory; `0644`/`0755` modes on Unix) instead of the
  source's, and extraction leaves the filesystem's defaults instead of restoring
  the stored ones.

### Behavior notes

**Publication and source deletion.** `a`, `m`, `mf`, `u` and `f` work in a
private directory beside the destination. Allow space for a copy of the
existing set and the rewrite. Comment edits, `-k`, `-t` and archive timestamp
changes run before publication. A failure at those steps leaves the original
set untouched and does not delete inputs. If a comment changes the split
points, the final data and recovery volumes are installed together under the
new numbering. Concurrent readers can still see intermediate renames.

**Interrupted writes.** The next `a`, `m`, `mf`, `u` or `f` for the same
archive recovers a pending transaction before expanding input masks or
choosing between creation and update. A competing writer can cause the
later publication to fail even if the two sets use different numbering.
If recovery reports a conflict, preserve the archive, backups, staging
directory, journal and marker together. Do not delete the journal to force a
retry. Old journals (v1–v3) lack file identities and require manual recovery.
Recursive input scans skip registered private workspaces, including those
left before a journal was written. Check that no writer is active before
manually cleaning up such a directory.

`-log` runs after publication, before source cleanup. A log failure leaves the
published archive in place and skips cleanup. Log files cannot alias the
collected inputs or installed volumes. `-ilog` is best effort and skips a
conflicting path. Source deletion itself is not transactional: a later delete
error does not restore earlier deletions. A missing argument can still yield
partial success (exit 10) for other files.

**Accepted as no-ops** (Windows-only or interactive in WinRAR, like WinRAR's own
parser): `-dh`, `-ieml`, `-ioff`, `-isnd`, `-mlp`. `-os` is a no-op off Windows.
**Rejected with an error** rather than silently ignored, because they would
imply destructive changes: `-dw` (wipe), `-vd` (erase disk). A genuinely unknown
switch is rejected too (exit 7), like WinRAR.

**`-oni`** is wired: on Windows, extraction otherwise corrects WinRAR-hostile
member names instead of refusing them - `:` becomes `_`, a trailing dot/space
becomes `_`, and an exact reserved device name (`aux`, `CON`, `NUL`, `COM1`,
`lpt9`, ...) gets a leading `_`; a device name with an extension (`aux.txt`) is
a plain file and stays. A corrected device name prints WinRAR's
`WARNING: Attempting to correct the invalid file or directory name` on stderr
(`-idq` does not suppress it). `-oni` keeps an exact device name as written (the
OS may still normalize a trailing dot/space). Empty names, absolute paths, `..`
and NUL bytes are always rejected, and link targets still refuse ambiguous
components. A file over a non-empty directory is a create error (exit 9), like
WinRAR.

**An official switch the command has no use for is accepted and ignored**, again
like WinRAR: `rar l -m5` lists, `t -rr10` tests, `x -m5` extracts. WinRAR parses
one global switch set and each command uses its subset; we translate the WinRAR
spelling first and then drop whatever the target command does not declare, so a
switch that is valid for _some_ command is never a usage error for another
(measured against 7.30, where `-m5`/`-o+`/`-kb`/`-c-` on `l` all exit 0). This
is the one deliberate exception to the rule that a switch is never silently
dropped; the switches we refuse on purpose (`-dw`, `-vd`) stay declared where
they apply, so they still reach their refusal.

`-id` notes: every WinRAR `-id` letter is wired. `-idq`/`-inul` silence the
operation display entirely, `-idc` drops the banner, `-idp` the percentages,
`-idn` the member names and `-idd` the closing `Done`/`All OK`; combined
spellings (`-idcdp`) are split before parsing. Progress follows WinRAR's shape:
stdout, in place, CRLF, a member line padded to 73 columns and
backspace-separated percentages every 5% (` 52%`), then `OK` and
`Done`/`All OK`. The line closes only after the member verified, never on its
last input byte (a corrupt member shows its percentages and then the CRC error,
with no `OK`). Percentages track bytes as they stream; RAR 1.3–4 compress a
whole member before writing it, so there a member line shows only its
completion. It is written even when stdout is a pipe, so wrappers that already
parse WinRAR output keep working; `p` and `-so` never emit it because their
stdout is payload, and `-ierr` moves it to stderr. `l`/`lt` never print member
names from `-idn` (they are the listing's payload). `-iver` prints rar-rs's own
version string rather than WinRAR's bare `<version> <arch>`.

### Switch status against WinRAR 7.30

`Rar.txt` in 7.30 lists 93 switch headings. All are accepted. The headings
with reduced or absent behaviour:

| Switch           | Status                                                                                                                              |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `-mlp`           | no-op: large pages need the "Lock pages in memory" privilege and a custom allocator                                                 |
| `-isnd`, `-ieml` | no-op: notification sounds and MAPI mail are GUI/CDE features WinRAR keeps outside the archive                                      |
| `-ioff`          | no-op: powering the machine off is never performed                                                                                  |
| `-dr`            | Windows-only (like WinRAR): `SHFileOperation` moves the archived sources to the Recycle Bin; other targets reject it before writing |
| `-htc`           | no-op: CRC32 is already the default hash (`-htb` selects BLAKE2sp)                                                                  |
| `-oni`           | no-op: our own name policy decides what is representable                                                                            |
| `-me<par>`       | only `s` (`-mes`) exists, exactly like 7.30                                                                                         |

Everything else is wired: `-ac`/`-ai`/`-ao`/`-e`, `-am[s,r]`, `-da`,
`-limd`/`-limm`/`-limt`, `-oh`, `-oi`, `-om`, `-os`, `-ow`, `-ms`, `-ag`, `-as`, `-ed`,
`-ds`, `-mc…`, `-ri`, `-sc`, `-si`, `-oc`, `-vp`, `-qo`, `-tsp`,
`-ts[mcap][+,-,1]`, `i[i|c|h|t]=`, `ch` parameters, and the earlier
progress/`-id` family.

---

## Exit codes

Single source:
[`crates/rar-cli/src/cli/error.rs`](../crates/rar-cli/src/cli/error.rs). Both
binaries print the message and exit with the code from the library's `ErrorCode`
where one is available, so a script can tell a wrong password from a CRC failure
or a locked archive instead of seeing every failure as exit 1.

| Code | Meaning             | Emitted for                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| ---- | ------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 0    | Success             | Also `--help`/`--version`, a command line with no arguments, and non-RAR inputs to `ch`/`rn`/`k`/`rr`/`c`/`rc`/`rv`/`s`/`s-` (they print `ERROR: Bad archive <name>` and leave the file alone)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| 1    | Warning             | Non-fatal complaints: skipped members, an unsafe link target, archive members not found by a pattern that otherwise matched; also `l`/`t` on an archive that ends inside a member (`Unexpected end of archive` on stderr, matching official 6.23/7.30), and `d`/`rn` on such an archive (the rewrite produces a valid file, but the input was cut; official also exits 1). `a`/`u`/`f`/`m` refuse such an archive instead (exit 2) — official appends past the break and exits 1, leaving it truncated, which we do not copy                                    |
| 2    | Fatal error         | Unclassified failure, including `Format`/`InvalidState`/`Unsupported`/`Security`/`Io` (a genuinely missing archive is 10, not 2)                                                                                                                                                                                                                                                                                                                                                                                                                                |
| 3    | CRC / hash mismatch | A member that fails CRC32 or BLAKE2sp verification, including a RAR4 stored payload its header still declares but the file no longer holds (`... - checksum error` with `Unexpected end of archive`); also `rar r` when members were dropped or nothing was produced                                                                                                                                                                                                                                                                                            |
| 4    | Archive locked      | A write attempt on a `-k`-locked archive; editing an existing RAR 1.3/1.4 archive (`a`/`u`/`f`/`d`/`rn`/`k`, including the last two even though 7.30 reports success); also `a`/`u`/`f`/`d` on a volume set that lost a part (`ERROR: Cannot modify volume`); `ch`/`rr`/`cw` edit only the volume they are given and succeed there, like official 6.23/7.30; `k` on an already-locked archive and no-op `u`/`f`/`ch` on a locked archive also exit 4                                                                                                                                                                                                                                                                                                                                  |
| 5    | Write error         | Reserved by the WinRAR table; no current path distinguishes it (see the note below)                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| 6    | Open error          | `d`/`m`/`mf`/`rn` on a read-only archive (`<name> is read-only` + `Cannot open <name>`, WinRAR Windows semantics on all hosts; Linux 7.30 allows `d` to unlink it); `d` on a missing archive (`Program aborted` in 6.23); an archive another program holds open or an ACL denies — for `t`/`l`/`x`/`p`/`d`/`ch`/`rr`/`c` (official 7.30 answers 6 there); `t`/`x`/`p` on a volume set with a missing part (`Cannot find volume <part>` + `<member> - checksum error`, official 6.23/7.30 both 6 while `l` lists what the present volumes carry — its own members when a non-first volume after a missing part is named — and exits 0; `p` streams the bytes the present volumes hold first, all formats) |
| 7    | Bad command line    | Unknown command, unknown switch, a switch missing its value                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| 8    | Not enough memory   | `ErrorCode::LimitExceeded` (an enforced size/catalog/chunk cap)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| 9    | Create error        | `a`/`u`/`f` on a read-only archive (`Cannot create <name>`, official 7.30; `ch`/`c`/`rr` warn `<name> is read-only` and exit 0 without writing; Windows semantics on all hosts — Linux 7.30 rewrites them); extraction could not create a destination: a non-empty directory in the way, a hostile name that cannot be corrected, a parent path held by a file; also `a`/`u`/`f` on an archive they may not open for writing (official 7.30 answers 9 there, where `d`/`ch` answer 6)                                                                                                                                      |
| 10   | No files found      | Missing archive (`ch`/`rn`/`c`/`cw`/`cf`/`k`/`rr`/`r`/`rc`/`rv`/`s`/`s-`), a selector that matched nothing, an extraction/update that wrote nothing because `-f`/`-u` filtered every destination out, `-o-` skipped every existing file/member (`Rar.exe`/`UnRAR.exe` 6.23 and 7.30 all exit 10; also `a`/`u`/`m`), non-RAR inputs without a `.rar` suffix to `t`/`x`/`e`/`p`, or `r` on a non-RAR file                                                                                                                                                                                                                                                                                                                                  |
| 11   | Wrong password      | `ErrorCode::WrongPassword` — RAR5 fails the header MAC; RAR4 cannot tell a wrong password from a damaged header, so both land here                                                                                                                                                                                                                                                                                                                                                                                                                              |
| 12   | Password required   | `ErrorCode::Encrypted` with no `-p`: an encrypted archive/set needs a password before it can be read (official 7.30 exits 12, not 11); also a closed stdin at a password/next-volume prompt                                                                                                                                                                                                                                                                                                                                                                     |
| 13   | Bad archive         | A non-RAR input: `x`/`e`/`t`/`p` on an existing `.rar` path and `a`/`u`/`f`/`m`/`mf`/`d`/`cw` (and our `cf` extension) on any suffix print `ERROR: Bad archive <name>` and exit 13 (official 7.30 exits 13 for `x junk.rar`); read/test/print inputs with any other suffix exit 10 instead                                                                                                                                                                                                                                                                                                   |
| 14   | Delete error        | A `-da`/`-df`/`-dr` source deletion failed                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| 15   | Timeout exceeded    | `--time-limit` (`-limt<sec>`, `rar` only) expired; also `-limd<size>` disk-write limit exceeded (`Disk write limit exceeded. Allowed <size> bytes, current <n> bytes.`) or `-limm<size>` memory usage limit exceeded (`Memory usage limit exceeded. Allowed <size> bytes, current <dict> bytes.`)                                                                                                           |
| 255  | User break          | Cooperative cancellation (Ctrl-C, or an API cancel flag)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |

Codes 5 and 6 are part of WinRAR's documented table
([`error.rs`](../crates/rar-cli/src/cli/error.rs) keeps them for reference, with
`#![allow(dead_code)]`); `d` on a missing archive and extracting a volume set
with a missing part both use 6 today; the 5/8 paths remain the least exercised
part of the parity work.

A corrupt main archive header does not hide the catalog: `l`/`t`/`x` still work,
print `Corrupt header is found` + `Main archive header is corrupt` on stderr and
exit 3.

A corrupt end block is damage too: RAR5 prints `Corrupt header is found` on
stderr and exits 3, RAR4 stays silent and exits 3 (official prints nothing for
that block either), and the member list is still complete because the end
block's body parses. A RAR4 archive that ends with an incomplete trailing
block header (1–6 leftover bytes, e.g. a cut ENDARC header) reports
`Corrupt header is found` on stderr and exits 3 for `l`/`t`/`x`; complete
members still list/extract and `t` counts one error. RAR 1.3/1.4 member data
past the volume end still lists on `l` (exit 0, silent), while `t`/`x`/`p`
report that member's `checksum error` (no `Unexpected end of archive` line,
`t` counts one error) and exit 3; for an unencrypted stored member `p` streams
the readable prefix (and `-kb` keeps it on extraction).

A damaged but readable archive follows the official report:
`l`/`lt`/`lb`/`v`/`t`/`x`/`p` still list, verify and extract every member whose
header CRC failed but whose body parsed, print `Corrupt header is found` (RAR5
only) plus `<name> - the file header is corrupt` on stderr, and exit 3; `t`
counts two extra errors per damaged header, `-inul` still silences both streams
but keeps exit 3. `a`/`u`/`f` refuse to rewrite such an archive
(`Corrupt archive - use 'Repair' command`, exit 3) and leave it untouched, and
`rar r` rebuilds without the damaged member. A member whose payload fails the
CRC check is reported as `<name> - checksum error` on stderr (plus
`Unexpected end of archive` when the file was cut short) with
`Total errors: <n>` on stdout and exit 3, and `-idq` keeps the stderr half. An
extraction whose volume set is missing a part leaves the member line at `100%`
(no `OK`), prints `Cannot find volume <path>` and the member's checksum error on
stderr, `Total errors: 2`, and exits 6. `p` streams the volume-1 prefix first
(the quick catalog is used when the strict one comes back empty), then reports
the same way. A volume cut short _inside_ a RAR5 member is reported as the
member's checksum error plus `Unexpected end of archive` (exit 3) like WinRAR. A
file that ends inside a service record (quick-open information, recovery record,
archive comment, NTFS stream) is named: `l`/`t` print
`Unexpected end of archive` + `Truncated at the service block: <name>` on stderr
and exit 1 (`t` still verifies the members and prints `Total errors: 1`); `x`
extracts nothing, prints the notice once with the opening line and once at the
end, and exits 1. The notice's last line carries no newline, matching the
official tools. `-kb` installs a CRC-failed member in full; Closing the `p`
stdout pipe early (`rar p a.rar | head`) ends the run with exit 0 and no
diagnostic, like the official tool. A _truncated_ stored member is a known
deviation — the library rejects the declared packed length before decoding, so
the file lands empty where WinRAR keeps the readable prefix.

Two deliberate divergences from the official tools, both about `rar r`:

- **The exit code follows the result, not the container.** Dropped members or no
  output at all gives 3; a full salvage gives 0. Official `Rar` forks this by
  container — a corrupt RAR5 header exits 3 while a corrupt legacy header exits
  0, and RAR 1.3/1.4 report 0 even though they produce nothing. Same "data was
  lost" fact, different signal; we do not copy it.
- **`fixed.<name>` is not written when nothing was repaired.** A repair that
  cannot proceed leaves no artifact.

---

## `unrar` — extract, list, test, print

### Usage

```
unrar <command> [-p<password>] [--dest <path>] archive[.rar] [names...]
```

The destination directory is set with `--dest <path>` (default `.`); every
`names...` argument is a **member selector**: a non-mask name must match the
full stored path or name a directory (selecting its subtree), while `*`/`?`
masks match the basename when the mask has no path separator and the full stored
path when it has one (a `*` that starts a mask segment also crosses separators,
so `src\*b.txt` finds `src/d/sub/b.txt`). A name matching nothing is a hard
error, never a silent dump into a `<name>/` folder.

### Commands

| Command                         | Action                                                                       |
| ------------------------------- | ---------------------------------------------------------------------------- |
| `x`                             | Extract with full paths                                                      |
| `e`                             | Extract without paths (flat)                                                 |
| `l`                             | List contents                                                                |
| `t`                             | Test integrity                                                               |
| `p`                             | Print a member to stdout                                                     |
| `v` / `lb` / `lt` / `vb` / `vt` | Verbose list / list bare / list technical / verbose bare / verbose technical |

`unrar` accepts the same password/path/time switches as `rar` where they apply
(e.g. `-p<password>`, `-o±`, `-y`, `-kb`), plus `-limd<size>`, `-limm<size>`
and rar-rs's
`--max-unpacked` / `--max-total-unpacked` on `x`/`e`/`p` (see _Paths, time &
_misc_ above).

---

## Examples

```bash
# Create a 5-level archive
rar a -m5 backup.rar src/ notes.txt

# Force RAR7 members and a 1 GiB dictionary
rar a -ma7 -md1g backup.rar bigfile.bin

# Multi-volume, 100 MB per volume, with recovery volumes
rar a -v100m -rv10% backup.part1.rar data/
rar rv backup.part1.rar          # (re)create .rev volumes
rar rc backup.part1.rar          # rebuild a missing volume from .rev

# Delete / rename without rebuilding
rar d backup.rar old.log
rar rn backup.rar old.txt new.txt

# Encrypt (file-level and header-level)
rar a -pSecret secret.rar docs/
rar a -hpSecret secret.rar docs/

# Recovery record + repair
rar rr backup.rar 10                # or: rar a -rr10 backup.rar data/
rar r backup.rar                 # streaming repair

# SFX
rar s backup.rar                 # make self-extracting
rar s- backup.rar                # strip the SFX module

# Inspect
rar l  backup.rar
rar lt backup.rar                # technical list
rar i"TODO" backup.rar           # find a string
unrar x --dest out/ backup.rar   # extract all
unrar x --dest out/ backup.rar a.txt  # extract only a.txt
unrar t backup.rar               # test
```

## A note on `rar d`

`rar d` removes members without recompressing the rest: kept file blocks
(header + compressed payload) are copied byte-for-byte, so the operation scales
with the archive size — not with the remaining data. RAR5 solid archives
recompress only the chain affected by the deletion. Solid RAR4 archives are
fully repacked (decode → re-encode), matching WinRAR 7.21+. Inline recovery
records are rebuilt (one per volume for a volume set) and the quick-open record
is dropped.
