use crate::state::{save_to_stable, with_state, with_state_mut};
use crate::types::{
    clamp_to_budget, cycles_to_fund, nat_to_u128, push_error, remaining_window_budget,
    BalanceFetcher, ErrorEntry, TargetConfig,
};
use candid::{Nat, Principal};
use canfund::operations::fetch::{FetchCyclesBalance, FetchCyclesBalanceFromCanisterStatus};
use futures::future::join_all;
use ic_cdk::management_canister::{deposit_cycles, DepositCyclesArgs};
use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

fn fetcher_for(config: &TargetConfig) -> Arc<dyn FetchCyclesBalance> {
    match config.fetcher {
        BalanceFetcher::DirectManagement => Arc::new(FetchCyclesBalanceFromCanisterStatus::new()),
        BalanceFetcher::StatusProxy(proxy) => {
            Arc::new(FetchCyclesBalanceFromCanisterStatus::new().with_proxy(proxy))
        }
    }
}

fn record_error(canister_id: Option<Principal>, message: String) {
    let timestamp = ic_cdk::api::time();
    with_state_mut(|state| {
        if let Some(id) = canister_id {
            if let Some(target) = state
                .targets
                .iter_mut()
                .find(|target| target.config.canister_id == id)
            {
                target.runtime.last_error = Some(message.clone());
            }
        }
        push_error(
            &mut state.recent_errors,
            ErrorEntry {
                timestamp,
                canister_id,
                message,
            },
        );
    });
}

thread_local! {
    static IN_FLIGHT: RefCell<HashSet<Principal>> = RefCell::new(HashSet::new());
}

struct InFlightGuard {
    canister_id: Principal,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT.with(|set| {
            set.borrow_mut().remove(&self.canister_id);
        });
    }
}

fn claim_in_flight(canister_id: Principal) -> Option<InFlightGuard> {
    IN_FLIGHT.with(|set| {
        let mut set = set.borrow_mut();
        if set.contains(&canister_id) {
            None
        } else {
            set.insert(canister_id);
            Some(InFlightGuard { canister_id })
        }
    })
}

pub async fn monitor_due_targets() {
    let paused = with_state(|state| state.paused);
    if paused {
        return;
    }

    let now = ic_cdk::api::time();
    let due: Vec<Principal> = with_state(|state| {
        state
            .targets
            .iter()
            .filter(|target| {
                is_due(
                    target.runtime.last_poll_timestamp,
                    target.config.poll_interval_secs,
                    now,
                )
            })
            .map(|target| target.config.canister_id)
            .collect()
    });

    let claimed: Vec<(Principal, InFlightGuard)> = due
        .into_iter()
        .filter_map(|canister_id| claim_in_flight(canister_id).map(|guard| (canister_id, guard)))
        .collect();

    join_all(claimed.into_iter().map(|(canister_id, guard)| async move {
        monitor_one(canister_id).await;
        drop(guard);
    }))
    .await;

    save_to_stable();
}

fn is_due(last_poll_timestamp: Option<u64>, poll_interval_secs: u64, now: u64) -> bool {
    match last_poll_timestamp {
        None => true,
        Some(last) => now.saturating_sub(last) >= poll_interval_secs.saturating_mul(1_000_000_000),
    }
}

fn live_target_config(canister_id: Principal) -> Option<TargetConfig> {
    with_state(|state| {
        if state.paused {
            return None;
        }
        state
            .targets
            .iter()
            .find(|target| target.config.canister_id == canister_id)
            .map(|target| target.config.clone())
    })
}

