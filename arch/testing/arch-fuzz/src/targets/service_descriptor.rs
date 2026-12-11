//! The service descriptor parser (`service.cxd`, formats 1 and 3). Property (rule 19, for our own formats): every input is
//! rejected with an error whose code is one of the format's codes, or is accepted and round-trips: writing the model
//! and parsing it again gives the same facts, and writing is then a fixed point.

use crate::Target;

pub const TARGET: Target = Target {
    name: "service-descriptor",
    run,
    accepts: |input| arch_descriptor::parse(input).is_ok(),
    dictionary: &[
        b"format: 1\n",
        b"format: 3\n",
        b"run:\n",
        b"runtime: ",
        b"entry: ",
        b"args:\n",
        b"env:\n",
        b"identity: ",
        b"cpu:\n",
        b"weight: ",
        b"quota: ",
        b"period: ",
        b"memory: ",
        b"pids: ",
        b"io-weight: ",
        b"ports:\n",
        b"syscalls:\n",
        b"static-native",
        b"dotnet-self-contained",
        b"kind: service\n",
        b"kind: library\n",
        b"kind: host\n",
        b"name: ",
        b"context: ",
        b"owner: ",
        b"tier: ",
        b"libraries:\n",
        b"services:\n",
        b"stores:\n",
        b"publishes:\n",
        b"consumes:\n",
        b"slo:\n",
        b"  - ",
        b"    ",
        b"from: ",
        b"mode: sync",
        b"mode: async",
        b"pattern: acl",
        b"api: ",
        b"events: ",
        b"reason: ",
        b"deadline: ",
        b"policy: ",
        b"fallback: ",
        b"no-fallback: ",
        b"availability: ",
        b"latency: p99 ",
        b"relational: ",
        b"event: ",
        b" v1",
        b"ms",
        b"s",
        b"%",
        b".",
        b", ",
        b"\"",
        b"\\",
        b" #",
        b"\t",
        b"\r\n",
        b"\r",
        b"\n",
        b":",
        b"-",
        b"\xef\xbb\xbf",
        b"\xc3\xa9",
    ],
    values: &[
        b"1",
        b"2",
        b"3",
        b"0",
        b"service",
        b"library",
        b"host",
        b"pim",
        b"crossdock-core",
        b"x-1_y",
        b"\"quoted \\\"text\\\"\"",
        b"Free text # with a comment",
        b"caf\xc3\xa9",
        b"ItemCreated v1",
        b"PimHttp v1 http",
        b"A v65535",
        b"A v0",
        b"200ms",
        b"3600s",
        b"3601s",
        b"99.9%",
        b"100%",
        b"100.0001%",
        b"p99 50ms",
        b"p99.9 1s",
        b"sync",
        b"async",
        b"acl",
        b"ohs",
        b"conformist",
        b"partnership",
        b"published-language",
        b"E v1, F v2",
        b"E v1,F v2",
        b"\"\"",
    ],
    max_len: arch_descriptor::MAX_LEN + 16,
};

pub fn run(input: &[u8]) {
    match arch_descriptor::parse(input) {
        Err(e) => assert!(
            arch_descriptor::code::ALL.contains(&e.code),
            "unknown error code {:?}",
            e.code
        ),
        Ok(mut d) => {
            let written = arch_descriptor::write(&d);
            let mut again = arch_descriptor::parse(written.as_bytes())
                .unwrap_or_else(|e| panic!("the writer's output fails to parse: {e}\n{written}"));
            assert_eq!(
                arch_descriptor::write(&again),
                written,
                "writing is not a fixed point"
            );
            d.clear_positions();
            again.clear_positions();
            assert_eq!(d, again, "the model changed through write and parse");
        }
    }
}
