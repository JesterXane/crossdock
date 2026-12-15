// Generated from arch-scaffold template service/1 for registry. Edit freely: `arch-scaffold drift registry` compares it with the current template.
//! The rule test kit (arch-rulekit) on this service's own schema and descriptor: one cargo test per rule.
#![forbid(unsafe_code)]

#[test]
fn rule_1_boundaries() {
    arch_rulekit::boundary(env!("CARGO_MANIFEST_DIR"));
}

#[test]
fn rule_5_normalization() {
    arch_rulekit::normalization(env!("CARGO_MANIFEST_DIR"));
}

#[test]
fn rule_5_query_plans() {
    arch_rulekit::query_plans(env!("CARGO_MANIFEST_DIR"));
}

#[test]
fn rule_6_no_database_code() {
    arch_rulekit::no_database_code(env!("CARGO_MANIFEST_DIR"));
}
