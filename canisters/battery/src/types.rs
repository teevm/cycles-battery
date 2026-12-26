use candid::{CandidType, Nat, Principal};
use serde::{Deserialize, Serialize};

pub const STATE_VERSION: u32 = 1;
pub const DEFAULT_MIN_BATTERY_CYCLES: u128 = 500_000_000_000;
pub const DEFAULT_TICK_INTERVAL_SECS: u64 = 60;
pub const MAX_RECENT_ERRORS: usize = 32;
pub const MIN_POLL_INTERVAL_SECS: u64 = 1;

#[derive(CandidType, Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub enum BalanceFetcher {
    DirectManagement,
    StatusProxy(Principal),
}

#[derive(CandidType, Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub enum TopUpRule {
    Amount(Nat),
    TargetBalance(Nat),
}

#[derive(CandidType, Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct TargetConfig {
    pub canister_id: Principal,
    pub poll_interval_secs: u64,
    pub min_cycles: Nat,
    pub top_up: TopUpRule,
    pub fetcher: BalanceFetcher,
}

#[derive(CandidType, Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct BatteryConfig {
    pub min_battery_cycles: Nat,
    pub tick_interval_secs: u64,
}

impl Default for BatteryConfig {
    fn default() -> Self {
        Self {
            min_battery_cycles: Nat::from(DEFAULT_MIN_BATTERY_CYCLES),
            tick_interval_secs: DEFAULT_TICK_INTERVAL_SECS,
        }
    }
}

#[derive(CandidType, Deserialize, Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetRuntime {
    pub last_balance: Option<Nat>,
    pub last_balance_timestamp: Option<u64>,
    pub last_top_up_amount: Option<Nat>,
    pub last_top_up_timestamp: Option<u64>,
    pub last_error: Option<String>,
    pub last_poll_timestamp: Option<u64>,
}

#[derive(CandidType, Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct StoredTarget {
    pub config: TargetConfig,
    pub runtime: TargetRuntime,
}

#[derive(CandidType, Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ErrorEntry {
    pub timestamp: u64,
    pub canister_id: Option<Principal>,
    pub message: String,
}

#[derive(CandidType, Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct PersistedState {
    pub version: u32,
    pub paused: bool,
    pub config: BatteryConfig,
    pub targets: Vec<StoredTarget>,
    pub recent_errors: Vec<ErrorEntry>,
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            paused: false,
            config: BatteryConfig::default(),
            targets: Vec::new(),
            recent_errors: Vec::new(),
        }
    }
}

#[derive(CandidType, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TargetStatus {
    pub config: TargetConfig,
    pub last_balance: Option<Nat>,
    pub last_balance_timestamp: Option<u64>,
    pub last_top_up_amount: Option<Nat>,
    pub last_top_up_timestamp: Option<u64>,
    pub last_error: Option<String>,
}

#[derive(CandidType, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BatteryStatus {
    pub cycles: Nat,
    pub paused: bool,
    pub config: BatteryConfig,
    pub targets: Vec<TargetStatus>,
    pub recent_errors: Vec<ErrorEntry>,
}

pub type ApiResult = Result<(), String>;

pub fn nat_to_u128(value: &Nat) -> Result<u128, String> {
    let text = value.0.to_string();
    text.parse::<u128>()
        .map_err(|_| format!("cycles value {text} does not fit in u128"))
}

pub fn validate_target(config: &TargetConfig) -> Result<(), String> {
    if config.canister_id == Principal::anonymous() {
        return Err("canister_id must not be the anonymous principal".to_string());
    }
    if config.canister_id == Principal::management_canister() {
        return Err("cannot monitor the management canister".to_string());
    }
    if config.poll_interval_secs < MIN_POLL_INTERVAL_SECS {
        return Err(format!(
            "poll_interval_secs must be at least {MIN_POLL_INTERVAL_SECS}"
        ));
    }
    let min_cycles = nat_to_u128(&config.min_cycles)?;
    if min_cycles == 0 {
        return Err("min_cycles must be greater than zero".to_string());
    }
    match &config.top_up {
        TopUpRule::Amount(amount) => {
            if nat_to_u128(amount)? == 0 {
                return Err("top-up amount must be greater than zero".to_string());
            }
        }
        TopUpRule::TargetBalance(target) => {
            let target = nat_to_u128(target)?;
            if target <= min_cycles {
                return Err("target balance must be greater than min_cycles".to_string());
            }
        }
    }
    match config.fetcher {
        BalanceFetcher::DirectManagement => {}
        BalanceFetcher::StatusProxy(proxy) => {
            if proxy == Principal::anonymous() || proxy == Principal::management_canister() {
                return Err("status proxy must be a canister principal".to_string());
            }
        }
    }
    Ok(())
}