async fn monitor_one(canister_id: Principal) {
    let Some(start_config) = live_target_config(canister_id) else {
        return;
    };
    let fetcher = fetcher_for(&start_config);

    match fetcher.fetch_cycles_balance(canister_id).await {
        Ok(balance) => {
            let observed_at = ic_cdk::api::time();
            with_state_mut(|state| {
                if let Some(target) = state
                    .targets
                    .iter_mut()
                    .find(|target| target.config.canister_id == canister_id)
                {
                    target.runtime.last_balance = Some(Nat::from(balance));
                    target.runtime.last_balance_timestamp = Some(observed_at);
                    target.runtime.last_poll_timestamp = Some(observed_at);
                    target.runtime.last_error = None;
                }
            });

            let Some(config) = live_target_config(canister_id) else {
                return;
            };

            let min_cycles = match nat_to_u128(&config.min_cycles) {
                Ok(value) => value,
                Err(message) => {
                    record_error(Some(canister_id), message);
                    return;
                }
            };
            let needed = match cycles_to_fund(balance, min_cycles, &config.top_up) {
                Ok(value) => value,
                Err(message) => {
                    record_error(Some(canister_id), message);
                    return;
                }
            };
            if needed == 0 {
                return;
            }

            let remaining = match with_state_mut(|state| {
                let Some(target) = state
                    .targets
                    .iter_mut()
                    .find(|target| target.config.canister_id == canister_id)
                else {
                    return Ok(Some(0));
                };
                remaining_window_budget(
                    &mut target.runtime,
                    target.config.max_cycles_per_window.as_ref(),
                    observed_at,
                )
            }) {
                Ok(value) => value,
                Err(message) => {
                    record_error(Some(canister_id), message);
                    return;
                }
            };
            let deposit_amount = clamp_to_budget(needed, remaining);
            if deposit_amount == 0 {
                record_error(
                    Some(canister_id),
                    format!(
                        "per-target spending cap exhausted for {canister_id}; needed {needed} cycles"
                    ),
                );
                return;
            }

            let battery_balance = ic_cdk::api::canister_cycle_balance();
            let reserve =
                with_state(|state| nat_to_u128(&state.config.min_battery_cycles).unwrap_or(0));
            if battery_balance < deposit_amount.saturating_add(reserve) {
                record_error(
                    Some(canister_id),
                    format!(
                        "battery cycles too low to deposit {deposit_amount} while keeping reserve {reserve} (balance {battery_balance})"
                    ),
                );
                return;
            }

            // Re-read live state immediately before depositing so a pause, removal,
            // or rule change that landed during the fetch cannot spend stale cycles.
            let Some(config) = live_target_config(canister_id) else {
                return;
            };
            let min_cycles = match nat_to_u128(&config.min_cycles) {
                Ok(value) => value,
                Err(message) => {
                    record_error(Some(canister_id), message);
                    return;
                }
            };
            let needed = match cycles_to_fund(balance, min_cycles, &config.top_up) {
                Ok(value) => value,
                Err(message) => {
                    record_error(Some(canister_id), message);
                    return;
                }
            };
            if needed == 0 {
                return;
            }
            let remaining = match with_state_mut(|state| {
                let Some(target) = state
                    .targets
                    .iter_mut()
                    .find(|target| target.config.canister_id == canister_id)
                else {
                    return Ok(Some(0));
                };
                remaining_window_budget(
                    &mut target.runtime,
                    target.config.max_cycles_per_window.as_ref(),
                    ic_cdk::api::time(),
                )
            }) {
                Ok(value) => value,
                Err(message) => {
                    record_error(Some(canister_id), message);
                    return;
                }
            };
            let deposit_amount = clamp_to_budget(needed, remaining);
            if deposit_amount == 0 {
                return;
            }

            match deposit_cycles(&DepositCyclesArgs { canister_id }, deposit_amount).await {
                Ok(()) => {
                    let funded_at = ic_cdk::api::time();
                    with_state_mut(|state| {
                        if let Some(target) = state
                            .targets
                            .iter_mut()
                            .find(|target| target.config.canister_id == canister_id)
                        {
                            target.runtime.last_top_up_amount = Some(Nat::from(deposit_amount));
                            target.runtime.last_top_up_timestamp = Some(funded_at);
                            target.runtime.last_error = None;
                            if target.config.max_cycles_per_window.is_some() {
                                target.runtime.window_spent += Nat::from(deposit_amount);
                            }
                        }
                    });
                }
                Err(err) => {
                    record_error(Some(canister_id), format!("deposit_cycles failed: {err}"));
                }
            }
        }
        Err(err) => {
            let failed_at = ic_cdk::api::time();
            with_state_mut(|state| {
                if let Some(target) = state
                    .targets
                    .iter_mut()
                    .find(|target| target.config.canister_id == canister_id)
                {
                    target.runtime.last_poll_timestamp = Some(failed_at);
                }
            });
            record_error(Some(canister_id), format!("balance fetch failed: {err:?}"));
        }
    }
}

thread_local! {
    static TIMER: RefCell<Option<ic_cdk_timers::TimerId>> = const { RefCell::new(None) };
}

pub fn restart_timer() {
    TIMER.with(|timer| {
        if let Some(id) = timer.borrow_mut().take() {
            ic_cdk_timers::clear_timer(id);
        }
    });

    let interval_secs = with_state(|state| state.config.tick_interval_secs.max(1));
    let id = ic_cdk_timers::set_timer_interval(Duration::from_secs(interval_secs), || async {
        monitor_due_targets().await;
    });
    TIMER.with(|timer| {
        *timer.borrow_mut() = Some(id);
    });

    ic_cdk_timers::set_timer(Duration::from_secs(0), async {
        monitor_due_targets().await;
    });
}
