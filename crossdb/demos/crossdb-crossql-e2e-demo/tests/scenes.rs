//! Every scene of the demo runs through the C ABI and each step does what it shows (decision 17).
#![forbid(unsafe_code)]

use crossdb_crossql_e2e_demo::{Db, SCENES, run_step};

#[test]
fn every_scene_does_what_it_shows() {
    let dir = std::env::temp_dir().join(format!("crossdb-e2e-scenes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // CrossDB's parser needs a larger stack than a test thread's default.
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(32 << 20)
            .spawn_scoped(s, || {
                let db = Db::open(&dir).expect("opens");
                let conn = db.connect().expect("connects");
                for scene in SCENES {
                    for step in scene.steps {
                        let o = run_step(&conn, step);
                        assert!(
                            o.ok,
                            "{}: {}: {:?} {:?}",
                            scene.title, step.text, o.lines, o.detail
                        );
                    }
                }
                conn.disconnect().expect("disconnects");
                db.close().expect("closes");
            })
            .expect("spawns")
            .join()
            .expect("no panic");
    });
    let _ = std::fs::remove_dir_all(&dir);
}
