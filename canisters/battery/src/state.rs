use crate::types::{PersistedState, STATE_VERSION};
use std::cell::RefCell;

thread_local! {
    static STATE: RefCell<PersistedState> = RefCell::new(PersistedState::default());
}

pub fn with_state<R>(f: impl FnOnce(&PersistedState) -> R) -> R {
    STATE.with(|state| f(&state.borrow()))
}

pub fn with_state_mut<R>(f: impl FnOnce(&mut PersistedState) -> R) -> R {
    STATE.with(|state| f(&mut state.borrow_mut()))
}

pub fn replace_state(state: PersistedState) {
    STATE.with(|slot| {
        *slot.borrow_mut() = state;
    });
}

pub fn save_to_stable() {
    with_state(|state| {
        ic_cdk::storage::stable_save((state.clone(),)).expect("failed to persist battery state");
    });
}

pub fn restore_from_stable() {
    match ic_cdk::storage::stable_restore::<(PersistedState,)>() {
        Ok((mut state,)) => {
            if state.version == 0 {
                state.version = STATE_VERSION;
            }
            replace_state(state);
        }
        Err(err) => {
            ic_cdk::trap(format!("failed to restore battery state: {err}"));
        }
    }
}
