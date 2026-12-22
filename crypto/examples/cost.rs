//! Size and speed of the two recipient kinds: `cargo run --release --example cost`.
use std::hint::black_box;
use std::time::Instant;

use dyson_crypto::{Identity, RecipientKind, open_armored, seal_armored};

fn main() {
    const ROUNDS: u32 = 2_000;
    for kind in RecipientKind::ALL {
        let id = Identity::generate(kind);
        let to = id.recipient();
        for len in [64usize, 4_096, 262_144] {
            let plain = vec![7u8; len];
            let rounds = if len > 100_000 { ROUNDS / 10 } else { ROUNDS };
            let mut bytes = 0;
            let start = Instant::now();
            for _ in 0..rounds {
                bytes += black_box(seal_armored(&to, &plain).unwrap()).len();
            }
            let seal = start.elapsed() / rounds;
            let sealed = seal_armored(&to, &plain).unwrap();
            let start = Instant::now();
            for _ in 0..rounds {
                black_box(open_armored(&id, sealed.as_bytes()).unwrap());
            }
            let open = start.elapsed() / rounds;
            println!(
                "{kind:15} plain={len:6} sealed={:6} seal={seal:?} open={open:?}",
                bytes / rounds as usize
            );
        }
    }
}
