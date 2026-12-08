# Reviewed source repairs

## AWS serialization

Schema 0.2.0 and 0.2.1 own callback payload bytes and routes writes through separate
state and codec borrows. XML 0.61.1 and 0.62.0 preserve aggregate depth across
owned flattened-member wrappers. The exact archives, consumer footprints and
patch hashes are pinned in `aws-serialization-provenance.json` and the protected
source profile. [Repair details](../../../rust/supply-chain/reviews/aws-serialization-backports.md)
include the public API constraints and verification scope.

## Testcontainers tar maintenance

`testcontainers-0.27.3` replaces the unmaintained `astral-tokio-tar`
dependency with `tar 0.4.46`. The repair follows upstream PR #1006 and
retains rejection of truncated file payloads for memory and disk destinations.
Tar header parsing and filesystem reads run on Tokio's blocking pool; payload
copies remain asynchronous. The public unsupported-entry error now contains
`tar::EntryType`.

`testcontainers-provenance.json` records the published archive, original file
inventory, patch and generated Bazel BUILD hashes. Cargo and Bazel resolve
the same maintained source and dependency graph. The protected source profiles
continue to reject missing, partial or foreign source inventories. The review
and qualification limits are in
`rust/supply-chain/reviews/audit-storage-maintenance-2026-11-05.md`.

The Rust, business-object integration and Sentinel workspaces declare this
patch independently. A path dependency on the shared PostgreSQL test helper
does not inherit the Rust workspace's patch table.

## SMTP and MIME header repairs

`lettre-0.11.23` and `email-encoding-0.4.2` are maintained source repairs for
the Platform notification transport. `smtp-provenance.json` records their exact
published archive checksums, original file hashes, matching patch hashes, and
the consuming `rust` workspace. Other workspaces retain their existing source
selection. Cargo consumes these directories; Bazel applies the identical
patches to the checksum-pinned archives. Neither unmodified registry release
receives an audit approval, exemption, or new trust import.

The SMTP reader checks the existing 1,000-byte line and 100,000-byte response
limits while reading, before appending bytes. Both synchronous and asynchronous
paths preserve valid multiline responses and UTF-8 characters split across
reads. Header names reject controls, spaces, non-ASCII bytes and colons in both
constructors. RFC2231 parameter continuations return a formatting error if
they cannot consume input; plain-path length arithmetic is checked.

Run `python3 scripts/ci/test-vendored-smtp.py` with the normal shared Cargo
target. It creates a temporary consumer workspace rather than a lockfile in
vendored source, validates source provenance, and runs the library and encoding
documentation tests without contacting an SMTP server. The regressions bound
their readers/writers so the original defects fail safely without exhausting
memory or running forever. Source review and remaining dependency audit
limitations are recorded under `rust/supply-chain/reviews/`.

## Zstandard source repairs

These packages preserve the Zstandard format used by existing transcript spools
and negotiated HTTP requests. They are locally maintained source, not an audit
approval of the corresponding unmodified crates.io releases.

`zstd-provenance.json` records the exact published archive SHA-256, original file
hashes, and repair patch SHA-256. Original licenses, Cargo manifests, and VCS
provenance are retained. Only each archive's development `Cargo.lock` is omitted;
the consuming workspaces own dependency resolution.

The repairs cover:

- `zstd-safe` output buffers reject a starting position beyond initialized data.
  Previously, a safe call could mark an unwritten prefix of a vector initialized.
- Prepared dictionary references borrow the dictionary object for the context's
  lifetime, including the high-level streaming wrappers.
- The WebAssembly allocator checks multiplication/addition, layout validity, and
  allocation failure, preserves alignment, and accepts `free(NULL)`.
- Raw-pointer exports expose their unsafe contracts. Zero-length memory calls
  avoid dereferencing null pointers. Sort comparisons use aligned copies of
  `MaybeUninit` bytes so packed inputs and C padding are handled correctly.

