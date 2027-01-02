//! The program of these tests: Boards as it is, at the time of the test that started it.

use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::sync::Arc;

use wrapt_core::time::{Clock, ManualClock, SystemClock, Timestamp};

/// Where the program reads the time.
const CLOCK: &str = "BOARDS_TEST_CLOCK";

/// The time of a test: its microseconds in a file.
#[derive(Debug)]
struct TestClock(File);

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        let mut bytes = [0; 8];
        self.0.read_exact_at(&mut bytes, 0).unwrap();
        Timestamp::from_microsecond(i64::from_le_bytes(bytes)).unwrap()
    }
}

/// Writes the time of `clock` into `file`, now and whenever it changes.
pub(crate) fn follow(clock: &ManualClock, file: &Path) {
    let file = File::create(file).unwrap();
    clock.tell(move |now| {
        file.write_all_at(&now.as_microsecond().to_le_bytes(), 0)
            .unwrap();
    });
}

/// The script in the package that becomes the program. It has the time in `clock`, or the real one.
pub(crate) fn script(clock: Option<&Path>) -> String {
    let clock = clock.map(|file| format!("{CLOCK}='{}' ", file.display()));
    format!(
        "{}exec '{}' --exact program::boards_in_a_program --ignored --nocapture",
        clock.unwrap_or_default(),
        std::env::current_exe().unwrap().display(),
    )
}

/// Not a test: the program.
#[test]
#[ignore = "started by the tests"]
fn boards_in_a_program() {
    let clock: Arc<dyn Clock> = match std::env::var(CLOCK) {
        Ok(file) => Arc::new(TestClock(File::open(file).unwrap())),
        Err(_) => Arc::new(SystemClock),
    };
    let _ = wrapt_plugin_runtime::run_at(clock, wrapt_plugin_boards::register);
}
