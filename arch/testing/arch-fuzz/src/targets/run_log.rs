//! The run log reader (format 1; wiki ARCH-Run-Log-Format). Property (rule 19, for our own formats): every input is
//! refused with one of the format's header error codes, or reads to a header, records and a torn tail such that the
//! header and records re-encode to exactly the input's bytes before the torn tail.

use crate::Target;
use arch_run::runlog;

pub const TARGET: Target = Target {
    name: "run-log",
    run,
    accepts: |input| runlog::read(input).is_ok_and(|l| l.torn_tail == 0),
    dictionary: &[
        b"CXRL",
        b"\x01\x00",
        b"\x00\x00\x00\x00",
        b"\xff\xff\xff\xff",
        b"\x00\x00\x01\x00",
        b"\x01\x00\x01\x00",
        b"\x01\x00\x00\x00",
        b"\x02\x00\x00\x00",
        b"\x03\x00\x00\x00",
        b"\x04\x00\x00\x00",
        b"\x05\x00\x00\x00",
        b"\x08\x00\x00\x00",
        b"\n",
    ],
    values: &[],
    max_len: 1 << 18,
};

pub fn run(input: &[u8]) {
    match runlog::read(input) {
        Err(e) => assert!(
            runlog::CODES.contains(&e.code()),
            "unknown error code {:?}",
            e.code()
        ),
        Ok(log) => {
            assert!(log.torn_tail <= input.len());
            let good = input.len() - log.torn_tail;
            assert_eq!(
                runlog::encode(&log.header, &log.records).expect("a read header re-encodes"),
                &input[..good],
                "round trip differs"
            );
            for (i, r) in log.records.iter().enumerate() {
                assert_eq!(r.seq, i as u64 + 1, "records are numbered from 1");
            }
        }
    }
}
