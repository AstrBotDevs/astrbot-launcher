#!/usr/bin/env node
// Enforces crate boundaries between astr-cli-lib (lib), astr-cli (bin),
// astr-cli-lib-e2e (lib-only e2e tests), and the Tauri shell.

import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(fileURLToPath(new URL('..', import.meta.url)));
const srcTauri = join(root, 'src-tauri');
const cratesDir = join(srcTauri, 'crates');

/** @type {string[]} */
const violations = [];

function walk(dir) {
  const out = [];
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) {
      out.push(...walk(full));
    } else {
      out.push(full);
    }
  }
  return out;
}

function stripRustComments(source) {
  return source
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .split('\n')
    .map((line) => line.replace(/\/\/.*$/, ''))
    .join('\n');
}

function checkForbiddenDeps(manifestPath, forbidden) {
  const text = readFileSync(manifestPath, 'utf8');
  for (const dep of forbidden) {
    const pattern = new RegExp(`^\\s*${dep}\\s*(=|\\.)`, 'm');
    if (pattern.test(text)) {
      violations.push(`${relative(root, manifestPath)}: forbidden dependency "${dep}"`);
    }
  }
}

// 1. astr-cli-lib must stay UI-, CLI-parser-, and logger-backend-agnostic.
const coreDir = join(cratesDir, 'astr-cli-lib');
checkForbiddenDeps(join(coreDir, 'Cargo.toml'), ['tauri', 'clap', 'env_logger']);
for (const file of walk(join(coreDir, 'src')).filter((f) => f.endsWith('.rs'))) {
  const code = stripRustComments(readFileSync(file, 'utf8'));
  const rel = relative(root, file);
  for (const [label, pattern] of [
    ['tauri', /\b(?:use\s+tauri\b|tauri::)/],
    ['clap', /\b(?:use\s+clap\b|clap::)/],
    ['env_logger', /\b(?:use\s+env_logger\b|env_logger::)/],
  ]) {
    if (pattern.test(code)) {
      violations.push(`${rel}: astr-cli-lib must not reference "${label}"`);
    }
  }
  if (
    /std::env::current_exe\s*\(/.test(code) &&
    !rel.endsWith(join('src', 'daemon', 'launcher.rs')) &&
    !rel.endsWith(join('src', 'proc', 'tests.rs'))
  ) {
    violations.push(
      `${rel}: current_exe() must go through DaemonLauncher (only allowed in daemon/launcher.rs)`,
    );
  }
}

// 2. astr-cli-lib-e2e tests exercise ONLY the library (no CLI binary, no Tauri).
const e2eDir = join(cratesDir, 'astr-cli-lib-e2e');
checkForbiddenDeps(join(e2eDir, 'Cargo.toml'), [
  'tauri',
  'astr-cli',
  'astrbot-launcher',
  'assert_cmd',
  'predicates',
]);
for (const file of walk(e2eDir).filter((f) => f.endsWith('.rs'))) {
  const code = stripRustComments(readFileSync(file, 'utf8'));
  const rel = relative(root, file);
  for (const [label, pattern] of [
    ['tauri', /\b(?:use\s+tauri\b|tauri::)/],
    ['CARGO_BIN_EXE_astr', /CARGO_BIN_EXE_astr/],
    ['Command::cargo_bin', /cargo_bin\s*\(/],
  ]) {
    if (pattern.test(code)) {
      violations.push(`${rel}: astr-cli-lib-e2e must not reference "${label}"`);
    }
  }
}

// 3. astr-cli (bin + daemon host) is a pure CLI: no Tauri linkage.
const binDir = join(cratesDir, 'astr-cli');
checkForbiddenDeps(join(binDir, 'Cargo.toml'), ['tauri']);

// 4. The Tauri shell talks to the CLI only through the sidecar binary
//    (built by build.rs); it must never link the CLI crate in-process.
checkForbiddenDeps(join(srcTauri, 'Cargo.toml'), ['astr-cli']);
for (const file of walk(join(srcTauri, 'src')).filter((f) => f.endsWith('.rs'))) {
  const code = stripRustComments(readFileSync(file, 'utf8'));
  const rel = relative(root, file);
  if (/\b(?:use\s+astr_cli\b|astr_cli::)/.test(code)) {
    violations.push(`${rel}: src-tauri must not reference the "astr-cli" bin crate`);
  }
}

if (violations.length > 0) {
  console.error('Crate boundary violations found:\n');
  for (const v of violations) {
    console.error(`  - ${v}`);
  }
  process.exit(1);
}

console.log('Crate boundaries OK (astr-cli-lib / astr-cli / astr-cli-lib-e2e / src-tauri).');
