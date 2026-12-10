//! The `crossdb-fuzz` tool (DB 6, JAM-733). See [`crossdb_fuzz::cli`] for its commands.
//!
//! This binary holds the fuzz targets (`src/targets/`); a fuzz build instruments it and the crates it tests, never the
//! engine library.

mod targets;

#[global_allocator]
static ALLOCATOR: crossdb_fuzz::alloc::Counting = crossdb_fuzz::alloc::Counting;

fn main() {
    std::process::exit(crossdb_fuzz::cli::main(targets::ALL));
}
