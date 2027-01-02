# rar-rs for Node.js

Create, browse, extract, and verify **RAR5/RAR7** and **legacy RAR 1.3–4.x** archives from JavaScript or TypeScript. [@yjdyamv/rar-rs](https://www.npmjs.com/package/@yjdyamv/rar-rs) bundles the [Rust library](https://github.com/yjdyamv/rar-rs) as native Node.js addons and WebAssembly (WASI) — no external `rar` or `unrar` required.

## Features

- **Create** from files or `Buffer`s, with solid compression, split volumes, and AES-256 file and header encryption for RAR5/RAR7.
- **Extract** to disk with size limits, progress, and cancellation, or read one member into memory.
- **Edit** existing archives — append, delete, rename, comment, or lock. RAR 1.3/1.4 does not support edits.
- **Recover** damaged data with inline recovery records or rebuild missing volumes from `.rev` files.

## Install

```sh
npm install @yjdyamv/rar-rs
```

**Node.js 18+** for native addons. One package ships all targets; the loader selects the matching `.node`. `--omit=optional` skips the WASI runtime.

For WASI or browser bundles, keep optional dependencies enabled (`npm install --include=optional @yjdyamv/rar-rs`) and use a Node.js version supported by `@napi-rs/wasm-runtime` (CI uses Node 24).

## Quick start

Save as `example.mjs` and run `node example.mjs` in a fresh project directory. For CommonJS, replace the import with `const rar = require('@yjdyamv/rar-rs')` and wrap the calls in an async function.

```js
import * as rar from '@yjdyamv/rar-rs'

const { files } = await rar.createArchive({
  outPath: 'demo.rar',
  entries: [{ kind: 'bytes', name: 'hello.txt', data: Buffer.from('Hello!') }],
})

const path = files[0]
console.log(await rar.listEntries(path)) // ['hello.txt']
const data = await rar.readMember(path, 'hello.txt')
console.log(data.toString()) // Hello!

const { failures } = await rar.verifyArchive(path)
if (failures.length) {
  console.error(failures)
} else {
  const result = await rar.extractArchive(path, { destPath: 'out' })
  console.log(result.written)
}
```

## API

Import functions and [TypeScript types](https://github.com/yjdyamv/rar-rs/blob/main/crates/rar-napi/rar-rs.d.ts) from `@yjdyamv/rar-rs`. All operations return promises. `?` marks optional arguments.

| Operation | Resolves to |
| --- | --- |
| `createArchive(opts, onProgress?, signal?)` | `CreateResult` — `{ files: string[] }`, data volumes in order, not `.rev` files |
| `appendEntries(opts, onProgress?, signal?)` | `CreateResult` — a multi-volume set is rebuilt as a whole |
| `listEntries(path, password?)` | `string[]` in archive order |
| `listEntriesDetailed(path, password?)` | `EntryInfo[]` with sizes, timestamps, compression, and attributes |
| `listEntriesQuick(path, password?)` | `EntryInfo[]` via the quick-open record, falling back to a scan |
| `readMember(path, name, password?)` | `Buffer` — up to 4 GiB, subject to Node's buffer limit |
| `extractMember(path, name, destDir, password?, signal?, opts?)` | `string` — output path; the name must be unique |
| `extractArchive(path, opts, onProgress?, signal?)` | `ExtractionResult` — `written`, `skipped`, `refused`, `corrected`, `failures` |
| `testArchive(path, password?)` | `[checked, failed]` |
| `verifyArchive(path, password?)` | `VerificationReport` — `{ checked, passed, failed, failures }` |
| `deleteEntries(path, names, password?, onProgress?, signal?)` | `number` deleted |
| `renameEntries(path, renames, password?, signal?)` | `number` renamed; pass `RenameEntry[]` with `{ from, to }` |
| `setComment(path, comment?, password?)` | `void` — `null` or `undefined` clears the comment |
| `setMemberComment(path, member, comment?, password?)` | `void` — RAR 1.5–4.x only |
| `setRecovery(path, percent, password?)` | `void` — inline recovery record, 0–100 |
| `lockArchive(path, password?)` | `void` — prevents further edits; not supported for RAR5/RAR7 volume sets |
| `repairArchive(input, output, onProgress?, signal?)` | `boolean` — `false` if intact, with no output written |
| `rebuildMissingVolumes(firstVolume, onProgress?, signal?)` | `string[]` — rebuilt paths in order, `[]` if none were missing |

> **Deleting every member removes the archive itself**, including all data and `.rev` volumes. `deleteEntries` may rebuild the set. Repeated names select successive matches in archive order. A missing match or locked archive rejects the call.

### Create and append

Pass `outPath` in `CreateArchiveOptions` or `archivePath` in `AppendArchiveOptions`. Both require a nonempty `entries` array and accept `level` (0–5, default 3). The binding caps inputs at **4 GiB per file and 32 GiB per call**. `maxTotalBytes` can lower the creation limit.

| `EntryInput` | Meaning |
| --- | --- |
| `{ kind: 'file', path, name? }` | File on disk; stored name defaults to the basename |
| `{ kind: 'dir', path, name? }` | Existing directory, basename by default; add children separately |
| `{ kind: 'bytes', name, data }` | In-memory `Buffer` |
| `{ kind: 'redirect', name, redirType, target }` | RAR5/RAR7 only: 1 Unix symlink, 2 Windows symlink, 3 Windows junction, 4 hardlink, 5 file copy |

- **Format** — `format` is `'rar5'` (default), `'rar7'`, `'rar4'`, `'rar2'`, `'rar15'`, or `'rar13'` (1.3/1.4). Legacy formats reject `dictSize`, `quickOpen`, `blake2`, `saveOwner` (Unix), and `saveStreams` (Windows NTFS). `'rar13'` also rejects header encryption and recovery records/volumes.
- **Compression** — `dictSize` is a string (`'128k'`, `'1m'`; no unit means MiB). RAR5 requires powers of two through 4 GiB; larger dictionaries use RAR7. Choose `'rar7'` for sizes like `'6m'`. `solidReset` (`'continuous'`, `'volume'`, or `'extension'`) implies `solid`. Set `threads` on create, `threadCount` on append.
- **Timestamps** — `saveMtime`, `saveCtime`, `saveAtime`, and `timePrecisionSeconds` control what gets stored. Legacy headers always include DOS modification time.
- **Volumes** — `volumeSize` in bytes splits the archive. `oldNumbering` selects `.rar`/`.r00` naming for RAR4; `'rar13'` always uses it. For `.rev` files, set either `recoveryVolumeCount` or `recoveryVolumesPercent` with `volumeSize`. For inline records, use `recoveryPercent` or, on legacy formats that support it, `recoverySectors`.
- **Passwords** — pass a nonempty JS string as `password`. `encryptHeaders: true` also hides names, so listing requires the password. For RAR5/RAR7, increasing `kdfStrength` above the default 15 (maximum 24) makes both guessing and opening more expensive. Rust wipes its password buffer, not the JS string. Keep passwords out of logs, command lines, and heap snapshots.

### List, verify, and extract

- **Metadata** — `EntryInfo.size` and `packedSize` are byte counts. Sizes and Unix seconds are JS numbers; integers above `Number.MAX_SAFE_INTEGER` may lose precision. `mtime` is 0 when unknown. Optional `mtimeNs`, `ctimeNs`, and `atimeNs` hold the nanosecond component, not a full timestamp.
- **Verification** — both checks count non-directory members (`checked = passed + failed`). Member failures resolve in the result; archive errors reject. `verifyArchive` reports `{ index, name, code }` in archive order. `index` is zero-based in the full listing, including directories, so duplicate names remain distinct. `code` is a `RarErrorCode`.
- **Extraction** — `ExtractArchiveOptions` requires `destPath`. Use `flat` for basenames, `autoRename` or `skipExisting` for collisions, `freshen` for newer versions of existing files, or `update` to include missing files too. `skipLinks` skips symlinks; avoid `allowUnsafeLinks` for untrusted input.
- **Limits** — `maxUnpackedBytes` defaults to 4 GiB per member and `maxTotalUnpackedBytes` to 32 GiB per run. Both apply to `extractMember` via its trailing `ExtractMemberOptions`. `extractArchive` also caps `maxDictSize` at 4 GiB and `maxMetadataBytes` at 64 MiB by default. Set a cap to `0` only for trusted archives.
- **Partial results** — `collectErrors: true` collects member failures as `{ index, name, message }` instead of rejecting on the first one. `keepBroken` retains partial files after decode errors. Cancellation still rejects.

### Progress, cancellation, and errors

Pass `({ done, total }) => …` for byte progress (`total` is 0 when unknown). Pass `controller.signal` from an `AbortController` and call `controller.abort()` to cancel. `extractMember` takes a signal but no progress callback.

Legacy callbacks receive `(null, event)` only when `callback.length >= 2` at runtime. Defaults, rest parameters, and wrappers can reduce `length`; adapt old handlers with `event => oldHandler(null, event)`.

Use `isRarError(err)` to recognize a `RarError` across module copies. Branch on **`err.rarCode`** (e.g. `'wrong_password'`, `'crc_mismatch'`, `'limit_exceeded'`; full list: `RAR_ERROR_CODES`), not the message or raw N-API status `err.code`. Use `isCancellationError(err)` for cancellation.

## Platforms

| Target | Architectures |
| --- | --- |
| Windows (MSVC) | x64, ia32, arm64 |
| macOS | x64, arm64 |
| Linux (glibc) | x64, arm64, armv7 hard-float |
| Linux (musl) | x64, arm64 |
| WASI | `wasm32-wasip1-threads` |

- **Node.js** uses `rar-rs.js`. To require WASI instead of a native addon, set `NAPI_RS_FORCE_WASI=error` before starting Node. On Windows, WASI accepts relative paths and local drive paths, not UNC shares.
- **Browser bundlers** select the published `browser.js` ESM entry. Serve the `.wasm` and worker assets and enable cross-origin isolation for `SharedArrayBuffer`. WASI paths are not direct access to the user's filesystem.

## Build from source

From `crates/rar-napi` in the [repository](https://github.com/yjdyamv/rar-rs), run `npm ci`, then `npm run build` (or `npm run build:debug`), `npm run typecheck`, and `npm test`. The build generates `binding.js`, `binding.d.ts`, and the native `.node`. The public entry `rar-rs.js` and declarations `rar-rs.d.ts` are hand-written.

- **Windows** requires MSVC. On a GNU-default x64 host, use `npm run build -- --target x86_64-pc-windows-msvc`.
- **WASI** — install the Rust target with `rustup target add wasm32-wasip1-threads`, then `npm run build:wasi`. To test through the Node entry, restore `binding.js` with `npm run build:debug` and run `node scripts/patch-wasi-loader.mjs` last. See [testing notes](https://github.com/yjdyamv/rar-rs/blob/main/docs/testing.md).

The [npm release script](https://github.com/yjdyamv/rar-rs/blob/main/scripts/ci/release/publish-npm.sh) packages the `napi.targets` from `package.json`, generates `browser.js`, and publishes this README.

## License

BSD-2-Clause — see `LICENSE`, `NOTICE`, and `THIRD_PARTY_LICENSES.md` in the package.
