#!/usr/bin/env node
// Stamps the release version into the Rust workspace so the compiled binary
// reports it via `nestoa --version` (clap reads CARGO_PKG_VERSION at build time).
//
// The workspace `version` in Cargo.toml is the source of truth at compile time;
// it is intentionally left at a placeholder (0.1.0) in the repo and stamped from
// the release tag / workflow_dispatch input in CI, before `cargo build`.
// Cargo.lock is updated in lockstep so `cargo build --locked` still succeeds.
//
// Usage:
//   node stamp-cargo-version.js <version>       # e.g. 0.1.3
//   VERSION=0.1.3 node stamp-cargo-version.js

const fs = require("fs");
const path = require("path");

function stamp({ root, version }) {
  if (!version) throw new Error("missing version");
  if (!/^\d+\.\d+\.\d+(?:[-+].+)?$/.test(version)) {
    throw new Error(`invalid semver version: ${version}`);
  }

  // --- Cargo.toml: the version under [workspace.package] ------------------
  const cargoTomlPath = path.join(root, "Cargo.toml");
  const toml = fs.readFileSync(cargoTomlPath, "utf8");
  const section = "[workspace.package]";
  const idx = toml.indexOf(section);
  if (idx === -1) throw new Error(`could not find ${section} in Cargo.toml`);
  // Replace the first `version = "..."` line after [workspace.package].
  const after = toml.slice(idx);
  const replaced = after.replace(/^version = "[^"]*"/m, `version = "${version}"`);
  if (replaced === after) {
    throw new Error("could not find version line under [workspace.package]");
  }
  fs.writeFileSync(cargoTomlPath, toml.slice(0, idx) + replaced);

  // --- Cargo.lock: the nestoa package entry ------------------------------
  // The Windows runner checks files out with CRLF line endings.
  const cargoLockPath = path.join(root, "Cargo.lock");
  if (fs.existsSync(cargoLockPath)) {
    const lock = fs.readFileSync(cargoLockPath, "utf8");
    const lockReplaced = lock.replace(
      /(name = "nestoa"\r?\nversion = ")[^"]*(")/,
      `$1${version}$2`,
    );
    if (lockReplaced === lock) throw new Error("could not find nestoa entry in Cargo.lock");
    fs.writeFileSync(cargoLockPath, lockReplaced);
  }
}

module.exports = { stamp };

if (require.main === module) {
  const version = process.argv[2] || process.env.VERSION;
  try {
    stamp({ root: path.join(__dirname, ".."), version });
    console.log(`stamped Cargo workspace version -> ${version}`);
  } catch (err) {
    console.error(`${err.message}\nusage: stamp-cargo-version.js <version>`);
    process.exit(1);
  }
}
