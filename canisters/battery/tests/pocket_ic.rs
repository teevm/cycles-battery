use candid::{decode_one, encode_args, encode_one, CandidType, Deserialize, Nat, Principal};
use pocket_ic::common::rest::RawEffectivePrincipal;
use pocket_ic::{PocketIc, PocketIcBuilder};
use std::path::PathBuf;
use std::time::Duration;

#[derive(CandidType, Deserialize, Clone, Debug)]
enum BalanceFetcher {
    DirectManagement,
    StatusProxy(Principal),
}

#[derive(CandidType, Deserialize, Clone, Debug)]
enum TopUpRule {
    Amount(Nat),
    TargetBalance(Nat),
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct CyclesCap {
    max_cycles: Nat,
    window_seconds: u64,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct TargetConfig {
    canister_id: Principal,
    poll_interval_secs: u64,
    min_cycles: Nat,
    top_up: TopUpRule,
    fetcher: BalanceFetcher,
    max_cycles_per_window: Option<CyclesCap>,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct BatteryConfig {
    min_battery_cycles: Nat,
    tick_interval_secs: u64,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct TargetStatus {
    config: TargetConfig,
    last_balance: Option<Nat>,
    last_balance_timestamp: Option<u64>,
    last_top_up_amount: Option<Nat>,
    last_top_up_timestamp: Option<u64>,
    last_error: Option<String>,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct ErrorEntry {
    timestamp: u64,
    canister_id: Option<Principal>,
    message: String,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct BatteryStatus {
    cycles: Nat,
    paused: bool,
    config: BatteryConfig,
    targets: Vec<TargetStatus>,
    recent_errors: Vec<ErrorEntry>,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct InitArgs {
    allowed_callers: Vec<Principal>,
}

type ApiResult = Result<(), String>;

fn wasm(name: &str) -> Vec<u8> {
    let target_dir = std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| "target".to_string());
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.push(target_dir);
    path.push("wasm32-unknown-unknown/release");
    path.push(format!("{name}.wasm"));
    std::fs::read(&path).unwrap_or_else(|err| {
        panic!(
            "missing {}: {err}. Build wasm first: cargo build --target wasm32-unknown-unknown --release",
            path.display()
        )
    })
}

fn pic() -> PocketIc {
    PocketIcBuilder::new().with_application_subnet().build()
}

fn controller() -> Principal {
    Principal::from_slice(&[1; 29])
}

fn outsider() -> Principal {
    Principal::from_slice(&[2; 29])
}

fn install(
    pic: &PocketIc,
    wasm: Vec<u8>,
    cycles: u128,
    controllers: Vec<Principal>,
    init: Vec<u8>,
) -> Principal {
    let id = pic.create_canister_with_settings(Some(controller()), None);
    pic.add_cycles(id, cycles);
    pic.install_canister(id, wasm, init, Some(controller()));
    pic.set_controllers(id, Some(controller()), controllers)
        .expect("set controllers");
    id
}

fn test_battery_config() -> BatteryConfig {
    BatteryConfig {
        min_battery_cycles: Nat::from(1_000_000u64),
        tick_interval_secs: 1,
    }
}

fn deploy_battery(pic: &PocketIc, cycles: u128) -> Principal {
    install(
        pic,
        wasm("battery"),
        cycles,
        vec![controller()],
        encode_one(Some(test_battery_config())).unwrap(),
    )
}

fn deploy_proxy(pic: &PocketIc) -> Principal {
    deploy_proxy_with_allowlist(pic, None)
}

fn deploy_proxy_with_allowlist(
    pic: &PocketIc,
    allowed_callers: Option<Vec<Principal>>,
) -> Principal {
    let init = match allowed_callers {
        Some(allowed_callers) => encode_one(Some(InitArgs { allowed_callers })).unwrap(),
        None => encode_one(Option::<InitArgs>::None).unwrap(),
    };
    install(
        pic,
        wasm("status_proxy"),
        2_000_000_000_000,
        vec![controller()],
        init,
    )
}

fn deploy_target(pic: &PocketIc, cycles: u128, extra_controllers: &[Principal]) -> Principal {
    let mut controllers = vec![controller()];
    controllers.extend_from_slice(extra_controllers);
    install(
        pic,
        wasm("test_target"),
        cycles,
        controllers,
        encode_one(()).unwrap(),
    )
}

fn update<T: CandidType + for<'de> Deserialize<'de>>(
    pic: &PocketIc,
    canister: Principal,
    sender: Principal,
    method: &str,
    args: Vec<u8>,
) -> T {
    let bytes = pic
        .update_call(canister, sender, method, args)
        .unwrap_or_else(|err| panic!("{method} failed: {err:?}"));
    decode_one(&bytes).unwrap_or_else(|err| panic!("decode {method}: {err}"))
}

fn query<T: CandidType + for<'de> Deserialize<'de>>(
    pic: &PocketIc,
    canister: Principal,
    sender: Principal,
    method: &str,
    args: Vec<u8>,
) -> T {
    let bytes = pic
        .query_call(canister, sender, method, args)
        .unwrap_or_else(|err| panic!("{method} query failed: {err:?}"));
    decode_one(&bytes).unwrap_or_else(|err| panic!("decode {method}: {err}"))
}

fn register(pic: &PocketIc, battery: Principal, config: TargetConfig) {
    let result: ApiResult = update(
        pic,
        battery,
        controller(),
        "register_target",
        encode_one(config).unwrap(),
    );
    result.expect("register_target");
}

fn status(pic: &PocketIc, battery: Principal) -> BatteryStatus {
    query(
        pic,
        battery,
        controller(),
        "status",
        encode_one(()).unwrap(),
    )
}

fn advance_and_tick(pic: &PocketIc, secs: u64) {
    pic.advance_time(Duration::from_secs(secs));
    for _ in 0..20 {
        pic.tick();
    }
}

fn target_config(
    canister_id: Principal,
    min_cycles: u128,
    top_up: TopUpRule,
    fetcher: BalanceFetcher,
) -> TargetConfig {
    TargetConfig {
        canister_id,
        poll_interval_secs: 1,
        min_cycles: Nat::from(min_cycles),
        top_up,
        fetcher,
        max_cycles_per_window: None,
    }
}

fn nat_u128(value: &Nat) -> u128 {
    value.0.to_string().parse().expect("nat fits in u128")
}

fn threshold_above(pic: &PocketIc, canister: Principal) -> u128 {
    pic.cycle_balance(canister).saturating_add(1)
}

#[test]
fn controller_only_auth_on_mutations() {
    let pic = pic();
    let battery = deploy_battery(&pic, 20_000_000_000_000);
    let target = deploy_target(&pic, 5_000_000_000_000, &[]);
    let config = target_config(
        target,
        1,
        TopUpRule::Amount(Nat::from(1_000u64)),
        BalanceFetcher::DirectManagement,
    );

    for sender in [Principal::anonymous(), outsider()] {
        for (method, args) in [
            ("register_target", encode_one(config.clone()).unwrap()),
            ("update_target", encode_one(config.clone()).unwrap()),
            ("remove_target", encode_one(target).unwrap()),
            ("pause", encode_one(()).unwrap()),
            ("resume", encode_one(()).unwrap()),
            ("set_config", encode_one(test_battery_config()).unwrap()),
        ] {
            let result = pic.update_call(battery, sender, method, args);
            assert!(
                result.is_err(),
                "{method} should reject non-controller {sender}"
            );
        }
    }

    register(&pic, battery, config);
    let snapshot = status(&pic, battery);
    assert_eq!(snapshot.targets.len(), 1);
}

#[test]
fn status_is_controller_only_and_survives_upgrade() {
    let pic = pic();
    let battery = deploy_battery(&pic, 20_000_000_000_000);
    let target = deploy_target(&pic, 5_000_000_000_000, &[]);
    let config = target_config(
        target,
        123,
        TopUpRule::TargetBalance(Nat::from(999u64)),
        BalanceFetcher::DirectManagement,
    );
    register(&pic, battery, config);

    let snapshot = status(&pic, battery);
    assert_eq!(snapshot.targets.len(), 1);
    assert_eq!(snapshot.targets[0].config.canister_id, target);

    for sender in [Principal::anonymous(), outsider()] {
        let result = pic.query_call(battery, sender, "status", encode_one(()).unwrap());
        assert!(
            result.is_err(),
            "status should reject non-controller {sender}"
        );
    }

    pic.upgrade_canister(
        battery,
        wasm("battery"),
        encode_one(Option::<BatteryConfig>::None).unwrap(),
        Some(controller()),
    )
    .expect("upgrade");

    let after = status(&pic, battery);
    assert_eq!(after.targets.len(), 1);
    assert_eq!(after.targets[0].config.canister_id, target);
    assert_eq!(after.targets[0].config.min_cycles, Nat::from(123u64));

    for sender in [Principal::anonymous(), outsider()] {
        let result = pic.query_call(battery, sender, "status", encode_one(()).unwrap());
        assert!(
            result.is_err(),
            "status should still reject non-controller {sender} after upgrade"
        );
    }
}

#[test]
fn status_proxy_tops_up_without_battery_being_controller() {
    let pic = pic();
    let proxy = deploy_proxy(&pic);
    let battery = deploy_battery(&pic, 50_000_000_000_000);
    let target = deploy_target(&pic, 3_000_000_000_000, &[proxy]);
    let threshold = threshold_above(&pic, target);

    assert!(
        !pic.get_controllers(target).contains(&battery),
        "battery must not be a controller of the target"
    );

    let top_up = 2_000_000_000_000u128;
    register(
        &pic,
        battery,
        target_config(
            target,
            threshold,
            TopUpRule::Amount(Nat::from(top_up)),
            BalanceFetcher::StatusProxy(proxy),
        ),
    );

    let before = pic.cycle_balance(target);
    advance_and_tick(&pic, 2);
    let after = pic.cycle_balance(target);
    assert!(
        after >= before + top_up - 100_000_000,
        "expected top-up via status_proxy, before={before} after={after}"
    );

    let snapshot = status(&pic, battery);
    let recorded = snapshot
        .targets
        .iter()
        .find(|item| item.config.canister_id == target)
        .expect("target in status");
    assert!(recorded.last_top_up_amount.is_some());
    assert!(recorded.last_balance.is_some());
}

#[test]
fn no_top_up_when_balance_above_threshold() {
    let pic = pic();
    let proxy = deploy_proxy(&pic);
    let battery = deploy_battery(&pic, 50_000_000_000_000);
    let target = deploy_target(&pic, 20_000_000_000_000, &[proxy]);

    register(
        &pic,
        battery,
        target_config(
            target,
            1,
            TopUpRule::Amount(Nat::from(1_000_000_000_000u64)),
            BalanceFetcher::StatusProxy(proxy),
        ),
    );

    advance_and_tick(&pic, 2);
    let snapshot = status(&pic, battery);
    let recorded = &snapshot.targets[0];
    assert!(recorded.last_balance.is_some());
    assert!(recorded.last_top_up_amount.is_none());
}

#[test]
fn upgrade_persists_targets_and_config() {
    let pic = pic();
    let battery = deploy_battery(&pic, 20_000_000_000_000);
    let target = deploy_target(&pic, 5_000_000_000_000, &[battery]);
    let config = target_config(
        target,
        123,
        TopUpRule::TargetBalance(Nat::from(999u64)),
        BalanceFetcher::DirectManagement,
    );
    register(&pic, battery, config.clone());
    let pause: ApiResult = update(
        &pic,
        battery,
        controller(),
        "pause",
        encode_one(()).unwrap(),
    );
    pause.unwrap();

    pic.upgrade_canister(
        battery,
        wasm("battery"),
        encode_one(Option::<BatteryConfig>::None).unwrap(),
        Some(controller()),
    )
    .expect("upgrade");

    let snapshot = status(&pic, battery);
    assert!(snapshot.paused);
    assert_eq!(snapshot.config.tick_interval_secs, 1);
    assert_eq!(snapshot.targets.len(), 1);
    assert_eq!(snapshot.targets[0].config.canister_id, target);
    assert_eq!(snapshot.targets[0].config.min_cycles, Nat::from(123u64));
}

#[test]
fn low_battery_and_unreachable_target_are_safe() {
    let pic = pic();
    let battery = deploy_battery(&pic, 5_000_000_000_000);
    let battery_balance = pic.cycle_balance(battery);
    let reserve: ApiResult = update(
        &pic,
        battery,
        controller(),
        "set_config",
        encode_one(BatteryConfig {
            min_battery_cycles: Nat::from(battery_balance.saturating_sub(1_000_000)),
            tick_interval_secs: 1,
        })
        .unwrap(),
    );
    reserve.unwrap();
    let target = deploy_target(&pic, 3_000_000_000_000, &[battery]);
    register(
        &pic,
        battery,
        target_config(
            target,
            threshold_above(&pic, target),
            TopUpRule::Amount(Nat::from(5_000_000_000_000u64)),
            BalanceFetcher::DirectManagement,
        ),
    );

    let missing = Principal::from_slice(&[7, 7, 7, 7, 7]);
    register(
        &pic,
        battery,
        target_config(
            missing,
            1,
            TopUpRule::Amount(Nat::from(1_000u64)),
            BalanceFetcher::DirectManagement,
        ),
    );

    let target_before = pic.cycle_balance(target);
    advance_and_tick(&pic, 2);
    let snapshot = status(&pic, battery);
    assert_eq!(pic.cycle_balance(target), target_before);

    let low_battery = snapshot
        .targets
        .iter()
        .find(|item| item.config.canister_id == target);
    let unreachable = snapshot
        .targets
        .iter()
        .find(|item| item.config.canister_id == missing);
    assert!(
        low_battery
            .and_then(|item| item.last_error.as_ref())
            .is_some_and(|message| message.contains("too low")),
        "expected low-battery error, got {:?}",
        snapshot.recent_errors
    );
    assert!(
        unreachable
            .and_then(|item| item.last_error.as_ref())
            .is_some_and(|message| message.contains("fetch failed")),
        "expected fetch error, got {:?}",
        snapshot.recent_errors
    );
    assert!(snapshot
        .recent_errors
        .iter()
        .any(|err| err.canister_id == Some(target) && err.message.contains("too low")));
    assert!(snapshot
        .recent_errors
        .iter()
        .any(|err| err.canister_id == Some(missing) && err.message.contains("fetch failed")));
}

#[test]
fn status_proxy_exposes_only_read_only_status_queries() {
    let pic = pic();
    let proxy = deploy_proxy(&pic);
    let target = deploy_target(&pic, 5_000_000_000_000, &[proxy]);

    #[derive(CandidType)]
    struct Args {
        canister_id: Principal,
    }
    let status_bytes = pic
        .update_call(
            proxy,
            Principal::anonymous(),
            "canister_status",
            encode_one(Args {
                canister_id: target,
            })
            .unwrap(),
        )
        .expect("canister_status");
    assert!(!status_bytes.is_empty());

    for method in [
        "install_code",
        "stop_canister",
        "delete_canister",
        "update_settings",
        "deposit_cycles",
        "wallet_receive",
        "register_target",
    ] {
        let result = pic.update_call(proxy, controller(), method, encode_args(()).unwrap());
        assert!(result.is_err(), "status_proxy must reject {method}");
    }

    pic.set_controllers(proxy, Some(controller()), vec![])
        .expect("blackhole proxy");
    assert!(pic.get_controllers(proxy).is_empty());

    pic.update_call(
        proxy,
        Principal::anonymous(),
        "canister_status",
        encode_one(Args {
            canister_id: target,
        })
        .unwrap(),
    )
    .expect("blackholed proxy still answers canister_status");
}

#[test]
fn pause_stops_automatic_top_up() {
    let pic = pic();
    let battery = deploy_battery(&pic, 50_000_000_000_000);
    let target = deploy_target(&pic, 3_000_000_000_000, &[battery]);
    register(
        &pic,
        battery,
        target_config(
            target,
            threshold_above(&pic, target),
            TopUpRule::Amount(Nat::from(2_000_000_000_000u64)),
            BalanceFetcher::DirectManagement,
        ),
    );
    let pause: ApiResult = update(
        &pic,
        battery,
        controller(),
        "pause",
        encode_one(()).unwrap(),
    );
    pause.unwrap();

    let before = pic.cycle_balance(target);
    advance_and_tick(&pic, 3);
    assert_eq!(pic.cycle_balance(target), before);
}

#[test]
fn live_rule_change_before_deposit_skips_stale_top_up() {
    let pic = pic();
    let battery = deploy_battery(&pic, 50_000_000_000_000);
    let target = deploy_target(&pic, 3_000_000_000_000, &[battery]);
    register(
        &pic,
        battery,
        target_config(
            target,
            threshold_above(&pic, target),
            TopUpRule::Amount(Nat::from(2_000_000_000_000u64)),
            BalanceFetcher::DirectManagement,
        ),
    );

    pic.advance_time(Duration::from_secs(2));
    pic.tick();
    let updated: ApiResult = update(
        &pic,
        battery,
        controller(),
        "update_target",
        encode_one(target_config(
            target,
            1,
            TopUpRule::Amount(Nat::from(2_000_000_000_000u64)),
            BalanceFetcher::DirectManagement,
        ))
        .unwrap(),
    );
    updated.unwrap();

    let before = pic.cycle_balance(target);
    for _ in 0..20 {
        pic.tick();
    }
    let snapshot = status(&pic, battery);
    let recorded = snapshot
        .targets
        .iter()
        .find(|item| item.config.canister_id == target)
        .expect("target remains registered");
    if recorded.last_top_up_amount.is_none() {
        assert_eq!(pic.cycle_balance(target), before);
    } else {
        // If the first round finished before the rule change, a later poll must
        // honor the live threshold and stop topping up.
        let after_first = pic.cycle_balance(target);
        advance_and_tick(&pic, 2);
        assert_eq!(pic.cycle_balance(target), after_first);
        assert_eq!(snapshot.targets[0].config.min_cycles, Nat::from(1u64));
    }
}

#[test]
fn status_proxy_allowlist_accepts_and_rejects_callers() {
    let pic = pic();
    let allowed = controller();
    let proxy = deploy_proxy_with_allowlist(&pic, Some(vec![allowed]));
    let target = deploy_target(&pic, 5_000_000_000_000, &[proxy]);

    #[derive(CandidType)]
    struct Args {
        canister_id: Principal,
    }
    pic.update_call(
        proxy,
        allowed,
        "canister_status",
        encode_one(Args {
            canister_id: target,
        })
        .unwrap(),
    )
    .expect("allowlisted caller");

    let rejected = pic.update_call(
        proxy,
        outsider(),
        "canister_status",
        encode_one(Args {
            canister_id: target,
        })
        .unwrap(),
    );
    assert!(rejected.is_err(), "non-allowlisted caller must be rejected");

    pic.upgrade_canister(
        proxy,
        wasm("status_proxy"),
        encode_one(Option::<InitArgs>::None).unwrap(),
        Some(controller()),
    )
    .expect("upgrade proxy");

    pic.update_call(
        proxy,
        allowed,
        "canister_status",
        encode_one(Args {
            canister_id: target,
        })
        .unwrap(),
    )
    .expect("allowlist survives upgrade");
    let rejected_after = pic.update_call(
        proxy,
        outsider(),
        "canister_status",
        encode_one(Args {
            canister_id: target,
        })
        .unwrap(),
    );
    assert!(rejected_after.is_err());
}

#[test]
fn per_target_spending_cap_clamps_deposits() {
    let pic = pic();
    let battery = deploy_battery(&pic, 50_000_000_000_000);
    let target = deploy_target(&pic, 3_000_000_000_000, &[battery]);
    let before = pic.cycle_balance(target);
    let top_up = 2_000_000_000_000u128;
    let mut config = target_config(
        target,
        before.saturating_add(top_up).saturating_add(1),
        TopUpRule::Amount(Nat::from(top_up)),
        BalanceFetcher::DirectManagement,
    );
    config.max_cycles_per_window = Some(CyclesCap {
        max_cycles: Nat::from(500_000_000_000u64),
        window_seconds: 3_600,
    });
    register(&pic, battery, config);

    advance_and_tick(&pic, 2);
    let after = pic.cycle_balance(target);
    let deposited = after.saturating_sub(before);
    assert!(
        deposited > 0 && deposited <= 500_000_000_000 + 50_000_000,
        "cap should clamp the deposit, deposited={deposited}"
    );

    let snapshot = status(&pic, battery);
    let recorded = snapshot
        .targets
        .iter()
        .find(|item| item.config.canister_id == target)
        .unwrap();
    let funded = recorded
        .last_top_up_amount
        .as_ref()
        .map(nat_u128)
        .unwrap_or(0);
    assert!(funded > 0 && funded <= 500_000_000_000);

    let mid = pic.cycle_balance(target);
    advance_and_tick(&pic, 2);
    assert_eq!(
        pic.cycle_balance(target),
        mid,
        "second top-up in the same window must be blocked by the cap"
    );
    let min_cycles = before.saturating_add(top_up).saturating_add(1);
    assert!(
        pic.cycle_balance(target) < min_cycles,
        "target must remain below min_cycles so the second poll tests the cap"
    );

    pic.advance_time(Duration::from_secs(3_601));
    advance_and_tick(&pic, 2);
    let after_window = pic.cycle_balance(target);
    assert!(
        after_window > mid,
        "a poll after the spending window resets should top up again, mid={mid} after_window={after_window}"
    );
}

#[test]
fn update_target_preserves_window_spent() {
    let pic = pic();
    let battery = deploy_battery(&pic, 50_000_000_000_000);
    let target = deploy_target(&pic, 3_000_000_000_000, &[battery]);
    let before = pic.cycle_balance(target);
    let top_up = 2_000_000_000_000u128;
    let mut config = target_config(
        target,
        before.saturating_add(top_up).saturating_add(1),
        TopUpRule::Amount(Nat::from(top_up)),
        BalanceFetcher::DirectManagement,
    );
    config.max_cycles_per_window = Some(CyclesCap {
        max_cycles: Nat::from(500_000_000_000u64),
        window_seconds: 3_600,
    });
    register(&pic, battery, config.clone());

    advance_and_tick(&pic, 2);
    let after_first = pic.cycle_balance(target);
    assert!(after_first > before);

    let updated: ApiResult = update(
        &pic,
        battery,
        controller(),
        "update_target",
        encode_one(config).unwrap(),
    );
    updated.expect("update_target");

    advance_and_tick(&pic, 2);
    assert_eq!(
        pic.cycle_balance(target),
        after_first,
        "update_target must keep window_spent so the cap still blocks another top-up"
    );
}

#[test]
fn last_balance_stays_at_measured_fetch_value() {
    let pic = pic();
    let battery = deploy_battery(&pic, 50_000_000_000_000);
    let target = deploy_target(&pic, 3_000_000_000_000, &[battery]);
    register(
        &pic,
        battery,
        target_config(
            target,
            threshold_above(&pic, target),
            TopUpRule::Amount(Nat::from(2_000_000_000_000u64)),
            BalanceFetcher::DirectManagement,
        ),
    );

    let before = pic.cycle_balance(target);
    advance_and_tick(&pic, 2);
    let after = pic.cycle_balance(target);
    let snapshot = status(&pic, battery);
    let recorded = &snapshot.targets[0];
    let measured = recorded
        .last_balance
        .as_ref()
        .map(nat_u128)
        .expect("measured balance");
    let topped = recorded
        .last_top_up_amount
        .as_ref()
        .map(nat_u128)
        .expect("top-up recorded separately");
    assert!(topped > 0);
    assert!(
        after > before,
        "target should have received a deposit, before={before} after={after}"
    );
    assert!(
        measured <= before,
        "last_balance must stay the measured pre-deposit balance, not the post-deposit estimate; measured={measured} before={before} topped={topped} after={after}"
    );
    assert!(
        measured < after.saturating_sub(topped / 2),
        "deposit must be tracked separately from last_balance; measured={measured} topped={topped} after={after}"
    );
    assert!(recorded.last_balance_timestamp.is_some());
    assert!(recorded.last_top_up_timestamp.is_some());
    assert!(
        recorded.last_balance_timestamp <= recorded.last_top_up_timestamp,
        "balance timestamp is the fetch time; top-up timestamp is recorded separately"
    );
}

fn set_status_visibility_public(pic: &PocketIc, canister_id: Principal) {
    #[derive(CandidType)]
    #[allow(non_camel_case_types)]
    enum StatusVisibility {
        public,
    }
    #[derive(CandidType)]
    struct Settings {
        status_visibility: Option<StatusVisibility>,
    }
    #[derive(CandidType)]
    struct UpdateSettings {
        canister_id: Principal,
        settings: Settings,
        sender_canister_version: Option<u64>,
    }

    pic.update_call_with_effective_principal(
        Principal::management_canister(),
        RawEffectivePrincipal::CanisterId(canister_id.as_slice().to_vec()),
        controller(),
        "update_settings",
        encode_one(UpdateSettings {
            canister_id,
            settings: Settings {
                status_visibility: Some(StatusVisibility::public),
            },
            sender_canister_version: None,
        })
        .unwrap(),
    )
    .expect("set public status visibility");
}

#[test]
fn blackholed_target_with_public_status_still_tops_up() {
    let pic = pic();
    let battery = deploy_battery(&pic, 50_000_000_000_000);
    let target = deploy_target(&pic, 3_000_000_000_000, &[battery]);
    set_status_visibility_public(&pic, target);
    pic.set_controllers(target, Some(controller()), vec![])
        .expect("remove every target controller");
    assert!(pic.get_controllers(target).is_empty());
    assert!(!pic.get_controllers(target).contains(&battery));

    let before = pic.cycle_balance(target);
    let top_up = 2_000_000_000_000u128;
    register(
        &pic,
        battery,
        target_config(
            target,
            before + 1,
            TopUpRule::Amount(Nat::from(top_up)),
            BalanceFetcher::DirectManagement,
        ),
    );

    advance_and_tick(&pic, 2);
    let after = pic.cycle_balance(target);
    let snapshot = status(&pic, battery);
    assert!(
        after >= before + top_up - 100_000_000,
        "public status should keep monitoring a zero-controller target, before={before} after={after} status={snapshot:?}"
    );
    assert!(snapshot.targets[0].last_top_up_amount.is_some());
}

#[test]
fn proxy_only_controller_still_monitors_and_tops_up() {
    let pic = pic();
    let proxy = deploy_proxy(&pic);
    let battery = deploy_battery(&pic, 50_000_000_000_000);
    let target = deploy_target(&pic, 3_000_000_000_000, &[proxy]);
    pic.set_controllers(target, Some(controller()), vec![proxy])
        .expect("leave only status_proxy as controller");
    assert_eq!(pic.get_controllers(target), vec![proxy]);
    assert!(!pic.get_controllers(target).contains(&battery));

    let top_up = 2_000_000_000_000u128;
    register(
        &pic,
        battery,
        target_config(
            target,
            threshold_above(&pic, target),
            TopUpRule::Amount(Nat::from(top_up)),
            BalanceFetcher::StatusProxy(proxy),
        ),
    );

    let before = pic.cycle_balance(target);
    advance_and_tick(&pic, 2);
    let after = pic.cycle_balance(target);
    assert!(
        after >= before + top_up - 100_000_000,
        "proxy-only controller should still allow monitoring and top-up, before={before} after={after}"
    );
}
