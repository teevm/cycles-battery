use candid::{decode_one, encode_args, encode_one, CandidType, Deserialize, Nat, Principal};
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
struct TargetConfig {
    canister_id: Principal,
    poll_interval_secs: u64,
    min_cycles: Nat,
    top_up: TopUpRule,
    fetcher: BalanceFetcher,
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

type ApiResult = Result<(), String>;

fn wasm(name: &str) -> Vec<u8> {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.push("target/wasm32-unknown-unknown/release");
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
    install(
        pic,
        wasm("status_proxy"),
        2_000_000_000_000,
        vec![controller()],
        encode_one(()).unwrap(),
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
    method: &str,
    args: Vec<u8>,
) -> T {
    let bytes = pic
        .query_call(canister, Principal::anonymous(), method, args)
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
    query(pic, battery, "status", encode_one(()).unwrap())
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
    }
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
fn status_proxy_tops_up_without_battery_being_controller() {
    let pic = pic();
    let proxy = deploy_proxy(&pic);
    let battery = deploy_battery(&pic, 50_000_000_000_000);
    let target_cycles = 3_000_000_000_000;
    let target = deploy_target(&pic, target_cycles, &[proxy]);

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
            10_000_000_000_000,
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
    let reserve: ApiResult = update(
        &pic,
        battery,
        controller(),
        "set_config",
        encode_one(BatteryConfig {
            min_battery_cycles: Nat::from(4_900_000_000_000u64),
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
            10_000_000_000_000,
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
    assert!(
        snapshot
            .recent_errors
            .iter()
            .any(|err| err.message.contains("too low") || err.message.contains("fetch failed")),
        "expected recorded errors, got {:?}",
        snapshot.recent_errors
    );
    assert!(snapshot
        .targets
        .iter()
        .any(|item| item.last_error.is_some()));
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
            10_000_000_000_000,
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