Cargo consumes these source directories in the Rust, Maestro, DX, and business
integration workspaces. Bazel fetches the same checksum-pinned registry archives
and applies the matching patches. The normal Bazel Cargo projection check
reverses each patch in an isolated copy and verifies every original source hash,
the exact file inventory, Cargo paths, and Bazel annotations. Its mutation tests
reject changed sources, hashes, missing provenance, symlinks, and divergent
build configuration. This establishes source equivalence, not memory safety of
the entire dependency.

After an intentional reviewed source edit, regenerate the patches using
`python3 scripts/ci/update-vendored-zstd-patches.py` from the Mono root. That command
requires locally cached archives matching the recorded published checksums; it
does not update upstream hashes or supply-chain approvals. Run
`make bazel-cargo-dependency-manifest-check` and
`python3 scripts/ci/test-vendored-zstd.py` with the normal shared Cargo target.

The focused suite covers initialized-prefix rejection and preservation,
compile-fail dictionary lifetimes, allocator overflow/null/zeroing, comparator
alignment, and the active bulk/stream codec path. `zstd-existing-transcript.hex`
was generated by the unmodified registry release using level 1 compression of
`b"existing transcript representation".repeat(4096)`; the patched encoder must
produce exactly those bytes, and the decoder must recover the original input.

Independent review compared all 95 bundled upstream files to the official
Zstandard v1.5.7 release and inspected build/provenance and active native decoder
header, window, output-capacity, and allocation checks. This is not a complete
line-by-line audit of all native code, experimental/seekable APIs, or every
target. The shim tests execute on the test host; they do not claim a WebAssembly
runtime acceptance test. Platform API retains its 8 MiB decoder-window and
1 MiB decoded-request limits. Normal cargo-vet coverage for the remaining
third-party dependency graph remains required; no exemption or trust import is
introduced by this source repair.

## Calamine ZIP 9 compatibility

`calamine-0.36.0` retains the exact published source and licenses except for the
recorded compatibility patch. `calamine-provenance.json` pins the archive,
original file inventory, and patch hashes. The Rust workspace dependency uses
this path so downstream standalone workspaces inherit the same source; its
matching root patch also declares the source for the Bazel dependency projection.
The packaged development lockfile is omitted; consumers resolve their own locks.

ZIP 8.6.0 is yanked. The repair uses ZIP 9 and adapts its fallible archive entry
names. Unlike upstream calamine PR 741, this repair propagates invalid entry-name
errors from the workbook path cache instead of omitting entries. ZIP 9.0.3
currently decodes non-UTF-8 names through CP437; the compatibility suite verifies
that those entries remain present, existing spreadsheet cells survive, and
structurally malformed archives fail. Typed entry-name errors remain propagated.
This is a source compatibility repair, not an audit exemption or approval of
unmodified upstream releases.

`zip-9.0.5` adopts the published security fixes and keeps its licenses. Its recorded local
manifest patch changes only the optional Zstandard requirement to `^0.13.3`,
which preserves the repository's reviewed codec repairs and existing ZIP
compression features. This dependency adjustment is locally maintained; upstream ZIP 9.0.5
requires Zstandard 0.14. The Rust and Maestro workspaces
apply the patch; standalone consumers using only Deflate can retain the
unmodified ZIP 9 registry source. The compatibility suite exercises ZIP Zstandard
write/read with the reviewed codec as well as spreadsheet parsing.

Bazel resolves these two manifest-changing repairs as local source mirrors,
including their actual dependency edges and features. Each crate's generated
`BUILD.bazel` is the sole permitted added file, pinned in `added_files_sha256`
and included in the repair patch. Reversing the patch must remove that metadata
and restore every original archive file hash. The registry projection rejects
these local records instead of attaching published archive coordinates to their
modified dependency manifests.

Run `python3 scripts/ci/test-vendored-calamine.py` through the normal on-premises
Cargo admission route. `--sources-only` checks provenance, rejects five metadata
inventory/digest/symlink mutations, and rejects registry-coordinate projection
for local sources without invoking Cargo. Regenerate patches with the existing
`update-vendored-zstd-patches.py` command after intentional reviewed edits; it
requires the checksum-pinned published archives and preserves their hashes.

