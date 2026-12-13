//! The golden Rust of format 2's `streams.cxi` (ARCH 7, JAM-674): the sync trait's streaming methods, with
//! `Box<dyn Iterator>` for a streamed result or parameter (decision 18), implemented and called through `dyn`.
#![forbid(unsafe_code)]

#[rustfmt::skip]
#[path = "../../../crates/arch-idl/golden/idl/v2/streams.rs"]
mod contract;

pub use contract::*;

use contract_kernel::{IdempotencyKey, Page};
use crossdb_types::uuid::Uuid;

fn reading(n: u8) -> Reading {
    Reading {
        sensor: "s1".into(),
        value: f64::from(n),
        stream: None,
    }
}

struct Fake;

impl Telemetry for Fake {
    fn watch(&self, sensor: String) -> Box<dyn Iterator<Item = Reading>> {
        assert_eq!(sensor, "s1");
        Box::new((1..=3).map(reading))
    }

    fn watch_checked(
        &self,
        sensor: String,
        _stream: Option<bool>,
    ) -> Result<Box<dyn Iterator<Item = Reading>>, StreamError> {
        if sensor == "s1" {
            Ok(Box::new((1..=2).map(reading)))
        } else {
            Err(StreamError {
                code: StreamErrorCode::UnknownSensor,
            })
        }
    }

    fn pages(&self, size: i32) -> Box<dyn Iterator<Item = Page<Reading>>> {
        let page = Page {
            items: (1..=u8::try_from(size).unwrap()).map(reading).collect(),
            next_cursor: None,
        };
        Box::new(std::iter::once(page))
    }

    fn upload(&self, readings: Box<dyn Iterator<Item = Reading>>) -> Summary {
        Summary {
            count: i64::try_from(readings.count()).unwrap(),
        }
    }

    fn upload_checked(
        &self,
        readings: Box<dyn Iterator<Item = Reading>>,
    ) -> Result<Summary, StreamErrorCode> {
        let all: Vec<Reading> = readings.collect();
        if all.iter().any(|r| r.sensor != "s1") {
            return Err(StreamErrorCode::UnknownSensor);
        }
        Ok(Summary {
            count: i64::try_from(all.len()).unwrap(),
        })
    }

    fn replay(&self, key: IdempotencyKey, _sensor: String) -> Box<dyn Iterator<Item = Reading>> {
        assert_eq!(key.value, Uuid([7; 16]));
        Box::new(std::iter::once(reading(9)))
    }

    fn latest(&self, sensor: String) -> Option<Reading> {
        (sensor == "s1").then(|| reading(5))
    }
}

#[test]
fn every_streaming_form_is_implemented_and_called_through_dyn() {
    let t: &dyn Telemetry = &Fake;
    assert_eq!(t.watch("s1".into()).count(), 3);
    assert_eq!(t.watch_checked("s1".into(), Some(true)).unwrap().count(), 2);
    assert_eq!(
        t.watch_checked("s2".into(), None).err().unwrap().code,
        StreamErrorCode::UnknownSensor
    );
    assert_eq!(t.pages(4).next().unwrap().items.len(), 4);
    assert_eq!(t.upload(Box::new((1..=5).map(reading))).count, 5);
    let foreign = Reading {
        sensor: "s9".into(),
        ..reading(1)
    };
    assert_eq!(
        t.upload_checked(Box::new(std::iter::once(foreign))),
        Err(StreamErrorCode::UnknownSensor)
    );
    let key = IdempotencyKey {
        value: Uuid([7; 16]),
    };
    assert_eq!(t.replay(key, "s1".into()).next().unwrap().value, 9.0);
    assert_eq!(t.latest("s1".into()).unwrap().value, 5.0);
}

// The command constant the generator writes for a server-streaming `@command`.
const _: () = assert!(TELEMETRY_REPLAY_IS_COMMAND);
