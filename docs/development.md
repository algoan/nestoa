# Development

## Build and run

Run every `cargo` command from the repository root.

```sh
cargo build --release                  # → target/release/nestoa
./target/release/nestoa path/to/project
```

To run the npm shim against a local build without publishing:

```sh
NESTOA_BINARY=$PWD/target/release/nestoa node npm/nestoa/bin/nestoa.js . -o /tmp/out.json
```

## Tests

Tests sit next to the code they test, not in a crate-level `tests/` directory:

- a module folder keeps them in `<module>/tests.rs`, or, when they are many, in
  a `<module>/tests/` folder: shared helpers in `tests/mod.rs` and one file per
  theme (`routes/tests/params.rs`, `schema/tests/generics.rs`, …). A new test
  goes in the theme file it belongs to;
- a module that is still one file (`diag.rs`, `discover.rs`, …) keeps an inline
  `#[cfg(test)] mod tests` block.

Most build a small in-memory or temporary project and assert on the emitted
schema or route.

Invariants that must hold for every input are also checked as property tests
with [proptest](https://proptest-rs.github.io/proptest/), which generates the
inputs: a `properties` theme file or module next to the module's other tests
(`routes/tests/properties.rs`, `dialect/tests/properties.rs`, …). They suit
helpers with a rule to check, such as a round trip, idempotence or a
postcondition on every output, better than restating what the code does.
`routes/tests/generated_projects.rs` generates whole NestJS projects (DTOs and
a controller) and checks what every document must hold: no warning or
`x-unresolved`, every `$ref` resolved, each path template declared as a path
parameter, two runs identical, nothing 3.1-only left after the 3.0.3 downgrade.
A new supported TypeScript shape is worth adding to its generator.

- Each runs 256 cases; `PROPTEST_CASES=10000 cargo test` runs more.
- A failure prints the smallest input proptest found and saves its seed under
  `crates/nestoa/proptest-regressions/`. Commit that file so the case replays
  on every run, and add the input as an ordinary regression test.
- A property that has to leave out the inputs of a known bug says so next to
  the exclusion, with the issue number; the fix removes the exclusion.

Unit tests are only part of validating a change: see the
[validation checklist in `CLAUDE.md`](../CLAUDE.md#validating-a-change) for the
end-to-end, `--strict`, determinism, OpenAPI and [benchmark](#benchmark) checks.

```sh
cargo test                             # everything
cargo test --package nestoa jsdoc      # one module
cargo test test_name                   # one test
```

The npm packaging scripts are tested with Node's test runner, in `npm/test/`:

```sh
make npm-test                          # node --test 'npm/test/*.test.js'
```

## Makefile

The `Makefile` mirrors `.github/workflows/ci.yml`, so CI can be reproduced
locally. `make help` lists every target.

```sh
make ci          # what CI runs: fmt check + clippy -D warnings + line limit + tests + npm tests + release build + npm smoke test
make test        # cargo test --workspace --locked
make build       # cargo build --release --workspace --locked
make lint        # fmt check + clippy + line limit
make line-limit  # fail if a tracked .rs file is over 500 lines (MAX_LINES=<n> to change it)
make fmt-fix     # apply formatting
make bench       # check against the benchmark, see below
```

Every tracked `.rs` file stays at most 500 lines, as counted by `wc -l`; clippy's
`too_many_lines` only limits functions. `make line-limit` lists each file over the limit
as `path: N lines (limit 500)` and fails; it runs in `make lint` and in the CI's lint job.
Split a module into a folder of sibling files before it grows past the limit.

## Benchmark

The [NestJS OpenAPI generation benchmark](https://github.com/algoan/nestjs-openapi-generation-benchmark)
compares nestoa with the other generators on a realistic NestJS app whose expected document is checked
against the running app. Its `nestoa-main` variant is the app configured for nestoa's main branch.

`scripts/benchmark.sh` generates that variant's document with a candidate binary and, when given, a
baseline one. It fails when the candidate has more differences with the expected document than the
baseline in any category (operations, parameters, request bodies, responses, errors, constraints,
security, docs), is not deterministic, or fails `--strict` where the baseline passes. The report lists
the new and fixed differences.

```sh
git clone https://github.com/algoan/nestjs-openapi-generation-benchmark.git ../nestjs-openapi-generation-benchmark
npm --prefix ../nestjs-openapi-generation-benchmark/bench ci
make bench                                        # differences of this branch
make bench BASELINE=path/to/main/nestoa           # fail on a regression against main's binary
make bench BENCHMARK_DIR=path/to/the/benchmark    # another checkout
```

The `Benchmark` workflow (`.github/workflows/benchmark.yml`) runs it on every pull request, against
a build of the base commit. To accept more differences or a `--strict` failure on purpose, explain it
in the pull request and add the `benchmark-regression` label; the script exits 1 for those, and 2 for
what is never accepted (non-determinism, no document written, a benchmark that cannot run).

The benchmark refreshes its results by itself: its refresh workflow polls nestoa every hour and, when
main has a new commit or `nestoa` a new version on npmjs.com, opens a pull request there with the results
of `nestoa-main` or of the released version. nestoa needs no secret for it, since both repositories and
the npm packages are public.

## Where to make a change

The code is organised so that most changes touch one file. See
[Architecture](architecture.md) for what each module does.

| Change | File |
| --- | --- |
| A config option | `config/mod.rs`, or the `config/` file of its section (`asyncapi.rs`, `decorators.rs`, `errors.rs`), plus its page in [`options/`](options/README.md) |
| A utility type or TypeScript type form | `schema/type_ref.rs` for utility types and named references, `schema/edit.rs` for property-set edits, `schema/lower.rs` for other type forms |
| A class-property decorator (class-validator, class-transformer, `@nestjs/swagger`) | `schema/class.rs`, `schema/validators.rs` for class-validator constraints |
| A JSDoc tag | `jsdoc/mod.rs` (`JsDoc` and `consume_tag`), plus `jsdoc/tags.rs` for a tag with a structured body |
| An HTTP decorator, parameter kind or pipe | `routes/method.rs` and `routes/decorators.rs` for route decorators, `routes/params.rs` for parameter kinds, `routes/param_merge.rs` for pipes |
| An expression form in paths or decorator arguments | `constval.rs` |
| An interceptor transform or `unify` case | `interceptors/mod.rs` |
| An error-response source or status mapping | `errors/mod.rs` (signals gathered in `routes/method.rs`) |
| A module-resolution scheme (alias, package, namespace) | `symbols/` (`packages.rs`, `namespace.rs`, `project.rs`), plus `tsconfig/mod.rs` for path aliases |
| Global prefix or versioning | `globalprefix/mod.rs`, `globalprefix/versioning.rs` for versioning |
| A 3.0.3 downgrade rule, or a draft-07 rewrite of AsyncAPI payloads | `dialect/mod.rs` |
| A message-event decorator, publisher match or payload inference | `events/consumers.rs`, `events/publishers.rs`, `events/infer.rs`, `events/members.rs` |
| The AsyncAPI document's layout | `asyncapi.rs` |

## Release

Run the **Release** workflow (`.github/workflows/release.yml`) from the Actions
tab with the version to release, e.g. `0.3.0`; pushing a `v0.3.0` tag does the
same. It:

1. builds the binary for each target in its matrix: `linux-{x64,arm64}-{gnu,musl}`,
   `darwin-{x64,arm64}` and `win32-x64-msvc`. The glibc builds run on the oldest
   supported Ubuntu, so that they run on older glibc;
2. creates each `@algoan/nestoa-<tag>` platform package with
   `npm/build-platform-packages.js`, and smoke tests it with
   `npm/smoke-test.js`: packs it with the launcher, installs both with and
   without install scripts (in Alpine for musl) and runs the CLI;
3. publishes the packages to npmjs.com and to GitHub Packages.
   `npm/prepare-publish.js` stamps the version, names the launcher (`nestoa` on
   npmjs.com, `@algoan/nestoa` on GitHub Packages, which only accepts the
   owner's scope) and keeps only the built platform packages in its
   `optionalDependencies`. A prerelease version is published under the `next`
   dist-tag;
4. tags the commit (on a manual run), creates the GitHub release with the
   notes generated from the pull requests merged since the previous tag and
   the binaries attached. The benchmark picks up the new version by itself
   (see [Benchmark](#benchmark)).

Each publishing step skips what is already done, so a failed run can be
re-run. Artifacts are uploaded as tarballs, since `actions/upload-artifact`
drops the binaries' exec bit.

npmjs.com authenticates the workflow by trusted publishing (OIDC) only, with
no token, and the packages carry a provenance attestation. Each package trusts
the `release.yml` workflow of `algoan/nestoa`, set in its settings on npmjs.com
or with `npm trust github <package> --repo algoan/nestoa --file release.yml
--allow-publish`. npm only allows this once a package exists, so a new package,
such as a new platform, is published once by hand by an owner of the `@algoan`
scope and configured before the release that ships it.

A user only downloads the platform package that matches their machine. On a
platform without a platform package, there is no bundled binary to run. Set
`NESTOA_BINARY` to point the shim at a separately built executable; set it
during `npm install` too, since the shim is otherwise replaced by the binary
(see [npm distribution](architecture.md#npm-distribution)).

`make smoke` (part of `make ci`) runs the smoke test on the current machine,
and the CI's `npm install` job runs it on Linux, macOS and Windows.
