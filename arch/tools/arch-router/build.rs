//! Generates the router's problem constants from problems.cxp (wiki ARCH-Problem-Catalog-Format).
#![forbid(unsafe_code)]

fn main() {
    arch_problems::build();
}
