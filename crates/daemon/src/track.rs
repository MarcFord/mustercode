//! Combines what an agent reports with what its screen shows.

use std::time::{Duration, Instant};

use mustercode_protocol::State;

use crate::detect::Reading;

/// A reporting agent knows best. Its screen wins only after disagreeing for
/// this long, as when the user interrupts a turn and no report follows.
const SETTLE_REPORTING: Duration = Duration::from_millis(1500);
/// A half-drawn screen can look idle or unfamiliar for a moment.
const SETTLE: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub struct Tracker {
    pub state: State,
    pub turns: u64,
    /// The agent reports its own state.
    reporting: bool,
    /// What the screen shows instead, and since when.
    candidate: Option<(State, Instant)>,
}

impl Default for Tracker {
    fn default() -> Self {
        Self { state: State::Unknown, turns: 0, reporting: false, candidate: None }
    }
}

impl Tracker {
    pub fn report(&mut self, state: State) {
        self.reporting = true;
        self.candidate = None;
        self.set(state);
    }

    pub fn set(&mut self, state: State) {
        if state == State::Done {
            self.turns += 1;
        }
        self.state = state;
    }

    /// The agent ended, or another program took its place.
    pub fn reset(&mut self) {
        *self = Self { turns: self.turns, ..Self::default() };
    }

    pub fn seen(&mut self) {
        if self.state == State::Done {
            self.state = State::Idle;
        }
    }

    pub fn undecided(&self) -> bool {
        self.candidate.is_some()
    }

    /// Returns when to look again, if the screen has yet to settle.
    pub fn observe(&mut self, reading: Reading, now: Instant) -> Option<Instant> {
        let shown = match reading {
            Reading::State(state) => state,
            Reading::IdleTitle if !self.reporting => State::Idle,
            Reading::Unknown if !self.reporting => State::Unknown,
            Reading::IdleTitle | Reading::Unknown | Reading::Unchanged => {
                self.candidate = None;
                return None;
            }
        };
        if shown == self.state || (shown, self.state) == (State::Idle, State::Done) {
            self.candidate = None;
            return None;
        }
        let since = match self.candidate {
            Some((candidate, since)) if candidate == shown => since,
            _ => now,
        };
        let settle = match shown {
            _ if self.reporting => SETTLE_REPORTING,
            State::Working | State::NeedsYou => Duration::ZERO,
            _ => SETTLE,
        };
        if now < since + settle {
            self.candidate = Some((shown, since));
            return Some(since + settle);
        }
        self.candidate = None;
        // A reporting agent would have said that it finished.
        let finished = !self.reporting && self.state == State::Working && shown == State::Idle;
        self.set(if finished { State::Done } else { shown });
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: Reading = Reading::State(State::Idle);
    const WORKING: Reading = Reading::State(State::Working);

    #[test]
    fn screen_only_agent_finishes_a_turn() {
        let (mut tracker, start) = (Tracker::default(), Instant::now());
        assert_eq!(tracker.observe(WORKING, start), None);
        assert_eq!(tracker.state, State::Working);
        let again = tracker.observe(IDLE, start).unwrap();
        assert_eq!(tracker.state, State::Working);
        assert_eq!(tracker.observe(IDLE, again), None);
        assert_eq!((tracker.state, tracker.turns), (State::Done, 1));
        // The idle screen does not take "done" away before the user has seen it.
        assert_eq!(tracker.observe(IDLE, again + SETTLE * 9), None);
        assert_eq!(tracker.state, State::Done);
        tracker.seen();
        assert_eq!(tracker.state, State::Idle);
    }

    #[test]
    fn unfamiliar_screens_become_unknown() {
        let (mut tracker, start) = (Tracker::default(), Instant::now());
        tracker.observe(WORKING, start);
        tracker.observe(Reading::Unknown, start);
        tracker.observe(Reading::Unknown, start + SETTLE);
        assert_eq!((tracker.state, tracker.turns), (State::Unknown, 0));
    }

    #[test]
    fn a_title_does_not_hide_a_question() {
        let (mut tracker, start) = (Tracker::default(), Instant::now());
        tracker.report(State::NeedsYou);
        tracker.observe(Reading::IdleTitle, start);
        tracker.observe(Reading::IdleTitle, start + SETTLE_REPORTING * 2);
        assert_eq!(tracker.state, State::NeedsYou);
        // Without reports, the title is all there is.
        let mut tracker = Tracker::default();
        tracker.observe(Reading::IdleTitle, start);
        tracker.observe(Reading::IdleTitle, start + SETTLE);
        assert_eq!(tracker.state, State::Idle);
    }

    #[test]
    fn a_short_flicker_changes_nothing() {
        let (mut tracker, start) = (Tracker::default(), Instant::now());
        tracker.observe(WORKING, start);
        tracker.observe(IDLE, start);
        tracker.observe(WORKING, start + SETTLE / 2);
        assert!(tracker.observe(IDLE, start + SETTLE).is_some());
        assert_eq!(tracker.state, State::Working);
    }

    #[test]
    fn reports_come_first_but_an_interrupted_turn_ends() {
        let (mut tracker, start) = (Tracker::default(), Instant::now());
        tracker.report(State::Working);
        // The screen has not caught up with the report yet.
        assert!(tracker.observe(IDLE, start).is_some());
        assert_eq!(tracker.observe(WORKING, start), None);
        tracker.observe(IDLE, start);
        tracker.observe(IDLE, start + SETTLE_REPORTING);
        assert_eq!((tracker.state, tracker.turns), (State::Idle, 0));
        tracker.report(State::Done);
        assert_eq!(tracker.observe(Reading::Unknown, start), None);
        assert_eq!((tracker.state, tracker.turns), (State::Done, 1));
    }
}
