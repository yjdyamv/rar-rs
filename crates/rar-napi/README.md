# rar-rs for Node.js

[`@yjdyamv/rar-rs`](https://www.npmjs.com/package/@yjdyamv/rar-rs) is the
Node.js binding for **rar-rs**: it creates, reads, extracts, tests, modifies and
repairs **RAR5/RAR7** archives and legacy **RAR 1.3–4.x** archives with **no
external `rar`/`unrar` binary**. It is a [napi-rs](https://napi.rs) addon: a
native `.node` on every supported platform, plus a WebAssembly (WASI) build for
bundlers.

> Package README. Full library and CLI documentation lives in the repository
> [README](../../README.md).

## Install

```sh
npm install @yjdyamv/rar-rs
```

- Native addons support Node.js **>= 18**. For WASI or browser bundles, keep
  optional dependencies enabled (`npm install --include=optional`) and use
  a Node.js version supported by `@napi-rs/wasm-runtime` (CI uses Node 24).
  `--omit=optional` installs the native bindings without the WASI runtime.
- One package ships every platform binary (~14 MB) plus the WASI build. The
  generated loader picks the matching `.node`; bundlers reach the `.wasm`
  through `browser.js`.

## Quick start

```js
import {
  createArchive, listEntries, listEntriesDetailed, readMember,
  extractMember, extractArchive, testArchive, verifyArchive,
} from '@yjdyamv/rar-rs'
// CommonJS: const rar = require('@yjdyamv/rar-rs')

// Create an archive from files on disk and from in-memory bytes.
const { files } = await createArchive({
  outPath: 'out.rar',
  level: 5,
  entries: [
    { kind: 'file', path: 'src/index.ts' },                  // stored name = basename
    { kind: 'file', path: 'src/lib.ts', name: 'lib/index.ts' },
    { kind: 'bytes', name: 'hello.txt', data: Buffer.from('hi') },
    { kind: 'dir', path: 'empty' },
  ],
})

// List in archive order: bare names, or full metadata.
const names = await listEntries('out.rar')
const info = await listEntriesDetailed('out.rar')

// Read one member into memory (bounded by the 4 GiB per-member read limit)…
const buf = await readMember('out.rar', 'hello.txt')
// …or stream it to disk.
const written = await extractMember('out.rar', 'hello.txt', 'dest')

// Extract everything. With `collectErrors` the call resolves and names the
// members it could not extract instead of throwing on the first one.
const report = await extractArchive('out.rar', { destPath: 'dest', collectErrors: true })
// report.written / .skipped / .refused / .corrected / .failures

// Use testArchive for counts only, or verifyArchive for member details.
const [checked, failed] = await testArchive('out.rar')
const verification = await verifyArchive('out.rar')
for (const { index, name, code } of verification.failures) {
  console.error(index, name, code)
}
```

## Errors

Every rejected call throws a `RarError`. Branch on **`error.rarCode`** (the
stable category) rather than the message, which may change:

```js
import { isRarError, isCancellationError, RAR_ERROR_CODES } from '@yjdyamv/rar-rs'

try {
  await extractArchive('a.rar', { destPath: 'out', password: 'wrong' })
} catch (err) {
  if (isCancellationError(err)) return                 // aborted via AbortSignal
  if (isRarError(err) && err.rarCode === 'wrong_password') return retry()
  if (isRarError(err) && err.rarCode === 'format') return reportCorrupt(err)
  throw err
}
```

- `err.rarCode` — one of `RAR_ERROR_CODES`: `'format'`, `'invalid_state'`,
  `'invalid_option'`, `'crc_mismatch'`, `'hash_mismatch'`, `'encrypted'`,
  `'unsupported'`, `'security'`, `'limit_exceeded'`, `'member_not_found'`,
  `'ambiguous_member'`, `'stale_entry_id'`, `'archive_locked'`, `'cancelled'`,
  `'wrong_password'`, `'create'`, `'no_recovery_record'`, `'missing_volume'`,
  `'io'`, `'internal'`.
- `err.code` — the raw N-API status string (`'InvalidArg'`, `'GenericFailure'`,
  `'Cancelled'`), kept for code that checked it before.
- `isRarError` works across multiple loaded copies of the module (it checks
  `rarCode`, not only the class).

## Progress and cancellation

Long-running calls take an optional `onProgress` callback and an `AbortSignal`:

```js
const ac = new AbortController()
await createArchive(opts, ({ done, total }) => {
  // `done`/`total` are bytes; `total` is 0 when it cannot be known up front.
}, ac.signal)
// elsewhere: ac.abort() — the call rejects with a cancellation error.
```

Use `(event) => …` for new code. Only callbacks with `onProgress.length >= 2`
at runtime receive the legacy `(null, event)` arguments. JavaScript stops
counting parameters at the first default and excludes rest parameters. For
example, `(err, event = {}) => …` and `(...args) => …` both receive just the
event. Wrappers and build tools can also change `length`.

To migrate, drop the unused `err` parameter or pass
`event => oldHandler(null, event)` if you cannot change the handler. Operation
errors reject the promise in either case.

`extractMember` takes a `signal` but no progress callback (a single member
either lands or fails); use `extractArchive` when you need progress.

## API

| Function                                                      | Returns                                                                      |
| ------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| `createArchive(opts, onProgress?, signal?)`                   | `{ files: string[] }` — every file produced (the whole set for multi-volume) |
| `appendEntries(opts, onProgress?, signal?)`                   | `{ files: string[] }` — single-volume archives only                          |
| `listEntries(path, password?)`                                | `string[]` — names in archive order                                          |
| `listEntriesDetailed(path, password?)`                        | `EntryInfo[]`                                                                |
| `listEntriesQuick(path, password?)`                           | `EntryInfo[]` — uses the quick-open record when present                      |
| `readMember(path, name, password?)`                           | `Buffer` — uncompressed bytes of one member                                  |
| `extractMember(path, name, destDir, password?, signal?, opts?)` | `string` — resolved output path                                            |
| `extractArchive(path, opts, onProgress?, signal?)`            | `ExtractionResult`                                                           |
| `testArchive(path, password?)`                                | `[checked, failed]`                                                          |
| `verifyArchive(path, password?)`                              | `VerificationReport` — `{ checked, passed, failed, failures }`               |
| `deleteEntries(path, names, password?, onProgress?, signal?)` | `number` deleted                                                             |
| `renameEntries(path, renames, password?, signal?)`            | `number` renamed                                                             |
| `setComment(path, comment?, password?)`                       | `void` — `null`/`undefined` clears it                                        |
| `setMemberComment(path, member, comment?, password?)`         | `void` — RAR 1.5–4.x only                                                    |
| `setRecovery(path, percent, password?)`                       | `void` — inline recovery record, 0–100                                       |
| `lockArchive(path, password?)`                                | `void` — refuses further modification                                        |
| `repairArchive(input, output, onProgress?, signal?)`          | `boolean` — `false` when already intact (nothing written)                    |
| `rebuildMissingVolumes(firstVolume, onProgress?, signal?)`    | `string[]` — `.rev`-rebuilt volumes, in order                                |

### Integrity checks and deletion

`testArchive` returns `[checked, failed]`. `verifyArchive` runs the same check
and returns `{ checked, passed, failed, failures }`. Both count non-directory
members only (`checked = passed + failed`). Member failures resolve as part of
the result; archive-level errors reject the promise with a `RarError`.

`failures` contains one `{ index, name, code }` per failed member in archive
order, or `[]` on success. `index` is the zero-based position in the full
`listEntries` result, including directories, so duplicate names are unambiguous.
`name` is the stored member name. `code` is a stable `RarErrorCode` such as
`'crc_mismatch'`, like `err.rarCode` rather than the N-API status `err.code`.

`deleteEntries` supports multi-volume archives and may rebuild the archive or
volume set. Repeated names select successive matches in archive order. A
missing match or a locked archive rejects the call. **Deleting every member
removes the archive itself**, including the data and `.rev` recovery volumes
of a multi-volume set.

### Entries (`EntryInput`)

- `{ kind: 'file', path, name? }` — `name` defaults to the basename.
- `{ kind: 'dir', path, name? }` — an explicit directory entry.
- `{ kind: 'bytes', name, data }` — in-memory payload; `name` is required.
- `{ kind: 'redirect', name, redirType, target }` — link entry with no data;
  `redirType` is `1` Unix symlink, `2` Windows symlink, `3` Windows junction,
  `4` hardlink, `5` file copy. RAR5/RAR7 only.

### `CreateArchiveOptions` (highlights)

- `outPath`, `entries`, `level` (0–5, default 3).
- `format` — `'rar5'` (default), `'rar7'`, `'rar4'`, `'rar2'`, `'rar15'`,
  `'rar13'`. RAR5-only options are rejected for legacy formats; `'rar13'` also
  rejects header encryption and recovery records/volumes.
- `password`, `encryptHeaders` — AES-256 file/header encryption.
- `dictSize` — `-md` style (`'128k'`, `'1m'`, `'6m'`, or bytes).
- `solid`, `solidReset` — `'continuous'` | `'volume'` | `'extension'`.
- `volumeSize`, `oldNumbering` — multi-volume sets.
- `recoveryPercent` | `recoverySectors`, `recoveryVolumeCount` |
  `recoveryVolumesPercent` — inline recovery records and `.rev` volumes.
- `quickOpen`, `blake2`, `threads`, `maxTotalBytes`.
- Timestamps: `saveCtime`, `saveAtime`, `saveMtime`, `timePrecisionSeconds`;
  Unix `saveOwner`; Windows `saveStreams` (NTFS alternate data streams).

### `ExtractArchiveOptions` (highlights)

- `destPath` (required), `password`.
- `flat` — basenames only; `autoRename` — `name(1).ext` on collision;
  `skipExisting` / `freshen` / `update` — `-o-` / `-f` / `-u` semantics.
- Limits: `maxDictSize` (default 4 GiB), `maxMetadataBytes` (default 64 MiB),
  `maxUnpackedBytes` (default 4 GiB), `maxTotalUnpackedBytes` (default 32 GiB);
  pass 0 to remove a cap for a trusted archive; `threads`.
- `extractMember` takes the same `maxUnpackedBytes` / `maxTotalUnpackedBytes`
  limits through its optional trailing options object.
- `keepBroken`, `setCreationTime`, `setAccessTime`.
- Links/names: `skipLinks`, `allowUnsafeLinks`, `allowIncompatibleNames`,
  `fileVersionSuffix`.
- `collectErrors` — resolve with failures instead of throwing on the first one
  (cancellation always rejects).

### `EntryInfo`

`name`, `size`, `packedSize`, `method`, `isDir`, `mtime`, `mtimeNs`, `crc32`,
`ctime`, `ctimeNs`, `atime`, `atimeNs`, `hostOs`, `attributes`, `compVersion`,
`version`, `dictSizeBytes`, `comment`, `solid`. Sizes and whole seconds are JS
numbers (bytes / Unix seconds; exact up to 2^53), while the `*Ns` fields carry
the exact nanosecond component when stored; optional fields are `undefined`
when the header does not record them.

## Passwords

Every entry point takes `password` as a plain JS string. At the async boundary
the binding copies it into a self-wiping buffer (`rar_rs::Password`) and zeroes
that copy when the task finishes. JS strings cannot be erased (immutable and
GC-managed), nor can values that reach the process through `ps`; treat the
JS-side copy as out of reach and keep it out of logs and heap snapshots.

Use `encryptHeaders: true` to also hide member names (`-hp` in the CLI, not a
stronger cipher), and `kdfStrength: 15..=24` on create to raise the
offline-guessing cost above WinRAR's default of 15.

## Platforms

Native targets: `x86_64`/`i686`/`aarch64` Windows (MSVC), `x86_64`/`aarch64`
macOS, and `x86_64`/`aarch64`/`armv7` Linux (glibc and musl), plus
`wasm32-wasip1-threads`. `napi.targets` in `package.json` is the single source
of truth.

On Windows a **MSVC** target is required (Node is MSVC-built); a GNU-default
host should build with `--target x86_64-pc-windows-msvc` — see
[docs/testing.md](../../docs/testing.md).

## Building from source

```sh
npm install
npm run build         # native .node + binding.js/binding.d.ts (release)
npm run build:debug   # unoptimized
npm run build:wasi    # the WASI build
npm test              # node --test __test__/*.test.mjs
npm run typecheck     # tsc --noEmit (checks rar-rs.d.ts against the API)
```

`binding.js`/`binding.d.ts`/`*.node` are gitignored build artifacts;
`rar-rs.js`/`rar-rs.d.ts` are the hand-written public surface and must not be
generated. Keep `RarErrorCode` (`rar-rs.d.ts`), `RAR_ERROR_CODES` (`rar-rs.js`)
and `STABLE_CODES` (`src/error.rs`) in sync.

Publishing is done by CI (`scripts/ci/release/publish-npm.sh`), which stages the
package from the release payload; this file is its npm README (the repository
root README is only the fallback when it is absent).

## License

`BSD-2-Clause`. See `LICENSE`, `NOTICE` and `THIRD_PARTY_LICENSES.md` in this
directory.
