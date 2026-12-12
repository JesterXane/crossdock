//! Every scene of the demo does what it expects, so CI runs the demo (JAM-962 decision 14).

#![forbid(unsafe_code)]

#[test]
fn every_scene_passes() {
    for s in orm_codegen_demo::SCENES {
        assert!(orm_codegen_demo::scene(s), "scene {s}");
    }
}
