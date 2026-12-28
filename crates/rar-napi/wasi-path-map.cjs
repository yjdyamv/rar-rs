'use strict'

// Host <-> WASI guest path mapping for the generated napi-rs loader.
//
// wasi-libc and uvwasi only understand absolute guest paths that start with
// '/'. The napi-rs default preopens the host drive root under its Windows
// spelling (e.g. 'C:\'), which the guest cannot match, so every absolute
// Windows path fails with ENOENT. We instead expose '/' (mapped to the
// current drive root) plus one '/X:' alias per existing drive, and translate
// host paths at the API boundary:
//
//   C:\Users\me\out.rar  ->  /C:/Users/me/out.rar
//
// Relative host paths are resolved against the Node process cwd before
// mapping: the guest's initial cwd is the preopen root, not the host cwd, so
// a bare 'out.rar' would otherwise land next to the preopen root (e.g.
// C:\out.rar) instead of next to the Node process.
//
// On non-Windows hosts absolute paths already start with '/', so they pass
// through unchanged and the loader keeps the default '/' -> '/' preopen;
// relative paths resolve against the process cwd the same way.
//
// Windows verbatim/device/UNC shapes are normalized explicitly (dunce-style):
//   \\?\C:\x  and  \\.\C:\x   ->  /C:/x   (verbatim/device drive alias)
//   \\server\share\x, \\?\UNC\server\share\x, and any other non-drive
//   verbatim/device shape have no guest preopen to resolve against, so they
//   throw a descriptive Error instead of surfacing a confusing guest ENOENT.

const path = require('node:path')
const fs = require('node:fs')

const DRIVE_RE = /^([A-Za-z]):(?:([\\/].*))?$/
const DRIVE_HOST_RE = /^\/([A-Za-z]):(?:\/(.*))?$/
const VERBATIM_PREFIX = '\\\\?\\'
const DEVICE_PREFIX = '\\\\.\\'

function uncUnsupportedError(p) {
  return new Error(
    `Unsupported Windows path for WASI mapping: UNC paths are not ` +
      `supported because the WASI guest only exposes '/' and the ` +
      `'/A:'..'/Z:' drive preopens (got ${JSON.stringify(p)}). Copy the ` +
      `file to a local drive or use a drive-absolute path like 'C:\\...'.`,
  )
}

function unsupportedShapeError(p, shape) {
  return new Error(
    `Unsupported Windows path for WASI mapping: ${shape} has no guest ` +
      `preopen to resolve against (got ${JSON.stringify(p)}). The WASI ` +
      `guest only exposes '/' and the '/A:'..'/Z:' drive preopens; use a ` +
      `drive-absolute path like 'C:\\...' or a relative path.`,
  )
}

function toGuestPath(p, platform = process.platform, cwd = process.cwd()) {
  if (typeof p !== 'string' || p === '') return p
  if (platform !== 'win32') {
    // Windows drive paths are not meaningful for a POSIX guest; keep the
    // historical pass-through for them, resolve everything relative.
    if (path.posix.isAbsolute(p) || DRIVE_RE.test(p)) return p
    return path.posix.resolve(cwd, p)
  }
  // Drive-absolute, guest-style ('/...') and rooted ('\...') Windows paths
  // are absolute and keep their existing mapping/pass-through; relative
  // paths resolve against the process cwd first. Verbatim/device/UNC shapes
  // are normalized or rejected before that (see the header comment).
  let host = p
  if (host.startsWith(VERBATIM_PREFIX)) {
    host = host.slice(VERBATIM_PREFIX.length)
    if (/^UNC(?:[\\/]|$)/i.test(host)) throw uncUnsupportedError(p)
    if (!DRIVE_RE.test(host)) {
      throw unsupportedShapeError(p, 'verbatim path without a drive letter')
    }
  } else if (host.startsWith(DEVICE_PREFIX)) {
    host = host.slice(DEVICE_PREFIX.length)
    if (!DRIVE_RE.test(host)) {
      throw unsupportedShapeError(p, 'device path')
    }
  } else if (host.startsWith('\\\\')) {
    throw uncUnsupportedError(p)
  } else if (
    !DRIVE_RE.test(host) &&
    !host.startsWith('/') &&
    !host.startsWith('\\')
  ) {
    host = path.win32.resolve(cwd, host)
  }
  const m = DRIVE_RE.exec(host)
  if (!m) return host
  const drive = m[1].toUpperCase()
  const rest = (m[2] || '').replace(/[\\/]+/g, '/').replace(/^\/+/, '')
  return rest ? `/${drive}:/${rest}` : `/${drive}:`
}

