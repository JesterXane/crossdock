//! The generated Rust of every snapshot schema, compiled. Each module includes what `build.rs` generated.

#![forbid(unsafe_code)]

pub mod kinds {
    include!(concat!(env!("OUT_DIR"), "/types.rs"));
}

pub mod golden_queries {
    include!(concat!(env!("OUT_DIR"), "/queries-pipe.rs"));
}

pub mod policies {
    include!(concat!(env!("OUT_DIR"), "/policies-pipe.rs"));
}

pub mod returns_join {
    include!(concat!(env!("OUT_DIR"), "/query-returns-join.rs"));
}

pub mod pim {
    include!(concat!(env!("OUT_DIR"), "/pim.rs"));
}

pub mod messaging {
    include!(concat!(env!("OUT_DIR"), "/messaging.rs"));
}
