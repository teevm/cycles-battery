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

fn record_error_for_generation(
    canister_id: Option<Principal>,
    generation: Option<u64>,
    message: String,
) {
    let timestamp = ic_cdk::api::time();
    with_state_mut(|state| {
        if let Some(id) = canister_id {
            if let Some(target) = state.targets.iter_mut().find(|target| {
                target.config.canister_id == id
                    && generation.is_none_or(|expected| target.generation == expected)
            }) {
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

fn reserve_window_spend(canister_id: Principal, generation: u64, amount: u128) {
    with_state_mut(|state| {
        if let Some(target) = state.targets.iter_mut().find(|target| {
            target.config.canister_id == canister_id && target.generation == generation
        }) {
            if target.config.max_cycles_per_window.is_some() {
                target.runtime.window_spent += Nat::from(amount);
            }
        }
    });
}

fn refund_window_spend(canister_id: Principal, amount: u128) {
    with_state_mut(|state| {
        if let Some(target) = state
            .targets
            .iter_mut()
            .find(|target| target.config.canister_id == canister_id)
        {
            if target.config.max_cycles_per_window.is_some() {
                let spent = nat_to_u128(&target.runtime.window_spent).unwrap_or(0);
                target.runtime.window_spent = Nat::from(spent.saturating_sub(amount));
            }
        }
    });
}

fn live_target(canister_id: Principal) -> Option<(TargetConfig, u64)> {
    with_state(|state| {
        if state.paused {
            return None;
        }
        state
            .targets
            .iter()
            .find(|target| target.config.canister_id == canister_id)
            .map(|target| (target.config.clone(), target.generation))
    })
}

fn planned_deposit(
    canister_id: Principal,
    generation: u64,
    balance: u128,
    now: u64,
) -> Option<u128> {
    let config = live_target_if_current(canister_id, generation)?;
    let min_cycles = nat_to_u128(&config.min_cycles).ok()?;
    let needed = cycles_to_fund(balance, min_cycles, &config.top_up).ok()?;
    if needed == 0 {
        return None;
    }

    let remaining = with_state_mut(|state| {
        let target = state.targets.iter_mut().find(|target| {
            target.config.canister_id == canister_id && target.generation == generation
        })?;
        remaining_window_budget(
            &mut target.runtime,
            target.config.max_cycles_per_window.as_ref(),
            now,
        )
        .ok()
    })?;
    let deposit_amount = clamp_to_budget(needed, remaining);
    if deposit_amount == 0 {
        record_error_for_generation(
            Some(canister_id),
            Some(generation),
            format!("per-target spending cap exhausted for {canister_id}; needed {needed} cycles"),
        );
        return None;
    }

    let battery_balance = ic_cdk::api::canister_cycle_balance();
    let reserve = with_state(|state| nat_to_u128(&state.config.min_battery_cycles).unwrap_or(0));
    if battery_balance < deposit_amount.saturating_add(reserve) {
        record_error_for_generation(
            Some(canister_id),
            Some(generation),
            format!(
                "battery cycles too low to deposit {deposit_amount} while keeping reserve {reserve} (balance {battery_balance})"
            ),
        );
        return None;
    }

    Some(deposit_amount)
}

fn live_target_if_current(canister_id: Principal, generation: u64) -> Option<TargetConfig> {
    live_target(canister_id).and_then(|(config, current)| {
        if current == generation {
            Some(config)
        } else {
            None
        }
    })
}

async fn monitor_one(canister_id: Principal) {
    let Some((start_config, generation)) = live_target(canister_id) else {
        return;
    };
    let fetcher = fetcher_for(&start_config);

    match fetcher.fetch_cycles_balance(canister_id).await {
        Ok(balance) => {
            // Ignore replies from a replaced registration or rule. A pause, removal,
            // or update that landed during the fetch must not spend or record cycles.
            if live_target_if_current(canister_id, generation).is_none() {
                return;
            }

            let observed_at = ic_cdk::api::time();
            with_state_mut(|state| {
                if let Some(target) = state.targets.iter_mut().find(|target| {
                    target.config.canister_id == canister_id && target.generation == generation
                }) {
                    target.runtime.last_balance = Some(Nat::from(balance));
                    target.runtime.last_balance_timestamp = Some(observed_at);
                    target.runtime.last_poll_timestamp = Some(observed_at);
                    target.runtime.last_error = None;
                }
            });

            // Final live check with no await before deposit_cycles.
            let Some(deposit_amount) =
                planned_deposit(canister_id, generation, balance, ic_cdk::api::time())
            else {
                return;
            };

            // Reserve cap budget before the deposit await so a rule edit cannot
            // drop a completed payment from window_spent.
            reserve_window_spend(canister_id, generation, deposit_amount);

            match deposit_cycles(&DepositCyclesArgs { canister_id }, deposit_amount).await {
                Ok(()) => {
                    let funded_at = ic_cdk::api::time();
                    with_state_mut(|state| {
                        let Some(target) = state
                            .targets
                            .iter_mut()
                            .find(|target| target.config.canister_id == canister_id)
                        else {
                            return;
                        };
                        if target.generation == generation {
                            target.runtime.last_top_up_amount = Some(Nat::from(deposit_amount));
                            target.runtime.last_top_up_timestamp = Some(funded_at);
                            target.runtime.last_error = None;
                        }
                    });
                }
                Err(err) => {
                    refund_window_spend(canister_id, deposit_amount);
                    record_error_for_generation(
                        Some(canister_id),
                        Some(generation),
                        format!("deposit_cycles failed: {err}"),
                    );
                }
            }
        }
        Err(err) => {
            let failed_at = ic_cdk::api::time();
            with_state_mut(|state| {
                if let Some(target) = state.targets.iter_mut().find(|target| {
                    target.config.canister_id == canister_id && target.generation == generation
                }) {
                    target.runtime.last_poll_timestamp = Some(failed_at);
                }
            });
            if live_target_if_current(canister_id, generation).is_some() {
                record_error_for_generation(
                    Some(canister_id),
                    Some(generation),
                    format!("balance fetch failed: {err:?}"),
                );
            }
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