function toHostPath(p, platform = process.platform) {
  if (typeof p !== 'string' || platform !== 'win32') return p
  const m = DRIVE_HOST_RE.exec(p)
  if (!m) return p
  const drive = m[1].toUpperCase()
  const rest = (m[2] || '').replace(/\//g, '\\')
  return `${drive}:\\${rest}`
}

function wasiPreopens(
  rootDir,
  platform = process.platform,
  existsSync = fs.existsSync,
) {
  if (platform !== 'win32') {
    return { '/': '/' }
  }
  const preopens = { '/': rootDir }
  for (let i = 0; i < 26; i++) {
    const letter = String.fromCharCode(65 + i)
    const drive = `${letter}:\\`
    try {
      if (existsSync(drive)) {
        preopens[`/${letter}:`] = drive
      }
    } catch {
      // Skip drives that cannot be probed.
    }
  }
  return preopens
}

function mapCreateArchiveOptions(options, platform = process.platform) {
  if (!options || typeof options !== 'object') return options
  const mapped = { ...options }
  if (typeof mapped.outPath === 'string') {
    mapped.outPath = toGuestPath(mapped.outPath, platform)
  }
  if (Array.isArray(mapped.entries)) {
    mapped.entries = mapped.entries.map((entry) => {
      if (!entry || typeof entry !== 'object') return entry
      const e = { ...entry }
      if (typeof e.path === 'string') {
        e.path = toGuestPath(e.path, platform)
      }
      return e
    })
  }
  return mapped
}

function mapPathsToHost(paths, platform = process.platform) {
  if (!Array.isArray(paths)) return paths
  return paths.map((p) =>
    typeof p === 'string' ? toHostPath(p, platform) : p,
  )
}

function mapCreateResult(result, platform = process.platform) {
  if (!result || typeof result !== 'object' || !Array.isArray(result.files)) {
    return result
  }
  return {
    ...result,
    files: mapPathsToHost(result.files, platform),
  }
}

function mapRepairArgs(
  inputPath,
  outputPath,
  onProgress,
  signal,
  platform = process.platform,
) {
  return [
    typeof inputPath === 'string' ? toGuestPath(inputPath, platform) : inputPath,
    typeof outputPath === 'string'
      ? toGuestPath(outputPath, platform)
      : outputPath,
    onProgress,
    signal,
  ]
}

function mapAppendOptions(options, platform = process.platform) {
  if (!options || typeof options !== 'object') return options
  const mapped = { ...options }
  if (typeof mapped.archivePath === 'string') {
    mapped.archivePath = toGuestPath(mapped.archivePath, platform)
  }
  if (Array.isArray(mapped.entries)) {
    mapped.entries = mapped.entries.map((entry) => {
      if (!entry || typeof entry !== 'object') return entry
      const e = { ...entry }
      if (typeof e.path === 'string') {
        e.path = toGuestPath(e.path, platform)
      }
      return e
    })
  }
  return mapped
}

function mapDeleteArgs(
  archivePath,
  names,
  password,
  onProgress,
  signal,
  platform = process.platform,
) {
  return [
    typeof archivePath === 'string'
      ? toGuestPath(archivePath, platform)
      : archivePath,
    names,
    password,
    onProgress,
    signal,
  ]
}

function mapListArgs(archivePath, password, platform = process.platform) {
  return [
    typeof archivePath === 'string'
      ? toGuestPath(archivePath, platform)
      : archivePath,
    password,
  ]
}

function mapExtractArgs(archivePath, options, platform = process.platform) {
  const mapped = { ...options }
  if (typeof mapped.destPath === 'string') {
    mapped.destPath = toGuestPath(mapped.destPath, platform)
  }
  return [
    typeof archivePath === 'string'
      ? toGuestPath(archivePath, platform)
      : archivePath,
    mapped,
  ]
}

function mapExtractMemberArgs(
  archivePath,
  name,
  destDir,
  password,
  signal,
  options,
  platform = process.platform,
) {
  return [
    typeof archivePath === 'string'
      ? toGuestPath(archivePath, platform)
      : archivePath,
    name,
    typeof destDir === 'string' ? toGuestPath(destDir, platform) : destDir,
    password,
    signal,
    options,
  ]
}

function mapRenameArgs(
  archivePath,
  renames,
  password,
  signal,
  platform = process.platform,
) {
  return [
    typeof archivePath === 'string'
      ? toGuestPath(archivePath, platform)
      : archivePath,
    renames,
    password,
    signal,
  ]
}

function mapCommentArgs(
  archivePath,
  comment,
  password,
  platform = process.platform,
) {
  return [
    typeof archivePath === 'string'
      ? toGuestPath(archivePath, platform)
      : archivePath,
    comment,
    password,
  ]
}

/**
 * `setMemberComment` (archive path, member name, comment, password).
 *
 * The member name is an archive-internal name, not a host path, so only the
 * archive path is translated.
 */
function mapMemberCommentArgs(
  archivePath,
  member,
  comment,
  password,
  platform = process.platform,
) {
  return [
    typeof archivePath === 'string'
      ? toGuestPath(archivePath, platform)
      : archivePath,
    member,
    comment,
    password,
  ]
}

function mapRecoveryArgs(
  archivePath,
  percent,
  password,
  platform = process.platform,
) {
  return [
    typeof archivePath === 'string'
      ? toGuestPath(archivePath, platform)
      : archivePath,
    percent,
    password,
  ]
}

function mapLockArgs(archivePath, password, platform = process.platform) {
  return [
    typeof archivePath === 'string'
      ? toGuestPath(archivePath, platform)
      : archivePath,
    password,
  ]
}

module.exports = {
  toGuestPath,
  toHostPath,
  wasiPreopens,
  mapCreateArchiveOptions,
  mapPathsToHost,
  mapCreateResult,
  mapRepairArgs,
  mapAppendOptions,
  mapDeleteArgs,
  mapListArgs,
  mapExtractArgs,
  mapExtractMemberArgs,
  mapRenameArgs,
  mapCommentArgs,
  mapMemberCommentArgs,
  mapRecoveryArgs,
  mapLockArgs,
}
