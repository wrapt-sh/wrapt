//! The program of these tests: Tasks as it is, at the time of the test that started it, and with
//! every method of the service for a test that makes its own beginning.

use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::sync::Arc;

use wrapt_core::time::{Clock, ManualClock, SystemClock, Timestamp};
use wrapt_plugin_runtime::Provided;
use wrapt_tasks_api::serve_tasks_service;

/// Where the program reads the time.
const CLOCK: &str = "TASKS_TEST_CLOCK";

/// The contract with every method. The one that Wrapt and other plugins get has fewer.
pub(crate) const WHOLE: &str = "tasks_whole";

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
        "{}exec '{}' --exact program::tasks_in_a_program --ignored --nocapture",
        clock.unwrap_or_default(),
        std::env::current_exe().unwrap().display(),
    )
}

/// Not a test: the program.
#[test]
#[ignore = "started by the tests"]
fn tasks_in_a_program() {
    let clock: Arc<dyn Clock> = match std::env::var(CLOCK) {
        Ok(file) => Arc::new(TestClock(File::open(file).unwrap())),
        Err(_) => Arc::new(SystemClock),
    };
    let _ = wrapt_plugin_runtime::run_at(clock, |plugin| {
        wrapt_plugin_tasks::register(plugin);
        let whole = Provided {
            name: WHOLE,
            version: 1,
            reads: &["get", "validate_origin", "changed_since", "code_links"],
            writes: &[
                "create",
                "update",
                "update_suggestion",
                "delete",
                "restore",
                "archive",
                "unarchive",
                "move_task",
                "accept",
                "dismiss",
                "set_visibility",
                "clear_source_excerpt",
                "edit_description",
                "add_relation",
                "remove_relation",
                "subscribe",
                "unsubscribe",
                "batch_update",
            ],
        };
        plugin.contract_with(whole, |host| {
            let tasks = wrapt_plugin_tasks::service(host);
            Arc::new(move |cx, method, arguments| {
                let tasks = tasks.clone();
                Box::pin(
                    async move { serve_tasks_service(&*tasks, &cx, &method, &arguments).await },
                )
            })
        });
    });
}
