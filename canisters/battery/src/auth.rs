use candid::Principal;

pub fn require_controller() -> Result<Principal, String> {
    let caller = ic_cdk::api::msg_caller();
    if ic_cdk::api::is_controller(&caller) {
        Ok(caller)
    } else {
        Err("caller is not a controller of the battery canister".to_string())
    }
}

pub fn trap_unless_controller() {
    if let Err(message) = require_controller() {
        ic_cdk::trap(message);
    }
}
