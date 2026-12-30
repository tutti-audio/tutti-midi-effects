# Contributing to tutti-midi-effects

## What belongs here

An effect that takes MIDI packets and gives MIDI packets, as plain values: no thread, clock, I/O,
wait or audio graph. Beside the effects, which are the package of the root, `crates/` holds
`tutti-voice-allocation`: what each message does to an instrument's voices, on the same terms. An effect that follows the song reads a `Transport` of
[tutti-timeline](https://github.com/tutti-audio/tutti-timeline). What a message means belongs to
[tutti-midi-spec](https://github.com/tutti-audio/tutti-midi-spec), and the same effects as nodes
of a graph are
[tutti-nodes-midi](https://github.com/tutti-audio/tutti-nodes/tree/main/crates/tutti-nodes-midi).

An effect allocates only when it is made. Its other calls may run in an audio callback. The
recorder and `InputState` keep what comes, so they allocate and stay off that thread.

## Checks

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo clippy --workspace --all-targets --no-default-features --locked -- -D warnings
cargo test --workspace --all-features --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features --locked
cargo deny --workspace check
ci/check-revisions.sh Cargo.lock
ci/check-revisions-test.sh
```

`.github/workflows/ci.yml` also checks each crate alone with its own features, and builds for `wasm32-unknown-unknown`, `x86_64-unknown-none` and
`thumbv7em-none-eabihf`, with no features and with all of them. The last of these has no std and
no 64-bit atomics, so keep both out. CI checks the lower bound of each dependency and the list
of files in each package, too.

The README's Rust example is compiled and run by `cargo test`.

## Benches

`cargo bench --bench chase` measures what a chase costs an audio callback.

## Dependencies

The sibling tutti-audio repositories are git dependencies, pinned by revision. `Cargo.lock`
takes one revision of each repository, or the types do not unify; `ci/check-revisions.sh`
checks it.

## Minimum Rust version

Rust 1.100, the toolchain `rust-toolchain.toml` pins. Raising it is a minor release.

## Releasing

The sibling crates are git dependencies until they are published, and crates.io refuses a
crate with a git dependency, so the crates of tutti-units, tutti-rt, tutti-timeline and
tutti-midi-spec are published first.
