use crate::state::{save_to_stable, with_state, with_state_mut};
use crate::types::{
    cycles_to_fund, nat_to_u128, push_error, BalanceFetcher, ErrorEntry, TargetConfig,
};
use candid::{Nat, Principal};
use canfund::operations::fetch::{FetchCyclesBalance, FetchCyclesBalanceFromCanisterStatus};
use ic_cdk::management_canister::{deposit_cycles, DepositCyclesArgs};
use std::cell::Cell;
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
    static MONITORING: Cell<bool> = const { Cell::new(false) };
}

struct MonitorGuard;

impl Drop for MonitorGuard {
    fn drop(&mut self) {
        MONITORING.with(|flag| flag.set(false));
    }
}

pub async fn monitor_due_targets() {
    let already_running = MONITORING.with(|flag| {
        if flag.get() {
            true
        } else {
            flag.set(true);
            false
        }
    });
    if already_running {
        return;
    }
    let _guard = MonitorGuard;

    let paused = with_state(|state| state.paused);
    if paused {
        return;
    }

    let now = ic_cdk::api::time();
    let due: Vec<TargetConfig> = with_state(|state| {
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
            .map(|target| target.config.clone())
            .collect()
    });

    for config in due {
        monitor_one(config).await;
    }

    save_to_stable();
}

fn is_due(last_poll_timestamp: Option<u64>, poll_interval_secs: u64, now: u64) -> bool {
    match last_poll_timestamp {
        None => true,
        Some(last) => now.saturating_sub(last) >= poll_interval_secs.saturating_mul(1_000_000_000),
    }
}

async fn monitor_one(config: TargetConfig) {
    let canister_id = config.canister_id;
    let fetcher = fetcher_for(&config);
    let now = ic_cdk::api::time();

    match fetcher.fetch_cycles_balance(canister_id).await {
        Ok(balance) => {
            with_state_mut(|state| {
                if let Some(target) = state
                    .targets
                    .iter_mut()
                    .find(|target| target.config.canister_id == canister_id)
                {
                    target.runtime.last_balance = Some(Nat::from(balance));
                    target.runtime.last_balance_timestamp = Some(now);
                    target.runtime.last_poll_timestamp = Some(now);
                    target.runtime.last_error = None;
                }
            });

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

            let battery_balance = ic_cdk::api::canister_cycle_balance();
            let reserve =
                with_state(|state| nat_to_u128(&state.config.min_battery_cycles).unwrap_or(0));
            if battery_balance < needed.saturating_add(reserve) {
                record_error(
                    Some(canister_id),
                    format!(
                        "battery cycles too low to deposit {needed} while keeping reserve {reserve} (balance {battery_balance})"
                    ),
                );
                return;
            }

            match deposit_cycles(&DepositCyclesArgs { canister_id }, needed).await {
                Ok(()) => {
                    let funded_at = ic_cdk::api::time();
                    with_state_mut(|state| {
                        if let Some(target) = state
                            .targets
                            .iter_mut()
                            .find(|target| target.config.canister_id == canister_id)
                        {
                            target.runtime.last_top_up_amount = Some(Nat::from(needed));
                            target.runtime.last_top_up_timestamp = Some(funded_at);
                            target.runtime.last_error = None;
                            if let Some(last_balance) = target.runtime.last_balance.as_mut() {
                                *last_balance += Nat::from(needed);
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
            with_state_mut(|state| {
                if let Some(target) = state
                    .targets
                    .iter_mut()
                    .find(|target| target.config.canister_id == canister_id)
                {
                    target.runtime.last_poll_timestamp = Some(now);
                }
            });
            record_error(Some(canister_id), format!("balance fetch failed: {err:?}"));
        }
    }
}

thread_local! {
    static TIMER: std::cell::RefCell<Option<ic_cdk_timers::TimerId>> =
        const { std::cell::RefCell::new(None) };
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
