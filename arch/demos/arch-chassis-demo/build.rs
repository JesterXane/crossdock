//! Generates the demo's problem type constants from problems.cxp (ARCH 5, JAM-672; wiki ARCH-Problem-Catalog-Format).
#![forbid(unsafe_code)]

fn main() {
    arch_problems::build();
}
