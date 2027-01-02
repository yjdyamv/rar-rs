# Command-line reference

Use `rar` to write, edit and repair archives. Both `rar` and `unrar` can list, test, extract and print members. `rar-sfx` is the console [self-extractor](#self-extracting-archives).

```text
rar   COMMAND [SWITCHES] ARCHIVE [FILES...]
unrar COMMAND [SWITCHES] ARCHIVE [MEMBERS...]
```

Use `rar --help` or `unrar --help` for the command list and options. WinRAR's short command names (`a`, `x`, `t`, …) and switch spellings (`-df`, `-idq`, …) are displayed; the English names (`create`, `extract`, …) and long options remain accepted as aliases. The compatibility target is the RAR/UnRAR 7.30 console tools, not the WinRAR GUI. See [format support](CAPABILITIES.md) and [differences](#compatibility-notes).

## Examples

| Task | Command |
| --- | --- |
| Create a compressed archive | `rar a -m5 backup.rar src/ notes.txt` |
| Add missing files and replace older copies | `rar u backup.rar src/` |
| List names across all parts | `unrar lb -v set.part1.rar` |
| Verify before extracting | `unrar t backup.rar` |
| Extract selected members | `unrar x -o- --dest out/ backup.rar 'src/*.rs'` |
| Print one file without messages | `unrar p -inul backup.rar notes.txt` |
| Prompt for a password and hide names | `rar a -hp private.rar src/` |
| Create 100 MiB parts and 10% recovery volumes | `rar a -v100m -rv10% set.rar data/` |
| Rename a member | `rar rn backup.rar notes.txt readme.txt` |
| Find text | `rar i=TODO backup.rar` |

**Before scripting:** [selection](#selection) · [updates and deletion](#writing-and-updating) · [resource limits](#resource-limits) · [recovery](#volumes-and-recovery) · [exit codes](#exit-codes). Quote masks so the shell does not expand them first.

## Selection

- **Archives.** `rar a backup notes.txt` creates `backup.rar`. An existing extensionless regular file can be opened literally. Read commands also look for a first volume. A mask such as `'set.part*.rar'` extracts a set once, not once per part.
- **No file arguments.** `a`, `u`, `f`, `m` and `mf` default to the current directory's top-level files, including hidden and extensionless files. **`rar d archive.rar` without selectors deletes every member and removes the archive.**
- **Members.** A literal name selects its full stored path or a directory subtree. A mask without a separator matches basenames. A mask with `/` or `\` matches stored paths; a leading `*` in a segment can cross separators. `*.*` also matches extensionless names. Use `--` before literal names starting with `-`.
- **Lists.** `@files.lst` reads one name per line; `@` reads stdin. Blank lines and `//` comments are ignored. `-@` disables list processing and `-@+` restores it. UTF-16 is detected by BOM; otherwise UTF-8 is tried before Latin-1. See [`-sc`](#messages-and-logs).
- **Stream input.** `-si<name>` on a write command archives only stdin, ignoring other file arguments. The label is never deleted as a disk path. Do not combine it with `-as`, bare `-z` or stdin mask lists. On `x`, `e` and `t`, `-si` spools an entire archive from stdin; the archive argument is a label.

| Switch | Selection rule |
| --- | --- |
| `-r`, `-r0`, `-r-` | Recurse, recurse for wildcard arguments only, or disable recursion |
| `-n<mask>`, `-x<mask>` | Include or exclude files and directory records. Use `-n@list`, `-x@list` or bare `-n@`/`-x@` for stdin. An empty stdin include list is an error on writes. |
| `-ed`, `-ed1` | Omit all directory records or only empty directories |
| `-sl<size>`, `-sm<size>` | Smaller or larger than the given size; no suffix means bytes |
| `-e<attr>`, `-e+<attr>` | Exclude or require DOS attributes. Use `DSHARCV` letters or decimal, octal (`0…`) or hex (`0x…`) masks. |
| `-ta`, `-tb` | At or after, or strictly before a date, e.g. `-ta20250101` |
| `-tn`, `-to` | Newer or older than a relative time, e.g. `-tn30d` |
| `-ep`, `-ep1` | Drop paths, or drop the command-line base directory |
| `-ep2`, `-ep3`, `-ep4<path>` | Store expanded paths without or with drive information, or strip a specified prefix |
| `-ap<path>`, `-cl`, `-cu` | Add an archive prefix, lowercase or uppercase names |

Time filters accept `m`, `c`, `a` for modification, creation and access time. A later filter for the same kind overrides the earlier value. Regular conditions must all hold; conditions with modifier `o` form one OR group (`-tnco30d -tnmo1d`).

## Listing and searching

| Command | Output |
| --- | --- |
| `l`, `v` | Standard table, or verbose table including packed size and checksum |
| `lb`, `vb` | Bare names |
| `lt`, `vt` | Technical details per member |
| `i=TEXT`, `ic=TEXT` | Text search, case insensitive or sensitive (`rar` only) |
| `ih=HEX`, `it=TEXT` | Hex search or text search including UTF-16 (`rar` only) |

Listings show the opened volume by default. Add bare `-v` to continue through the remaining volumes. `rar lt`/`vt` include NTFS streams. `lta`/`vta` include streams and the end marker in both tools; `rar la`/`va`/`lba`/`vba` add `STM:name` rows. A listing with no matches can succeed with an empty table. Use `t`, not `l`, to test integrity.

## Extraction and testing

| Command | Action |
| --- | --- |
| `t` | Test contents without extracting; also check hard-link and file-copy references |
| `x`, `e` | Extract with paths or flatten to basenames |
| `p`, `x -so`, `e -so` | Stream payloads to stdout; always check the final status |

Set `--dest out/` or `-opout/` explicitly. Otherwise the last argument is a destination if it ends in a separator or names an existing directory. The default is `.`. `-ad` adds an archive subdirectory; `-ad1` and `-ad2` start beside each archive, with or without a subdirectory.

- **Existing files:** `-o+` overwrites, `-o-` skips and `-or` renames. Default `-o` prompts on a console; unattended extraction normally skips. `-y` assumes yes. `rar -idq` also assumes yes; `unrar -idq` does not. Specify an overwrite policy in scripts.
- **Updates:** `-f` extracts newer copies of existing files only. `-u` also extracts missing files. `-mes` skips encrypted members that need a password.
- **Links:** `-ol-` skips links. Unsafe targets are normally skipped with a warning; **`-ola` disables link-target checks**. Do not use it on untrusted input.
- **Damage:** `-kb` keeps broken output. An incomplete payload may already have reached stdout when `p` reports an error. Never treat those bytes as verified.
- **Deletion:** `-da` removes only confirmed archive and recovery volumes. A partial or skipped extraction, an unselected directory, or no file or link written prevents cleanup. The CLI checks actual destinations and archive identities before deleting. Mixed legacy numbering can be readable but ineligible for cleanup.

### Resource limits

| Switch | Scope | Default | Exit on limit |
| --- | --- | --- | --- |
| `-mdx<size>` | Decompression dictionary; no unit means GiB | 4 GiB | 8 for a size limit |
| `-limm<size>` | Allocated decode window for `x`, `e`, `p`, `t` | Unlimited | 15 |
| `-limd<size>` | Cumulative disk or stdout bytes for `x`, `e`, `p` | Unlimited | 15 |
| `-limt<seconds>` | Elapsed time (`rar` only) | Unlimited | 15 |
| `--max-unpacked <size>` | Declared output per member for extraction and stdout | Unlimited | 8 |
| `--max-total-unpacked <size>` | Total output for extraction and stdout | Unlimited | 8 |

For `-limm` and `-limd`, attach the value directly. No suffix means bytes, `k/m/g/t` are binary, `K/M/G/T` decimal; fractions work. Zero or an empty value clears the limit. The two long options use bytes or binary suffixes; zero disables them. A per-member cap cannot exceed an active total cap.

`-limm` is **not** a process memory limit. STORE needs no dictionary. A 6 MiB RAR7 dictionary needs an 8 MiB window. This check precedes the output charge. Skips, directories and refused links do not count against `-limd`; earlier output remains when the next member is refused.

## Writing and updating

| Command | Action |
| --- | --- |
| `a` | Create or add, replacing matching names |
| `u`, `a -u` | Replace older members and add missing names; create if missing |
| `f`, `a -f` | Replace older members only; do not create a missing archive |
| `m`, `mf` | Add and remove archived sources. `mf` leaves directories on disk. |
| `d` | Delete matching members, including a selected directory's subtree |
| `rn` | Rename one or more `old new` pairs; missing names are skipped |
| `ch` | Change name case, comment, recovery record, archive time or origin; not a format or encryption converter |
| `k` | Lock against further edits; `-k` locks the result of a write |
| `c`, `cw` | Set the archive comment from stdin or `-z<file>`; write it to stdout or a named file |
| `cf` | Set or clear a member comment (RAR 1.5–4.x extension) |

- **Matching.** Size and time filters run before matching. Transformed names consume existing occurrences in order, even when `-o-` or the timestamp skips a pair. `u` adds unmatched sources; `f` leaves them alone. If everything is up to date, `u` and `f` can return **10** without changing the archive. Unsupported legacy reordering fails rather than changing extraction order.
- **Synchronization.** `-as` removes members not in the selected input. `-as -o-` preserves skipped matches and their sources. Do not use `-as` for an incremental add.
- **History.** `-ver` keeps replaced members; `-verN` limits history. The oldest is `;1`. Ordinary updates match the current member, not history. Ambiguous rotations are refused. Extract with `-ver` for all versions, `-verN` for version N under its plain name, or select `name;N` explicitly.
- **Comments.** `-z<file>` supplies a comment; bare `-z` reads stdin. `-c-` suppresses comment display. Header-encrypted comments need a password.

### Compression and format

| Switch | Meaning |
| --- | --- |
| `-ma5`, `-ma7` | Default RAR5 (automatic RAR7 for effective dictionaries above 4 GiB), or force RAR7 |
| `-ma4`, `-ma2`, `-ma15` | Write RAR 3.x/4.x, 2.x or 1.5 |
| `-ma13`, `-ma14` | DOS-era RAR 1.3/1.4; create and read only, old numbering |
| `-m0` … `-m5` | STORE through best compression; `-ms<list>` stores selected file types |
| `-md<size>` | Dictionary in MiB by default. Binary suffixes, fractional part discarded. RAR4 uses 64 KiB–4 MiB. On read commands this can raise the dictionary cap. |
| `-mt<N>` | Request worker threads, subject to host capacity |
| `-s`, `-s-`, `-ds` | Enable or disable solid compression; `-ds` keeps input order instead of extension sorting |
| `-sd`, `-sv`, `-se` | Continuous solid history, reset by volume or extension (`-s=d`, `-s=v`, `-s=e`). No volume reset on RAR4; neither reset on RAR 1.3–2.x. |
| `-mc-`, `-mcd±`, `-mce±` | Disable filters, or control delta and x86. `-mcd<N>+` forces 1–31 channels. |
| `-qo`, `-qo+`, `-qo-` | Automatic quick-open record, force or disable. Automatic mode checks each volume separately (data run over 4096 bytes). Request `-qo` or `-qo+` explicitly with encrypted headers. |

Existing archives keep their container, even if every old member is replaced. `-m`, `-md` and `-htb` apply to incoming members. An edit can recompress an affected solid chain or rebuild an entire legacy set. Allow disk space for the staged output.

### Encryption and integrity

- `-p` prompts for a password. `-hp` also hides names on supported formats, reusing a supplied password or prompting. `-p-` clears the password. Avoid literal passwords in command lines and logs.
- **Supply the output password on every update.** `-p` protects new and replaced files, not untouched plaintext. Without it, replacing an independently encrypted RAR5 member can write plaintext. To upgrade visible headers with `-hp`, replace all members or create a new archive. Partial upgrades fail before publication.
- Outside `a`, `u`, `f`, `m` and `mf`, `-hp` supplies a read credential like `-p`; it does not convert an archive. The last explicit value wins.
- `-htc` uses CRC32 by default; `-htb` selects BLAKE2sp for RAR5/7. `-t` verifies the staged result before publication.

### Links, attributes and time

| Switch | Meaning |
| --- | --- |
| `-ol`, `-oh` | Store symbolic links or junctions as links; store hard-link groups as data plus references |
| `-oi[0-4][:minsize]` | Detect identical files (default minimum 64 KiB). `-oi1` stores later copies as references to the first file, `-oi2` also reports groups, `-oi3`/`-oi4` report without writing. |
| `-os`, `-ow` | NTFS streams on Windows; owner information where supported |
| `-om`, `-om1`, `-om-` | Propagate Mark of the Web zone, all fields, or disable on Windows; optional `=ext;ext` filter |
| `-ai`, `-ao`, `-ac` | Ignore attributes; select by Archive bit or clear it after success (last two Windows only) |
| `-tsm`, `-tsc`, `-tsa`, `-tsp` | Store modification, creation or access time; preserve source access time on disk |
| `-tl`, `-tk[date]` | Set archive time to newest member, or keep/set the local time |
| `-ag[fmt]` | Generate the archive name from local time |
| `-ams`, `-am`, `ch -amr` | Store or restore original name and time. Each volume stores its own name. Appending without `-ams` drops the record. |

RAR5 hard links and copies need an unambiguous earlier payload. Renames update references. Removing the target alone fails. Symbolic link text is not rewritten.

Time kinds add to defaults. `-tsm-` removes modification time, `-tsm1c1p` selects seconds and preserves source access time. `-ts-` omits the RAR5 time field; legacy headers always contain DOS time.

### Publication and cleanup

`a`, `u`, `f`, `m` and `mf` stage output beside the destination. Comments, locking, archive times and `-t` run before installation. Data and recovery volumes are committed together, but concurrent readers can observe intermediate renames. A failed `-log` after publication leaves the archive in place and skips source deletion.

`-df` removes archived files and emptied source directories. `-dr` moves files to the Windows Recycle Bin and leaves directories; other hosts reject it. Move and delete modes compare the selected bytes with decoded staged members and recheck sources and installed volumes. **Deletions are not atomic as a group.** Do not change these paths concurrently.

After interruption, the next write to that archive attempts recovery before selecting inputs. On conflict keep the archive, backups, private directory, journal and marker together. Do not delete the journal to force a retry. Journals v1–v3 lack identities and need manual recovery. Recursive selection skips registered workspaces; check for active writers before cleaning them up.

## Volumes and recovery

| Task | Example | Result |
| --- | --- | --- |
| Split and add inline recovery | `rar a -v100m -rr3% set.rar src/` | Each data volume gets its own recovery record (RR) |
| Add or replace an RR | `rar rr backup.rar 10%` | Protect data within the archive |
| Repair | `rar r backup.rar` | Repair with RR or attempt reconstruction |
| Generate recovery volumes | `rar rv3 set.part1.rar` | Three external `.rev` files, subject to format limits |
| Rebuild missing parts | `rar rc set.part1.rar` | Reconstruct from sufficient matching `.rev` files |

- **Size.** `-v100` means 100,000 bytes, `-v100b` means 100 bytes, `-v1.5m` means 1.5 MiB, `-v100M` means 100 MB. Bare `-v` on a write assumes a fixed disk. `-vn` selects old RAR4 `.rar`/`.r00` names. `-vp` prompts between volumes on a console during creation.
- **Updates.** `-v` does not resize an existing archive. A rebuild uses the nonfinal part lengths in order, repeating the last known limit. A short tail is not a size limit. A single part does not record the original capacity.
- **Inline records.** `-rr` defaults to 3%. `-rr20%` sets a percentage; `-rr20` means legacy parity sectors on RAR4 and percent on RAR5. A trailing `rr archive.rar 20` always means percent. `-rr0` or `-rr-` removes protection on writes. Otherwise existing strength is inherited. `ch -rr` alone can modify only the opened part, making it larger.
- **External volumes.** `-rv` defaults to 10%. `-rvN` selects a count, `-rvN%` a percentage rounded up, capped at ten times the data volume count and by format limits. `-rv0`, `-rv0%` or `-rv-` removes recovery volumes on writes. Omit `-rv` to retain the confirmed **count**, not a percentage. A single part needs none.
- **Legacy restrictions.** For `.rev` creation use `-ma4`, visible headers, equal nonfinal lengths and a final part no larger than the others. Choose RAR5/7 for unequal sizes.
- **Salvage.** `r` may produce `rebuilt.<name>` without an RR. A copied encrypted block is not proof of verified plaintext. Rewriting as STORE refuses encrypted input rather than exposing plaintext. Lost members or no salvage output result in 3. RAR 1.3/1.4 cannot be repaired with `r`.

## Self-extracting archives

`rar a -sfx app.rar src/` creates an SFX. Use `rar s app.rar` to add a module or `rar s- app.sfx` to remove it. `-sfx<module>` or `s<module>` selects a stub. Otherwise `RAR_SFX_STUB` can override the bundled `rar-sfx` beside `rar`; an official console stub is a fallback.

Only part one carries the executable (`.exe` on Windows, `.sfx` on Linux). It counts toward the volume size and is covered by `.rev`; a rebuilt first part may have a `.rar` suffix. Legacy split SFX requires part numbering and, with recovery volumes, room for the module plus 512 bytes. Updating or appending to an existing split SFX is unsupported.

The bundled stub accepts `-x` (default), `-t`, `-v`, `-?`, password and overwrite switches. Without an appended archive it prints usage.

## Messages and logs

| Switch | Meaning |
| --- | --- |
| `-idq`, `--quiet` | Suppress informational output but keep errors |
| `-inul`, `--silent` | Suppress messages including errors, not payload or exit status |
| `-idc`, `-idp`, `-idn`, `-idd` | Hide banner, percentages, member names in progress, or the closing line; combine as `-idcdp` |
| `-ierr`, `-ilog` | Send messages to stderr or write an error log |
| `-log[AFPU][=name]` | `rar` activity log: archive names, file names, append, UTF-16LE. Default `rarinfo.log`. Avoid aliases of inputs and outputs. |
| `-sc<charset>[GLCR]` | `U` UTF-16, `F` UTF-8, `A` ANSI, `O` OEM. Target logs, lists, comments or redirected messages (last one Windows only). |
| `-w<path>`, `--work-dir <path>` | Temporary work location, not the destination |
| `-iver`, `-?` | Show version or help |

## Compatibility notes

- Recognized but irrelevant switches can be ignored, e.g. `rar l -m5`. Unknown switches and destructive `-dw`/`-vd` are rejected.
- `-dh`, `-ieml`, `-ioff`, `-isnd`, `-mlp` are accepted without effect. `-mcl` and `-mcx` do not switch matching algorithms. On Windows `-ri<P>[:<S>]` requests priority 0–15; the optional delay is validated but not applied.
- `-oni` controls Windows name correction, not traversal or link-target checks. A corrected filename may differ from the stored one.
- `-ma7`, older writers, `cf` and the two long output limits extend the official 7.30 command set. See [intentional differences](pitfalls/intentional-differences.md).

## Exit codes

Use the [process status](../crates/rar-cli/src/cli/error.rs), not translated messages. An error does not imply no output was written.

| Code | Meaning |
| --- | --- |
| 0 | Success. An empty listing or a search with no matches also succeeds. |
| 1 | Warning, such as an unsafe link skipped or a truncated service block |
| 2 | Fatal error, including unsupported combinations or unclassified I/O failures |
| 3 | CRC, hash or header damage; incomplete salvage |
| 4 | Locked archive or prohibited edit, including RAR 1.3/1.4 |
| 5 | Reserved write error |
| 6 | Cannot open a file or find a required volume |
| 7 | Bad command or switch |
| 8 | Library resource cap, including the long output limits |
| 9 | Cannot create the archive or extraction destination |
| 10 | No files selected or written; can also indicate a missing archive |
| 11 | Wrong password; damaged legacy encrypted headers can look identical |
| 12 | Password required or prompt closed |
| 13 | Bad archive, e.g. `unrar t junk.rar` on non-RAR data |
| 14 | Source or archive cleanup failed |
| 15 | `-limt`, `-limd` or `-limm` exceeded |
| 255 | User cancellation |

For a missing part, listing can still show available entries; `t`, `x` and `p` can fail with 6. A damaged but parseable header can still yield a listing or output with status 3. A non-RAR input with a suffix other than `.rar` can give 10 on read commands. Some metadata commands report a bad archive without a failing status; check the expected change before deleting an original.
