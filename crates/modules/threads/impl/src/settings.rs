//! Runtime gate and capacity settings (plan D19 and module author guide §11).
//!
//! Keys are validated one at a time, so admission never assumes a relation between them: it
//! reserves `min(loop_reserved, max_running)` slots for loop runs and never a negative cap.

use wrapt_core::FieldError;
use wrapt_settings::{Gate, SettingKey, SettingSpec};

/// Client-visible kill switch, on by default and enforced first by every service operation.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("threads.enabled", Gate::on);
/// Minutes a thread may sit idle with nobody present before it is suspended (10 through 240).
pub const IDLE_SUSPEND_MINUTES: SettingKey<u32> =
    SettingKey::new("threads.idle_suspend_minutes", || 30);
/// The most sandboxes that may hold or be about to hold a VM at once (1 through 200).
pub const MAX_RUNNING: SettingKey<u32> = SettingKey::new("threads.max_running", || 60);
/// Slots kept for loop runs out of `max_running` (0 through 200).
pub const LOOP_RESERVED: SettingKey<u32> = SettingKey::new("threads.loop_reserved", || 10);
/// Admin switch for the Codex agent; on by default since AG6c passed ADR-0052's entry gate.
pub const CODEX_ENABLED: SettingKey<bool> = SettingKey::new("threads.codex_enabled", || true);
/// Admin switch for the OpenCode agent (ADR-0118 OS5c-1). On by default, like Codex: nothing runs
/// until an admin adds an Anthropic or OpenAI API-key account.
pub const OPENCODE_ENABLED: SettingKey<bool> = SettingKey::new("threads.opencode_enabled", || true);

/// The agent a new thread uses when the request names none: `claude`, `codex` or `opencode`.
pub const DEFAULT_AGENT: SettingKey<String> =
    SettingKey::new("threads.default_agent", || "claude".to_owned());
/// The sandbox size a new thread gets when the request names none: `2x8`, `4x16` or `8x32`.
pub const DEFAULT_SIZE_SETTING: SettingKey<String> =
    SettingKey::new("threads.default_size", || "4x16".to_owned());

/// The instance default runner profile (OS4b, ADR-0117 section 5). Never written (or null): the
/// enabled profile named `default`, when there is one. A name: that profile. The empty string is an
/// explicit "none" (threads cannot start until an admin chooses one).
pub const DEFAULT_RUNNER: SettingKey<Option<String>> =
    SettingKey::new("threads.default_runner", || None);

fn bounded(value: u32, min: u32, max: u32, what: &str) -> Result<(), Vec<FieldError>> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "out_of_range",
            format!("{what} must be between {min} and {max}."),
        )])
    }
}

fn idle_minutes(value: &u32) -> Result<(), Vec<FieldError>> {
    bounded(*value, 10, 240, "Idle suspend minutes")
}

fn max_running(value: &u32) -> Result<(), Vec<FieldError>> {
    bounded(*value, 1, 200, "Maximum running threads")
}

fn loop_reserved(value: &u32) -> Result<(), Vec<FieldError>> {
    bounded(*value, 0, 200, "Slots reserved for loop runs")
}

#[allow(clippy::ptr_arg)] // the validator type is `fn(&String)`
fn default_agent(value: &String) -> Result<(), Vec<FieldError>> {
    if matches!(value.as_str(), "claude" | "codex" | "opencode") {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "invalid_value",
            "The default agent must be claude, codex or opencode.",
        )])
    }
}

#[allow(clippy::ptr_arg)] // the validator type is `fn(&String)`
fn default_size(value: &String) -> Result<(), Vec<FieldError>> {
    if matches!(value.as_str(), "2x8" | "4x16" | "8x32") {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "invalid_value",
            "The default size must be 2x8, 4x16 or 8x32; the largest size is for administrators.",
        )])
    }
}

/// Runtime settings registered by the root-owned Threads adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the Threads module")
            .build(),
        IDLE_SUSPEND_MINUTES
            .spec()
            .description("Minutes of idleness with nobody present before a thread is suspended")
            .validate(idle_minutes)
            .build(),
        MAX_RUNNING
            .spec()
            .description("Maximum sandboxes running or about to run at once")
            .validate(max_running)
            .build(),
        LOOP_RESERVED
            .spec()
            .description("Sandbox slots kept for loop runs out of the maximum")
            .validate(loop_reserved)
            .build(),
        CODEX_ENABLED
            .spec()
            .description("Allow starting threads with the Codex agent")
            .build(),
        OPENCODE_ENABLED
            .spec()
            .description(
                "Allow starting threads with the OpenCode agent (it uses API-key accounts)",
            )
            .build(),
        DEFAULT_AGENT
            .spec()
            .admin_only(true)
            .description(
                "The agent a new thread uses when none is chosen: claude, codex or opencode",
            )
            .validate(default_agent)
            .build(),
        DEFAULT_SIZE_SETTING
            .spec()
            .admin_only(true)
            .description(
                "The sandbox size a new thread gets when none is chosen: 2x8, 4x16 or 8x32",
            )
            .validate(default_size)
            .build(),
        DEFAULT_RUNNER
            .spec()
            .admin_only(true)
            .description(
                "The runner profile a new thread uses when none is chosen; empty means none",
            )
            .build(),
        crate::runner::local::spec(),
        crate::runner::local::status_spec(),
        crate::runner::lima::spec(),
        crate::runner::lima::status_spec(),
    ]
}

/// Slots interactive threads may not use: `min(loop_reserved, max_running)`, so a reserve larger
/// than the cap leaves nothing to interactive threads instead of a negative number.
#[must_use]
pub fn reserved_slots(loop_reserved: u32, max_running: u32) -> u32 {
    loop_reserved.min(max_running)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_are_inclusive() {
        assert!(idle_minutes(&10).is_ok() && idle_minutes(&240).is_ok());
        assert!(idle_minutes(&9).is_err() && idle_minutes(&241).is_err());
        assert!(max_running(&1).is_ok() && max_running(&200).is_ok());
        assert!(max_running(&0).is_err() && max_running(&201).is_err());
        assert!(loop_reserved(&0).is_ok() && loop_reserved(&200).is_ok());
        assert!(loop_reserved(&201).is_err());
    }

    #[test]
    fn the_reserve_never_exceeds_the_cap() {
        assert_eq!(reserved_slots(10, 60), 10);
        assert_eq!(reserved_slots(10, 3), 3);
        assert_eq!(reserved_slots(0, 3), 0);
    }

    #[test]
    fn defaults_and_registration() {
        assert!(CODEX_ENABLED.default_value());
        assert!(OPENCODE_ENABLED.default_value());
        let specs = settings();
        let keys: Vec<_> = specs.iter().map(|s| s.key().to_owned()).collect();
        assert_eq!(
            keys,
            [
                "threads.enabled",
                "threads.idle_suspend_minutes",
                "threads.max_running",
                "threads.loop_reserved",
                "threads.codex_enabled",
                "threads.opencode_enabled",
                "threads.default_agent",
                "threads.default_size",
                "threads.default_runner",
                "threads.local_runner",
                "threads.local_runner_status",
                "threads.lima_runner",
                "threads.lima_runner_status"
            ]
        );
    }
}
