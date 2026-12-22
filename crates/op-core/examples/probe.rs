//! Prints the top results for each argument: `cargo run -p op-core --example probe -- "change dns" wifi`.
#![allow(clippy::print_stdout)]

use op_core::SearchIndex;
use op_core::index::WINDOWS_ENTRIES;
fn main() {
    let idx = SearchIndex::new(WINDOWS_ENTRIES.iter().copied());
    for q in std::env::args().skip(1) {
        println!("== {q}");
        for h in idx.search(&q, 6) {
            println!(
                "{:5} {} [{}] alt={:?} hl={:?}",
                h.score,
                h.entry.id,
                h.entry.title,
                h.alternates.iter().map(|a| a.id).collect::<Vec<_>>(),
                h.highlights
            );
        }
    }
}
