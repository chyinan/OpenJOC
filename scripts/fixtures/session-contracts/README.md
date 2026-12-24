# Independently frozen session contracts

`frozen.json` keeps the file set from three independent captures made
**before** their respective product refactors in
[PR #53](https://github.com/chyinan/OpenJOC/pull/53). Clip gain changes
object PCM, so the live digests were replaced by the Linux x86-64 recapture
from CI run 42488973703 (Rust 1.89.0 and 1.99.0 agreed). The original archive
member hashes, archive hash, input hashes and toolchain records stay in the
manifest. All 184 file entries remain. The subsequent tail correction has its
own independently verified recapture below.

| Suite | Source state when frozen | Cases | PCM bytes | Event bytes |
| --- | --- | ---: | ---: | ---: |
| Constructors | Base `57e4c72be982b893569bc48c7615892c6499bd7d` plus failure-evidence/container-test work, before `SessionOptions` | 16 | 1,504,656 | 150,909 |
| Terminal errors | After `SessionOptions`, before typed terminal-error storage | 28 | 2,842,000 | 237,086 |
| Lifecycle | After typed terminal errors, before lifecycle helper extraction | 48 | 3,259,104 | 602,863 |

These are three distinct pre-refactor source states, not one pristine base
commit or a new baseline captured from merged `22c29cc`. Their original
`session.rs` SHA-256 values are respectively
`4382276b1f32f569d51b7ecdf26468bd8c981aa3ca5912bd8187d62392d569fc`,
`22ba3839b100c3442fe675c946d99baf54f753258c1c57431dac177809edb048` and
`fe493da934ba54b76c6a99646848ba007764eb07fb046b8674ab925fc4efb3bc`.

## Producer and harness identity

The original captures used Rust/Cargo **1.99.0** (`+stable` at capture time),
LLVM 23.1.1, `x86_64-unknown-linux-gnu`, and `cargo test --locked --offline`
in the unoptimized test profile. Debug information and incremental compilation
were disabled, with one build job and no `RUSTFLAGS` or
`CARGO_ENCODED_RUSTFLAGS`. The manifest records exact compiler commits and
the evidence records that established these settings. The runner selects an
explicit toolchain (1.99.0 by default), records actual versions and build
flags, and reuses those profile settings. CI also checks the same unchanged
expectations using the project's Rust 1.89 MSRV. The established PCM platform
is Linux x86-64; other targets are not silently assumed bit-identical.

The existing Rust tests still produce the captures using their create-only
environment variables. This change does not edit them or their codec fixture.
The constructor harness's one historical Clippy correction replaced
`assert!(!result.pcm.is_empty())` with `assert_ne!(result.pcm, [] as [u8; 0])`.
The archived final full-byte comparison established that this exact final
harness still matched all original captures; its evidence hash is preserved.
The terminal and lifecycle harnesses match their original frozen source hashes.

## Run and inspect

```sh
python3 scripts/verify_session_contracts.py --toolchain 1.99.0 \
  --output-dir /tmp/openjoc-session-contracts \
  --target-dir /tmp/openjoc-session-target
```

Use a **new** output directory for every invocation. `--target-dir` can reuse
the Cargo build cache; omit it to put the cache inside the new output directory.
`--online` permits fetching only locked Cargo dependencies. The runner does
not install toolchains or tools. It runs only the existing constructor tests,
terminal-error contract module and `session::lifecycle_contract` module.

Each suite must produce its exact complete set of paired `.f32le` and `.txt`
files. Missing, extra, truncated, modified, non-regular or symlinked captures
fail closed. SHA-256 consumes **every byte**, including the complete event
transcript; no floating-point tolerance, normalization, sampling or approximate
measurement is involved. Each suite also flips one bit in separate disposable
PCM and event copies and requires the same comparator to reject both. The
original captures and manifest are not written by those controls.

`report.json` contains all compared records, source-content hashes, actual
toolchain output, commands, build settings and failure information. The fixture,
lockfile and capture-harness hashes are checked before execution, and source
contents and the manifest must remain unchanged during the run. Captures and
test logs stay in the invocation's directory for local diagnosis; CI uploads
only the report, toolchain descriptions and logs with seven-day retention.

## Tail clip-gain correction (live contract revision `tail-clip-gain-1`)

The previous reference QMF drain continued the last JOC matrix with zero
carrier input but forgot the last committed clip gain on newly synthesized
subbands. Already-produced synthesis history carries its original gains;
scaling the final PCM again would also change that valid history. The native
correction uses the existing clip-gain formula precisely where normal frame
reconstruction applies it. Flat7 already retained its gain and is unchanged.

Only the 88 affected PCM hashes change (16 constructors, 28 terminal, 44
lifecycle). All 92 complete event transcripts, all 184 file lengths, four
empty PCM files, fixture and harness hashes and the original archive identity
remain exact. The full previous live manifest is preserved at
`bae6322ee5cc12679baba57c4fea561fb50c7975` (SHA-256
`67cbadaa7dece4e009427fb0c5c2069fe7982c2a5b8cf23d3c6c8f14453bae3b`).
On Linux x86-64 Rust 1.89.0, all 184 new reference files matched the candidate
byte-for-byte. The old-to-new differences are 140,103 F32 words in 94 source
epochs, all within the final QMF-owned source interval or its existing
downstream renderer drain: no earlier samples change. Six interrupted old
Pull128/Pull256 tail epochs stop at their original source end before the
renderer tail, as the event transcript specifies. This is a correction of
audio at EOF/splice, not a tolerance or a new timing convention.

**Independent recapture.** The reference was the *unmodified prior normal
frame path*, not the candidate drain code. In a disposable worktree at the
prior revision, apply the recorded, reference-only
[`tail-clip-gain-continuation.patch`](tail-clip-gain-continuation.patch).
It changes only the reference drain: the existing parser reads a legal next
JOC payload retaining the same gain, sequence progression and all matrices
(`joc_object_present = 0`); the existing regular PCM decoder processes an
all-zero 1536-sample carrier AU on a clone of the prior state. The reference
returns only the reconstruction-owned tail (its declared 577 samples in this
fixture). It is specific to the independent recapture, **not** another
shipping decoder path and not an input fixture change. The unchanged
production frame implementation is the oracle. Each of the 176 reference
drains in these three suites recorded its actual parsed header and retained
gain; the fixture uses downmix index 0, gain fields X=2/Y=17 (0.3828125).
Separate native regressions also check non-unity, unity and Flat7 controls,
different final/previous gains, real splice ownership and reset/drain.

Reproduce with separate, fresh worktrees and **distinct Cargo targets**
(shared targets across worktrees can incorrectly reuse cached binaries):

```sh
candidate="$(pwd)"
reference=/tmp/openjoc-tail-reference
git worktree add --detach "$reference" bae6322ee5cc12679baba57c4fea561fb50c7975
cd "$reference"
# Verify this exact prior source; the patch is a zero-context evidence patch.
printf '%s  %s\n' c278619507ef5ed7d45c5bef65beb546fc38cf8756f774517117e08f718069b8 \
  crates/openjoc-joc/src/decoder.rs | sha256sum -c -
git apply --unidiff-zero "$candidate/scripts/fixtures/session-contracts/tail-clip-gain-continuation.patch"
# Expected exit 1 against the old manifest: exactly 16, 28, 44 PCM mismatches.
python3 scripts/verify_session_contracts.py --toolchain 1.89.0 --online \
  --output-dir /tmp/openjoc-tail-reference-captures \
  --target-dir /tmp/openjoc-tail-reference-target
cd "$candidate"
python3 scripts/verify_session_contracts.py --toolchain 1.89.0 --online \
  --output-dir /tmp/openjoc-tail-candidate-captures \
  --target-dir /tmp/openjoc-tail-candidate-target
# Compare all captured PCM and event bytes, not merely the digests:
for suite in constructors terminal lifecycle; do
  diff -qr "/tmp/openjoc-tail-reference-captures/$suite" \
    "/tmp/openjoc-tail-candidate-captures/$suite" || exit 1
done
```

The original manifest must first pass on its pristine revision; its
comparisons and all six single-bit mutation controls still apply to the
corrected manifest. The strict paired PCM oracle separately keeps its
historical `d2939cd` Git and lock pins. Its exact old decoder SHA and
corrected decoder SHA are recorded in the manifest and
`verify_pcm_bitexact.py` derives the one-file historical correction from the
pinned source (not from candidate code). Its validator requires precisely
that correction, the existing allowed feature/probe overlays and no staged
or unrelated edits. Baseline preparation in the two CI jobs explicitly
installs the correction. The paired comparator still consumes every PCM
byte and event descriptor, including complete tails. It never accepts a
changed, unverified historical source.

For a manual paired or partitioned gate, prepare the historical worktree and
identical probe harness as in CI, then from the candidate root install both
precisely pinned overlays (before invoking the existing comparator):

```sh
python3 -c 'import sys; from pathlib import Path; sys.path.insert(0, "scripts"); from verify_pcm_bitexact import install_baseline_feature_overlay, install_baseline_tail_clip_gain_overlay; install_baseline_feature_overlay(Path(sys.argv[1])); install_baseline_tail_clip_gain_overlay(Path(sys.argv[1]))' "$baseline"
```

## Evidence boundary and failures

The retained compact archive has complete original lengths/digests, but **no
original raw PCM or event files**. This runner therefore establishes equality
by full-file length plus SHA-256, not a renewed direct comparison against the
missing historical bytes. It cannot identify the first differing historical
byte. A failure identifies the file and expected/actual digest and length,
while retaining the current capture for investigation.

Do not repair a failure by regenerating or replacing expected data from the
candidate. Investigate the source, harness, toolchain or dependency change.
The runner intentionally has no update or bless mode. Any future deliberately
different contract needs its own independently justified provenance, without
silently overwriting these historical expectations. The clip-gain recapture
is that kind of change: object PCM gained the Dolby frame gain, the live
digests moved, and the pre-clip-gain archive hashes stayed in `provenance`.

This suite is distinct from the live PCM oracle at `d2939cd` and the external
204-case matrix. The latter's original overlay and raw captures were not
retained in this compact archive, so this runner does not claim to execute it.
The existing historical PCM gate, probes, comparison rules and expected outputs
are unchanged. These session captures cover F32 output and full observable
events for the listed scenarios; they do not substitute for CLI F64, native
adapter, private-fixture or all-platform coverage.
