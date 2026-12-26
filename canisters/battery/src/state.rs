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

pub fn allocate_registration_id(state: &mut PersistedState) -> u64 {
    if state.next_registration_id == 0 {
        state.next_registration_id = 1;
    }
    let registration_id = state.next_registration_id;
    state.next_registration_id = state.next_registration_id.saturating_add(1);
    registration_id
}

pub fn restore_from_stable() {
    match ic_cdk::storage::stable_restore::<(PersistedState,)>() {
        Ok((mut state,)) => {
            if state.version == 0 {
                state.version = STATE_VERSION;
            }
            if state.next_registration_id == 0 {
                let max_id = state
                    .targets
                    .iter()
                    .map(|target| target.registration_id)
                    .max()
                    .unwrap_or(0);
                state.next_registration_id = max_id.saturating_add(1).max(1);
            }
            replace_state(state);
        }
        Err(err) => {
            ic_cdk::trap(format!("failed to restore battery state: {err}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_ids_increase_and_are_not_reused() {
        let mut state = PersistedState::default();
        assert_eq!(allocate_registration_id(&mut state), 1);
        assert_eq!(allocate_registration_id(&mut state), 2);
        assert_eq!(state.next_registration_id, 3);
    }
}
