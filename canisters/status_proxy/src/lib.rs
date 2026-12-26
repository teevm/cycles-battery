//! Minimal read-only status proxy.
//!
//! The canister exposes only `canister_status` and `canister_status_batch`.
//! Both methods forward to the management canister and return the same
//! `canister_status` record. There are no upgrade, stop, delete, or settings
//! methods. After a reproducible build is verified, remove every controller so
//! the proxy is blackholed.
//!
//! Optional `InitArgs.allowed_callers` restricts who may query status. An empty
//! list keeps the proxy open. Persist the allowlist in stable memory so an
//! upgrade before blackholing keeps the same callers.

use candid::{CandidType, Deserialize, Principal};
use ic_cdk::management_canister::{
    canister_status as mgmt_canister_status, CanisterStatusArgs, CanisterStatusResult,
};
use ic_cdk::{init, post_upgrade, pre_upgrade, update};
use serde::Serialize;
use std::cell::RefCell;

const MAX_BATCH: usize = 20;

#[derive(CandidType, Deserialize, Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct InitArgs {
    pub allowed_callers: Vec<Principal>,
}

thread_local! {
    static ALLOWED_CALLERS: RefCell<Vec<Principal>> = const { RefCell::new(Vec::new()) };
}

fn set_allowed_callers(callers: Vec<Principal>) {
    ALLOWED_CALLERS.with(|slot| {
        *slot.borrow_mut() = callers;
    });
}

fn allowed_callers() -> Vec<Principal> {
    ALLOWED_CALLERS.with(|slot| slot.borrow().clone())
}

fn authorize_caller() {
    let allowed = allowed_callers();
    if allowed.is_empty() {
        return;
    }
    let caller = ic_cdk::api::msg_caller();
    if !allowed.contains(&caller) {
        ic_cdk::trap(format!(
            "caller {caller} is not allowed to query canister_status"
        ));
    }
}

fn apply_init(args: Option<InitArgs>) {
    let callers = args.map(|args| args.allowed_callers).unwrap_or_default();
    set_allowed_callers(callers);
}

#[init]
fn init(args: Option<InitArgs>) {
    apply_init(args);
    save_to_stable();
}

#[pre_upgrade]
fn pre_upgrade() {
    save_to_stable();
}

#[post_upgrade]
fn post_upgrade(args: Option<InitArgs>) {
    match ic_cdk::storage::stable_restore::<(Vec<Principal>,)>() {
        Ok((callers,)) => set_allowed_callers(callers),
        Err(err) => match args {
            Some(args) => apply_init(Some(args)),
            None => ic_cdk::trap(format!(
                "status_proxy upgrade failed to restore allowed_callers and no upgrade args were supplied: {err}"
            )),
        },
    }
}

fn save_to_stable() {
    ic_cdk::storage::stable_save((allowed_callers(),))
        .expect("failed to persist status_proxy state");
}

#[update]
async fn canister_status(args: CanisterStatusArgs) -> CanisterStatusResult {
    authorize_caller();
    mgmt_canister_status(&args)
        .await
        .unwrap_or_else(|err| ic_cdk::trap(format!("canister_status failed: {err}")))
}

#[derive(CandidType, Deserialize)]
struct BatchStatus {
    canister_id: Principal,
    status: CanisterStatusResult,
}

#[update]
async fn canister_status_batch(canister_ids: Vec<Principal>) -> Vec<BatchStatus> {
    authorize_caller();
    if canister_ids.len() > MAX_BATCH {
        ic_cdk::trap(format!(
            "canister_status_batch accepts at most {MAX_BATCH} canister ids"
        ));
    }

    let mut results = Vec::with_capacity(canister_ids.len());
    for canister_id in canister_ids {
        let status = mgmt_canister_status(&CanisterStatusArgs { canister_id })
            .await
            .unwrap_or_else(|err| {
                ic_cdk::trap(format!("canister_status failed for {canister_id}: {err}"))
            });
        results.push(BatchStatus {
            canister_id,
            status,
        });
    }
    results
}

ic_cdk::export_candid!();

#[cfg(test)]
mod tests {
    #[test]
    fn exported_candid_matches_checked_in_did() {
        let declared = include_str!("../status_proxy.did");
        let actual = crate::__export_service();
        candid_parser::utils::service_equal(
            candid_parser::utils::CandidSource::Text(declared),
            candid_parser::utils::CandidSource::Text(&actual),
        )
        .unwrap_or_else(|err| panic!("status_proxy.did mismatch: {err}\nactual:\n{actual}"));
    }

    #[test]
    fn candid_interface_has_only_status_methods() {
        let actual = crate::__export_service();
        for forbidden in [
            "install_code",
            "stop_canister",
            "start_canister",
            "delete_canister",
            "update_settings",
            "deposit_cycles",
            "provisional_create_canister_with_cycles",
        ] {
            assert!(
                !actual.contains(forbidden),
                "status_proxy must not export {forbidden}"
            );
        }
        assert!(actual.contains("canister_status"));
        assert!(actual.contains("canister_status_batch"));
    }
}
