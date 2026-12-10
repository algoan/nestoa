const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const { stamp } = require("../stamp-cargo-version.js");

const TOML = '[workspace]\nmembers = ["crates/*"]\n\n[workspace.package]\nversion = "0.1.0"\nedition = "2021"\n';
const LOCK = 'version = 4\n\n[[package]]\nname = "nestoa"\nversion = "0.1.0"\n\n[[package]]\nname = "serde"\nversion = "1.0.230"\n';

// A workspace checked out with the given line ending, as git does on Windows
// with core.autocrlf.
function fixture(eol) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "nestoa-stamp-"));
  fs.writeFileSync(path.join(root, "Cargo.toml"), TOML.replaceAll("\n", eol));
  fs.writeFileSync(path.join(root, "Cargo.lock"), LOCK.replaceAll("\n", eol));
  return root;
}

const read = (root, file) => fs.readFileSync(path.join(root, file), "utf8");

for (const [name, eol] of [["LF", "\n"], ["CRLF", "\r\n"]]) {
  test(`stamps the workspace and the lock file (${name})`, () => {
    const root = fixture(eol);
    stamp({ root, version: "1.2.3" });
    assert.equal(read(root, "Cargo.toml"), TOML.replace('"0.1.0"', '"1.2.3"').replaceAll("\n", eol));
    assert.equal(read(root, "Cargo.lock"), LOCK.replace('"0.1.0"', '"1.2.3"').replaceAll("\n", eol));
  });
}

test("leaves other packages of the lock file alone", () => {
  const root = fixture("\n");
  stamp({ root, version: "1.2.3" });
  assert.match(read(root, "Cargo.lock"), /name = "serde"\nversion = "1.0.230"/);
});

test("rejects a version that is not semver", () => {
  assert.throws(() => stamp({ root: fixture("\n"), version: "v1.2" }), /invalid semver/);
});
