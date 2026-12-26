mod auth;
mod funding;
mod state;
mod types;

use crate::auth::trap_unless_controller;
use crate::funding::restart_timer;
use crate::state::{
    allocate_registration_id, replace_state, restore_from_stable, save_to_stable, with_state,
    with_state_mut,
};
use crate::types::{
    validate_battery_config, validate_target, ApiResult, BatteryConfig, BatteryStatus,
    PersistedState, StoredTarget, TargetConfig, TargetRuntime, TargetStatus,
};
use candid::{Nat, Principal};
use ic_cdk::{init, post_upgrade, pre_upgrade, query, update};

#[init]
fn init(config: Option<BatteryConfig>) {
    let mut persisted = PersistedState::default();
    if let Some(config) = config {
        if let Err(message) = validate_battery_config(&config) {
            ic_cdk::trap(message);
        }
        persisted.config = config;
    }
    replace_state(persisted);
    save_to_stable();
    restart_timer();
}

#[pre_upgrade]
fn pre_upgrade() {
    save_to_stable();
}

#[post_upgrade]
fn post_upgrade() {
    restore_from_stable();
    restart_timer();
}

#[update]
fn register_target(config: TargetConfig) -> ApiResult {
    trap_unless_controller();
    validate_target(&config)?;
    with_state_mut(|state| {
        if state
            .targets
            .iter()
            .any(|target| target.config.canister_id == config.canister_id)
        {
            return Err(format!(
                "canister {} is already registered",
                config.canister_id
            ));
        }
        let registration_id = allocate_registration_id(state);
        state.targets.push(StoredTarget {
            config,
            runtime: TargetRuntime::default(),
            generation: 1,
            registration_id,
        });
        Ok(())
    })?;
    save_to_stable();
    Ok(())
}

#[update]
fn update_target(config: TargetConfig) -> ApiResult {
    trap_unless_controller();
    validate_target(&config)?;
    with_state_mut(|state| {
        let Some(target) = state
            .targets
            .iter_mut()
            .find(|target| target.config.canister_id == config.canister_id)
        else {
            return Err(format!("canister {} is not registered", config.canister_id));
        };
        target.config = config;
        target.generation = target.generation.saturating_add(1);
        Ok(())
    })?;
    save_to_stable();
    Ok(())
}

#[update]
fn remove_target(canister_id: Principal) -> ApiResult {
    trap_unless_controller();
    with_state_mut(|state| {
        let before = state.targets.len();
        state
            .targets
            .retain(|target| target.config.canister_id != canister_id);
        if state.targets.len() == before {
            return Err(format!("canister {canister_id} is not registered"));
        }
        Ok(())
    })?;
    save_to_stable();
    Ok(())
}

#[update]
fn pause() -> ApiResult {
    trap_unless_controller();
    with_state_mut(|state| {
        state.paused = true;
    });
    save_to_stable();
    Ok(())
}

#[update]
fn resume() -> ApiResult {
    trap_unless_controller();
    with_state_mut(|state| {
        state.paused = false;
    });
    save_to_stable();
    Ok(())
}

#[update]
fn set_config(config: BatteryConfig) -> ApiResult {
    trap_unless_controller();
    validate_battery_config(&config)?;
    with_state_mut(|state| {
        state.config = config;
    });
    save_to_stable();
    restart_timer();
    Ok(())
}

#[update]
fn wallet_receive() {
    let available = ic_cdk::api::msg_cycles_available();
    if available > 0 {
        ic_cdk::api::msg_cycles_accept(available);
    }
}

#[query]
fn status() -> BatteryStatus {
    trap_unless_controller();
    with_state(|state| BatteryStatus {
        cycles: Nat::from(ic_cdk::api::canister_cycle_balance()),
        paused: state.paused,
        config: state.config.clone(),
        targets: state
            .targets
            .iter()
            .map(|target| TargetStatus {
                config: target.config.clone(),
                last_balance: target.runtime.last_balance.clone(),
                last_balance_timestamp: target.runtime.last_balance_timestamp,
                last_top_up_amount: target.runtime.last_top_up_amount.clone(),
                last_top_up_timestamp: target.runtime.last_top_up_timestamp,
                last_error: target.runtime.last_error.clone(),
            })
            .collect(),
        recent_errors: state.recent_errors.clone(),
    })
}

ic_cdk::export_candid!();

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{BalanceFetcher, TopUpRule};

    #[test]
    fn exported_candid_matches_checked_in_did() {
        let declared = include_str!("../battery.did");
        let actual = crate::__export_service();
        candid_parser::utils::service_equal(
            candid_parser::utils::CandidSource::Text(declared),
            candid_parser::utils::CandidSource::Text(&actual),
        )
        .unwrap_or_else(|err| panic!("battery.did mismatch: {err}\nactual:\n{actual}"));
    }

    #[test]
    fn validate_accepts_status_proxy_target() {
        let config = TargetConfig {
            canister_id: Principal::from_slice(&[9, 9, 9]),
            poll_interval_secs: 30,
            min_cycles: Nat::from(1_000u64),
            top_up: TopUpRule::TargetBalance(Nat::from(5_000u64)),
            fetcher: BalanceFetcher::StatusProxy(Principal::from_slice(&[8, 8, 8])),
            max_cycles_per_window: None,
        };
        validate_target(&config).unwrap();
    }
}
