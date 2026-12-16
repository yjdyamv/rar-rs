import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const crate = dirname(here)

function rustErrorCodes() {
  const source = readFileSync(join(crate, '..', 'rar/src/error.rs'), 'utf8')
  const start = source.indexOf('pub const fn as_str')
  const end = source.indexOf('impl fmt::Display', start)
  const fn = source.slice(start, end)
  return [...fn.matchAll(/Self::\w+\s*=>\s*"([a-z0-9_]+)"/g)].map((match) => match[1])
}

function jsErrorCodes() {
  const source = readFileSync(join(crate, 'rar-rs.js'), 'utf8')
  const match = source.match(/const RAR_ERROR_CODES = Object\.freeze\(\[([\s\S]*?)\]\)/)
  assert.ok(match, 'RAR_ERROR_CODES array not found in rar-rs.js')
  return [...match[1].matchAll(/'([a-z0-9_]+)'/g)].map((item) => item[1])
}

function dtsErrorCodes() {
  const source = readFileSync(join(crate, 'rar-rs.d.ts'), 'utf8')
  const match = source.match(/export type RarErrorCode =([\s\S]*?)\n\n/)
  assert.ok(match, 'RarErrorCode union not found in rar-rs.d.ts')
  return [...match[1].matchAll(/\|\s*'([a-z0-9_]+)'/g)].map((item) => item[1])
}

test('napi error code lists match the Rust ErrorCode table', () => {
  const rust = rustErrorCodes()
  assert.ok(rust.length >= 19, 'parsed too few Rust error codes')
  const expected = [...rust, 'internal']
  assert.deepEqual(jsErrorCodes(), expected, 'rar-rs.js RAR_ERROR_CODES drifted from src/error.rs')
  assert.deepEqual(dtsErrorCodes(), expected, 'rar-rs.d.ts RarErrorCode drifted from src/error.rs')
})
