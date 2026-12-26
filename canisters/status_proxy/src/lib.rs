//! Minimal read-only status proxy.
//!
//! The canister exposes only `canister_status` and `canister_status_batch`.
//! Both methods forward to the management canister and return the same
//! `canister_status` record. There are no upgrade, stop, delete, or settings
//! methods. After a reproducible build is verified, remove every controller so
//! the proxy is blackholed.

use candid::Principal;
use ic_cdk::management_canister::{
    canister_status as mgmt_canister_status, CanisterStatusArgs, CanisterStatusResult,
};
use ic_cdk::update;

const MAX_BATCH: usize = 20;

#[update]
async fn canister_status(args: CanisterStatusArgs) -> CanisterStatusResult {
    mgmt_canister_status(&args)
        .await
        .unwrap_or_else(|err| ic_cdk::trap(format!("canister_status failed: {err}")))
}

#[derive(candid::CandidType, candid::Deserialize)]
struct BatchStatus {
    canister_id: Principal,
    status: CanisterStatusResult,
}

#[update]
async fn canister_status_batch(canister_ids: Vec<Principal>) -> Vec<BatchStatus> {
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
