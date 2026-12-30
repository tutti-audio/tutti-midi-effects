# tutti-midi-effects

[![CI](https://github.com/tutti-audio/tutti-midi-effects/actions/workflows/ci.yml/badge.svg)](https://github.com/tutti-audio/tutti-midi-effects/actions/workflows/ci.yml)
[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![rust 1.100+](https://img.shields.io/badge/rust-1.100%2B-orange.svg)](https://github.com/tutti-audio/tutti-midi-effects/blob/main/Cargo.toml)

MIDI effects without an audio graph: give them packets, read the packets that come out.

- Transpose, move channels, filter and shape how hard keys feel.
- Arpeggiate, repeat and echo notes, at your own speed or in time with a song.
- Play clips and record them, and send clock and time code.
- Effects do not allocate once made. `no_std`, no threads.

This repository also has [`tutti-voice-allocation`](https://github.com/tutti-audio/tutti-midi-effects/tree/main/crates/tutti-voice-allocation), a crate of its own that decides which voices a synthesizer or sampler starts, releases and steals for each message.

For the same effects as nodes of a graph, see [`tutti-nodes-midi`](https://github.com/tutti-audio/tutti-nodes/tree/main/crates/tutti-nodes-midi).

## Example

```toml
[dependencies]
tutti-midi-effects = { git = "https://github.com/tutti-audio/tutti-midi-effects" }
```

A transposer moves a Note On up seven semitones:

```rust
use tutti_midi_effects::tutti_ump::Ump;
use tutti_midi_effects::{Transpose, Transposition};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut transpose = Transpose::new(64, Transposition(7));
    let mut out = Vec::new();
    // A MIDI 1.0 Note On of note 60 (hex 3C) on the first channel.
    transpose.receive(Ump::masked([0x2090_3C64, 0, 0, 0]), |packet| {
        out.push(packet);
        true
    });
    assert_eq!(out, [Ump::masked([0x2090_4364, 0, 0, 0])]); // note 67
    Ok(())
}
```

The [documentation of the crate](https://github.com/tutti-audio/tutti-midi-effects/blob/main/src/lib.rs) says which effect to use for what. Build it with `cargo doc --open`.

The `serde` feature saves the settings of the effects and of a MIDI clip. The crate is `no_std` with `alloc`, and needs Rust 1.100 or later; that minimum is raised only in a minor release.

## License

Licensed under either of [Apache License, Version 2.0](https://github.com/tutti-audio/tutti-midi-effects/blob/main/LICENSE-APACHE) or [MIT license](https://github.com/tutti-audio/tutti-midi-effects/blob/main/LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