The reviewed `tls-provenance.json` profile changes the normalized trust-root
requirements in SQLx-core 0.8.6, tokio-websockets 0.10.1 and Computer-only
tokio-tungstenite 0.24.0 to webpki-roots 1.0.10. The tokio-websockets certificate
example exits before running OpenSSL if it cannot enter `certs`. Its container
helpers preserve volume paths when the working directory contains spaces. Public APIs
and package versions remain unchanged. SQLx-core and tokio-websockets retain
their generated, hash-pinned local BUILD targets. Computer-only source is
excluded from Rust and Bazel metadata. SQLx does not package a Cargo.lock;
the two websocket archives package locks, omitted exactly as provenance records.

## Computer PTY descriptor creation

Computer alone uses the `portable-pty-0.9.0` repair recorded in
`pty-provenance.json`. Linux opens the master with `O_CLOEXEC` and opens its
slave through `TIOCGPTPEER` with the same flag. Setting the flag after
`openpty` allowed a concurrent fork/exec to retain the slave and keep the
terminal reader waiting after its shell exited. Owned descriptors close on
initialization errors; initial window size and the existing output-before-exit
event order are retained. Other operating systems keep the published path.

The Linux runtime regression execs a sibling immediately after each actual
master/slave creation call, checks its descriptors through `/proc`, and runs
the existing output-and-exit test with its original deadline. Archive files,
licenses, Cargo identity, patch hash, and the Computer-only consumer are pinned
by the source profile. This repair grants no dependency audit approval.

## Deterministic ts-rs derive expansion

`ts-rs-macros-12.0.1` is the published `ts-rs-macros` 12.0.1 (upstream
[aleph-alpha/ts-rs](https://github.com/Aleph-Alpha/ts-rs), tag `v12.0.1`) with one
ordering repair. Upstream emits `#[derive(TS)]` dependency visits and generated
`where` bounds by iterating `HashSet`s, whose order is seeded per process, so two
compilations of the same source expand differently. Under Bazel pipelining the
metadata and rlib actions of a crate are separate rustc processes; the expansions
gave `ts_rs`, `platform_core_types` and their dependents different crate hashes
and the platform-api binary failed with E0463/E0460. The patch sorts the
rendered dependency lines and bounds by their token text. It changes no
generated TypeScript: `cargo test -p platform-core-types --lib export_bindings`
with `TS_RS_EXPORT_DIR` produced 81 byte-identical `.ts` files before and after.

`ts-rs-provenance.json` records the archive checksum, original file hashes and
the patch digest. Cargo consumes the directory through `[patch.crates-io]` in
`rust/Cargo.toml`; Bazel applies the same patch to the checksum-pinned archive
through the `ts-rs-macros` annotation in `MODULE.bazel`. Upstream fix: pending
(prepared in `docs/solutions/bazel/pipelining-needs-deterministic-proc-macros.md`).
Drop this repair when an upstream release contains the fix.

The current `zip-9-0-5-provenance.json` and `calamine-zip905-provenance.json`
pin the security upgrade and regenerated Bazel metadata. Historical profile
declarations and Zip 9.0.3 fixture source remain available for migration tests;
current consumers use Zip 9.0.5.

### Buffa JSON numbers

The Rust workspace enables `serde_json/arbitrary_precision` so compliance
rules can compare long decimals exactly. Buffa 0.8.1's JSON visitors reject
decimal and exponent literals carried by that feature. Protobuf `Value`
also reads them as objects. [Upstream issue](https://github.com/anthropics/buffa/issues/482)

The two patches use Serde JSON to decode that representation and preserve
Protobuf's numeric types, including inside objects and lists. Cargo uses the
patched sources in the Rust and business-objects integration workspaces.
Bazel applies the same patches to the published archives. The archive and
patch hashes are in `buffa-json-number-provenance.json`.
