use ic_cdk::{query, update};

#[query]
fn ping() -> String {
    "ok".to_string()
}

#[update]
fn burn(iterations: u64) {
    let mut acc = 0u64;
    for i in 0..iterations {
        acc = acc.wrapping_add(i);
    }
    if acc == u64::MAX {
        ic_cdk::trap("unreachable");
    }
}

ic_cdk::export_candid!();
