//! Gates for points with no server IPC to intercept, included only under cfg(test).
use std::{env, fs, path::Path, thread, time::Duration};

pub(super) fn pause(home: &Path, point: &str) {
    if env::var("PANDA_TEST_TRANSITION_POINT").as_deref() == Ok(point) {
        fs::write(home.join("reached"), point).unwrap();
        // The harness must SIGKILL this process. Bound the wait even if the
        // harness vanishes; never continue the operation after a gate fires.
        thread::sleep(Duration::from_secs(30));
        panic!("transition harness did not kill at {point}");
    }
}
