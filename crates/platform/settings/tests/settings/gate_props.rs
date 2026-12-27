//! Stable, sticky and independent gate rollouts (KR11 D5).

use proptest::prelude::*;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_settings::{Gate, bucket};

fn rollout(percentage: u8) -> Gate {
    Gate {
        percentage,
        ..Gate::off()
    }
}

proptest! {
    #[test]
    fn bucket_is_deterministic_and_in_range(key in r"[a-z]{1,12}\.[a-z]{1,12}", user in any::<u128>()) {
        let user = Uuid::from_u128(user);
        let first = bucket(&key, user);
        prop_assert!(first < 10_000);
        prop_assert_eq!(first, bucket(&key, user));
    }

    #[test]
    fn increasing_a_percentage_keeps_every_enabled_user(
        key in r"[a-z]{1,12}\.[a-z]{1,12}", user in any::<u128>(),
        a in 0u8..=100, b in 0u8..=100,
    ) {
        let user = Uuid::from_u128(user);
        let low = rollout(a.min(b));
        let high = rollout(a.max(b));
        prop_assert!(!low.is_on_for(&key, user, &[]) || high.is_on_for(&key, user, &[]));
    }

    #[test]
    fn zero_is_never_on_and_one_hundred_is_always_on(key in r"[a-z]{1,12}\.[a-z]{1,12}", user in any::<u128>()) {
        let user = Uuid::from_u128(user);
        prop_assert!(!rollout(0).is_on_for(&key, user, &[]));
        prop_assert!(rollout(100).is_on_for(&key, user, &[]));
    }
}

// Each case hashes 10,000 random users. A few cases keep these statistical checks quick,
// while the three-point tolerance is far wider than ordinary sampling variation.
proptest! {
    #![proptest_config(ProptestConfig::with_cases(4))]

    #[test]
    fn distribution_tracks_the_requested_percentage(
        key in r"[a-z]{1,12}\.[a-z]{1,12}", percentage in 0u8..=100,
        users in prop::collection::vec(any::<u128>(), 10_000),
    ) {
        let gate = rollout(percentage);
        let on = users.iter().filter(|user| gate.is_on_for(&key, Uuid::from_u128(**user), &[])).count();
        prop_assert!(on.abs_diff(usize::from(percentage) * 100) <= 300, "{on} of 10,000 at {percentage}%");
    }

    #[test]
    fn different_keys_have_independent_half_rollouts(
        suffix in r"[a-z]{1,12}", users in prop::collection::vec(any::<u128>(), 10_000),
    ) {
        let first_key = format!("tasks.a_{suffix}");
        let second_key = format!("tasks.b_{suffix}");
        let gate = rollout(50);
        let both = users.iter().filter(|user| {
            let user = Uuid::from_u128(**user);
            gate.is_on_for(&first_key, user, &[]) && gate.is_on_for(&second_key, user, &[])
        }).count();
        prop_assert!(both.abs_diff(2_500) <= 300, "{both} of 10,000 in both gates");
    }
}

#[test]
fn listed_users_and_all_apply_to_every_non_system_principal_kind() {
    let user = Uuid::from_u128(42);
    let other = Uuid::from_u128(43);
    let gate = Gate {
        users: vec![user],
        ..Gate::off()
    };
    for kind in [
        PrincipalKind::Session,
        PrincipalKind::Pat,
        PrincipalKind::Agent,
        PrincipalKind::ServiceAccount,
        PrincipalKind::Ticket,
        PrincipalKind::System,
    ] {
        let principal = Principal::new(UserId::from_uuid(user), Role::Member, kind);
        assert!(gate.is_on("tasks.enabled", &principal), "{kind:?}");
        let principal = Principal::new(UserId::from_uuid(other), Role::Member, kind);
        assert!(!gate.is_on("tasks.enabled", &principal), "{kind:?}");
        assert!(Gate::on().is_on("tasks.enabled", &principal), "{kind:?}");
    }
}

#[test]
fn listed_groups_use_principal_ids_after_the_user() {
    let user = Uuid::from_u128(42);
    let group = Uuid::from_u128(7);
    let principal = Principal::new(UserId::from_uuid(user), Role::Guest, PrincipalKind::Session)
        .with_groups([Uuid::from_u128(8), group]);
    let gate = Gate {
        groups: vec![group],
        ..Gate::off()
    };
    assert!(gate.is_on("tasks.enabled", &principal));
    assert!(!gate.is_on_for("tasks.enabled", user, &[]));
    // The first principal id is a user, and must never match the gate's groups.
    let gate = Gate {
        groups: vec![user],
        ..Gate::off()
    };
    assert!(!gate.is_on("tasks.enabled", &principal));
}

#[test]
fn system_principal_sees_all_only() {
    let mut system = Principal::system().with_groups([Uuid::from_u128(7)]);
    let gate = Gate {
        users: vec![system.user_id.as_uuid()],
        groups: vec![Uuid::from_u128(7)],
        percentage: 100,
        ..Gate::off()
    };
    assert!(!gate.is_on("tasks.enabled", &system));
    assert!(Gate::on().is_on("tasks.enabled", &system));
    // A session of the system user still uses its accountable user and groups.
    system.kind = PrincipalKind::Session;
    assert!(gate.is_on("tasks.enabled", &system));
}

#[test]
fn an_empty_principal_ids_list_does_not_panic() {
    let mut principal = Principal::new(
        UserId::from_uuid(Uuid::from_u128(42)),
        Role::Member,
        PrincipalKind::Session,
    );
    principal.principal_ids.clear();
    assert!(!Gate::off().is_on("tasks.enabled", &principal));
    assert!(rollout(100).is_on("tasks.enabled", &principal));
}
