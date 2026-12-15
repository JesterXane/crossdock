// Generated from arch-scaffold template service/1 for registry. Edit freely: `arch-scaffold drift registry` compares it with the current template.
//! Generates the service's problem type constants from problems.cxp (wiki ARCH-Problem-Catalog-Format).
#![forbid(unsafe_code)]

fn main() {
    arch_problems::build();
}
