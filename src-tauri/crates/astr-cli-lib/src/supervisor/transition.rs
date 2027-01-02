//! Table-driven slot transition rules.
//!
//! The legal lifecycle matrix lives here exactly once; both user/API-driven
//! operations and the runtime monitor consult [`transition`] before committing
//! a state change. An event not applicable in the current phase yields `None`.

use crate::instance::types::InstanceState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotKind {
    Idle,
    Starting,
    Live,
    Stopping,
}

impl SlotKind {
    pub fn as_state(self) -> InstanceState {
        match self {
            Self::Idle => InstanceState::Stopped,
            Self::Starting => InstanceState::Starting,
            Self::Live => InstanceState::Running,
            Self::Stopping => InstanceState::Stopping,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleEvent {
    StartRequested,
    LaunchSucceeded,
    LaunchFailed,
    StopRequested,
    StopCompleted,
    StopFailed,
    ProcessDied,
}

/// The legal transition matrix: `(current, event) -> target`.
///
/// A stop during startup cancels the launch over its watch channel.
/// The operation lock serializes StopRequested after launch completion.
pub fn transition(current: SlotKind, event: LifecycleEvent) -> Option<SlotKind> {
    use LifecycleEvent as Ev;
    use SlotKind as K;

    let target = match (current, event) {
        (K::Idle, Ev::StartRequested) => K::Starting,
        (K::Starting, Ev::LaunchSucceeded) => K::Live,
        (K::Starting, Ev::LaunchFailed) => K::Idle,
        (K::Live, Ev::StopRequested) => K::Stopping,
        (K::Stopping, Ev::StopCompleted) => K::Idle,
        (K::Stopping, Ev::StopFailed) => K::Live,
        (K::Live, Ev::ProcessDied) => K::Idle,
        _ => return None,
    };
    Some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_allows_only_the_expected_transitions() {
        use LifecycleEvent as E;
        use SlotKind::{Idle, Live, Starting, Stopping};

        // Columns are the current state. None means reject the event.
        let states = [Idle, Starting, Live, Stopping];
        let cases = [
            (E::StartRequested, [Some(Starting), None, None, None]),
            (E::LaunchSucceeded, [None, Some(Live), None, None]),
            (E::LaunchFailed, [None, Some(Idle), None, None]),
            (E::StopRequested, [None, None, Some(Stopping), None]),
            (E::StopCompleted, [None, None, None, Some(Idle)]),
            (E::StopFailed, [None, None, None, Some(Live)]),
            (E::ProcessDied, [None, None, Some(Idle), None]),
        ];
        for (event, targets) in cases {
            for (state, target) in states.into_iter().zip(targets) {
                assert_eq!(transition(state, event), target, "{state:?} + {event:?}");
            }
        }
    }
}
