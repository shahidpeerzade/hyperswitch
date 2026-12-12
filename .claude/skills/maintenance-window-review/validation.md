# Validation: what works here, and what is unverified

All commands were run on Windows 11 in Git Bash, against Docker Desktop (WSL2, 10 GB memory, 2 GB swap)
with image `rust:1.100.1`.

- `MSYS_NO_PATHCONV=1` stops Git Bash from rewriting container paths.
- The repo is always mounted **read-only** at `/app`.
- The harness's `Cargo.toml` and `src/lib.rs` use absolute `/app/...` paths, so they only work inside
  the container.

Set the two paths once per shell, from the repository root:

```bash
REPO="<absolute path of the hyperswitch checkout, Windows form with forward slashes, e.g. C:/path/to/hyperswitch>"
HARNESS="$REPO/.claude/skills/maintenance-window-review/harness"
```

`REPO` must be the Windows form with forward slashes (`C:/...`): that is the form the recorded runs
passed to `docker run -v`. In Git Bash, `pwd -W` run from the repository root prints the path in this
form, so `REPO="$(pwd -W)"` sets it. Do not use the `/c/...` form that plain `pwd` prints: it was not
used in the recorded runs.

**Path note:** results were recorded with the harness in the session scratchpad. The bundled copy is
byte-identical, but has **not yet been run from `$HARNESS`**. Record the first run here.

**Docker volumes:** `hs-mw-cargo-registry`, `hs-mw-cargo-git` and `hs-mw-target` were already
populated, which is what makes `--network none --offline` work. Populating them on a fresh machine is
**unverified**. Never delete them without approval.

## 1. Harness pre-checks (compiles nothing)

Checks dependency resolution, workspace inheritance, that no diesel/router/protoc crates are in the
graph, that every lock entry matches `/app/Cargo.lock`, and the masking patch revision.

```bash
MSYS_NO_PATHCONV=1 docker run --rm --name hs-mw-verify --network none --memory 2g \
  -v "$REPO:/app:ro" -v "$HARNESS:/harness" \
  -v hs-mw-cargo-registry:/usr/local/cargo/registry -v hs-mw-cargo-git:/usr/local/cargo/git \
  -w /harness rust:1.100.1 bash /harness/verify.sh
```

Recorded: `== RESULT: ALL CHECKS PASSED` (552/552 lock entries matched). When recorded, the script ran
from `/scripts`, not `/harness`.

## 2. Unit tests of the pure module

```bash
MSYS_NO_PATHCONV=1 docker run --rm --name hs-mw-test --network none \
  --memory 9g --memory-swap 9g \
  -v "$REPO:/app:ro" -v "$HARNESS:/harness" \
  -v hs-mw-cargo-registry:/usr/local/cargo/registry -v hs-mw-cargo-git:/usr/local/cargo/git \
  -v hs-mw-target:/target \
  -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS=1 -w /harness rust:1.100.1 \
  bash -c 'cargo test --offline --locked -j 1; rc=$?; echo "memory.peak: $(cat /sys/fs/cgroup/memory.peak)"; grep oom_kill /sys/fs/cgroup/memory.events; exit $rc'
```

Recorded: `test result: ok. 46 passed; 0 failed`, memory peak 454107136 bytes, `oom_kill 0`. The only
warning is the upstream future-incompatibility note for `num-bigint-dig`.

## 3. Clippy on the harness (workspace lints, `-D warnings`)

```bash
MSYS_NO_PATHCONV=1 docker run --rm --name hs-mw-clippy --memory 9g --memory-swap 9g \
  -v "$REPO:/app:ro" -v "$HARNESS:/harness" \
  -v hs-mw-cargo-registry:/usr/local/cargo/registry -v hs-mw-cargo-git:/usr/local/cargo/git \
  -v hs-mw-target:/target \
  -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS=1 -w /harness rust:1.100.1 \
  bash -c 'rustup component add clippy && cargo clippy --offline --locked -j 1 --all-targets -- -D warnings'
```

Recorded: passed (clippy 0.1.100). Run before the last `payments.rs` log change. That change did not
touch the module or its tests.

## 4. Formatting (the CI command, nightly rustfmt)

Needs network, because it installs nightly in a throwaway container. It checks the whole workspace,
including `payments.rs`.

```bash
MSYS_NO_PATHCONV=1 docker run --rm --name hs-mw-fmt --memory 4g \
  -v "$REPO:/app:ro" \
  -v hs-mw-cargo-registry:/usr/local/cargo/registry -v hs-mw-cargo-git:/usr/local/cargo/git \
  -w /app rust:1.100.1 bash -c '
rustup toolchain install nightly --profile minimal --component rustfmt >/dev/null &&
rustfmt +nightly --version && cargo +nightly fmt --all --check; echo "exit=$?"'
```

Recorded: `exit=0`, 0 files with differences (rustfmt 1.12.0-nightly cb1dc3302d 2026-12-11), after the
last log change. Formatting checks parse the code; they do **not** prove it compiles.

## 5. Whitespace

```bash
git diff --check   # recorded: exit 0
```

## What the checks above do NOT prove

- **Compilation of `payments.rs`.** The harness never compiles `payments.rs`: there is no type
  checking of steps 0-2 or the loader, and no check of the `#[cfg(feature = "v1")]` gating.
- **MSRV.** Behaviour on Rust 1.94.1 is not tested.
- **Runtime behaviour.** There is no evidence of real routing, retry or log behaviour.

## Unverified: the full router

| Item | State |
|---|---|
| `cargo check -p router --lib` (local Docker, `-j 1`) | **Failed:** diesel exceeded a 9 GB cap (`oom_kill 1`, exit 101). Do not retry locally without approval. |
| `.github/workflows/tmp-router-check.yml` | Runs `cargo check -p router --lib --locked -j 1` on `ubuntu-24.04` when `feature/custom-routing` is pushed. **Never run.** |
| `cargo test -p router --lib maintenance_window` | Never run. |
| `RUSTFLAGS="-D warnings" just clippy` and `just clippy fred` (CI v1 Clippy) | Never run. Needs a machine that can build the router. |
| Demo payment / logs (IMPLEMENTATION_PLAN.md section 7) | Never run. |

## Reporting rules

- Quote the command and the result line (`test result: ...`, `exit=...`). Never paraphrase it as success.
- A harness pass is reported as "pure module: N tests passed", never as "tests pass" or "the build passes".
- After any change to `maintenance_window.rs` or its tests, rerun checks 2-4 before claiming results.
- After any change to `payments.rs`, only check 4 (fmt) can be rerun here; compilation remains unverified.
- If a check fails, stop and report the output. Do not improvise a workaround without approval.