pub fn validate_battery_config(config: &BatteryConfig) -> Result<(), String> {
    if config.tick_interval_secs == 0 {
        return Err("tick_interval_secs must be greater than zero".to_string());
    }
    let _ = nat_to_u128(&config.min_battery_cycles)?;
    Ok(())
}

/// Cycles to deposit when the observed (freeze-adjusted) balance is at or below `min_cycles`.
pub fn cycles_to_fund(current: u128, min_cycles: u128, rule: &TopUpRule) -> Result<u128, String> {
    if current > min_cycles {
        return Ok(0);
    }
    match rule {
        TopUpRule::Amount(amount) => nat_to_u128(amount),
        TopUpRule::TargetBalance(target) => {
            let target = nat_to_u128(target)?;
            Ok(target.saturating_sub(current))
        }
    }
}

pub fn push_error(errors: &mut Vec<ErrorEntry>, entry: ErrorEntry) {
    errors.push(entry);
    if errors.len() > MAX_RECENT_ERRORS {
        let overflow = errors.len() - MAX_RECENT_ERRORS;
        errors.drain(0..overflow);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_target() -> TargetConfig {
        TargetConfig {
            canister_id: Principal::from_slice(&[1, 2, 3, 4]),
            poll_interval_secs: 60,
            min_cycles: Nat::from(100u64),
            top_up: TopUpRule::Amount(Nat::from(50u64)),
            fetcher: BalanceFetcher::DirectManagement,
        }
    }

    #[test]
    fn rejects_zero_interval_and_zero_threshold() {
        let mut config = sample_target();
        config.poll_interval_secs = 0;
        assert!(validate_target(&config).is_err());

        config = sample_target();
        config.min_cycles = Nat::from(0u64);
        assert!(validate_target(&config).is_err());
    }

    #[test]
    fn rejects_target_balance_not_above_threshold() {
        let mut config = sample_target();
        config.top_up = TopUpRule::TargetBalance(Nat::from(100u64));
        assert!(validate_target(&config).is_err());
    }

    #[test]
    fn funds_fixed_amount_only_at_or_below_threshold() {
        let rule = TopUpRule::Amount(Nat::from(25u64));
        assert_eq!(cycles_to_fund(101, 100, &rule).unwrap(), 0);
        assert_eq!(cycles_to_fund(100, 100, &rule).unwrap(), 25);
        assert_eq!(cycles_to_fund(10, 100, &rule).unwrap(), 25);
    }

    #[test]
    fn funds_up_to_target_balance() {
        let rule = TopUpRule::TargetBalance(Nat::from(200u64));
        assert_eq!(cycles_to_fund(150, 100, &rule).unwrap(), 0);
        assert_eq!(cycles_to_fund(80, 100, &rule).unwrap(), 120);
        assert_eq!(cycles_to_fund(0, 100, &rule).unwrap(), 200);
    }

    #[test]
    fn recent_errors_are_capped() {
        let mut errors = Vec::new();
        for i in 0..(MAX_RECENT_ERRORS + 5) {
            push_error(
                &mut errors,
                ErrorEntry {
                    timestamp: i as u64,
                    canister_id: None,
                    message: format!("e{i}"),
                },
            );
        }
        assert_eq!(errors.len(), MAX_RECENT_ERRORS);
        assert_eq!(errors[0].message, "e5");
    }

    #[test]
    fn persisted_state_round_trips_through_candid() {
        let mut state = PersistedState {
            paused: true,
            ..PersistedState::default()
        };
        state.targets.push(StoredTarget {
            config: sample_target(),
            runtime: TargetRuntime {
                last_balance: Some(Nat::from(42u64)),
                last_balance_timestamp: Some(7),
                last_top_up_amount: Some(Nat::from(9u64)),
                last_top_up_timestamp: Some(8),
                last_error: Some("boom".to_string()),
                last_poll_timestamp: Some(7),
            },
        });
        let bytes = candid::encode_one(&state).unwrap();
        let decoded: PersistedState = candid::decode_one(&bytes).unwrap();
        assert_eq!(decoded, state);
    }
}
