//! Pure modifier state machine. Ordinary keys are never recorded.
#![forbid(unsafe_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Key {
    LeftWin,
    LeftAlt,
    RightWin,
    RightAlt,
}

impl Key {
    pub const ALL: [Self; 4] = [
        Self::LeftWin,
        Self::LeftAlt,
        Self::RightWin,
        Self::RightAlt,
    ];

    pub fn target(self) -> Self {
        match self {
            Self::LeftWin => Self::LeftAlt,
            Self::LeftAlt => Self::LeftWin,
            Self::RightWin => Self::RightAlt,
            Self::RightAlt => Self::RightWin,
        }
    }

    pub fn is_right(self) -> bool {
        matches!(self, Self::RightWin | Self::RightAlt)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Down,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Disabled,
    Enabled,
    Draining,
    Fault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Idle,
    // Original down was passed to Windows; its up must also pass.
    Native,
    // Original down was suppressed and target down was accepted by SendInput.
    Held,
    // Source up arrived, but the target up failed.
    Owed,
    // Target was released by emergency recovery; suppress source up/repeats.
    Suppressed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Pass,
    Suppress,
}

#[derive(Debug)]
pub struct Engine {
    mode: Mode,
    slots: [Slot; 4],
    right: bool,
    failures: u64,
    injected: u64,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            mode: Mode::Disabled,
            slots: [Slot::Idle; 4],
            right: false,
            failures: 0,
            injected: 0,
        }
    }
}

impl Engine {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn right_enabled(&self) -> bool {
        self.right
    }

    pub fn failures(&self) -> u64 {
        self.failures
    }

    pub fn injected(&self) -> u64 {
        self.injected
    }

    pub fn owned_mask(&self) -> u8 {
        Key::ALL.iter().fold(0, |mask, key| {
            if matches!(self.slots[*key as usize], Slot::Held | Slot::Owed) {
                mask | (1 << key.target() as u8)
            } else {
                mask
            }
        })
    }

    pub fn has_pending(&self) -> bool {
        self.slots.iter().any(|s| *s != Slot::Idle)
    }

    pub fn set_right(&mut self, right: bool) -> bool {
        if self.mode != Mode::Disabled || self.has_pending() {
            return false;
        }
        self.right = right;
        true
    }

    pub fn enable(&mut self, modifiers_clear: bool) -> bool {
        if self.mode != Mode::Disabled || !modifiers_clear || self.has_pending() {
            return false;
        }
        self.mode = Mode::Enabled;
        true
    }

    pub fn request_stop(&mut self) {
        if self.mode == Mode::Enabled {
            self.mode = Mode::Draining;
        }
        self.finish_drain();
    }

    fn finish_drain(&mut self) {
        if self.mode == Mode::Draining && !self.has_pending() {
            self.mode = Mode::Disabled;
        }
    }

    fn emit(&mut self, key: Key, edge: Edge, send: &mut impl FnMut(Key, Edge) -> bool) -> bool {
        if send(key, edge) {
            self.injected = self.injected.saturating_add(1);
            true
        } else {
            self.failures = self.failures.saturating_add(1);
            self.mode = Mode::Fault;
            false
        }
    }

    pub fn handle(
        &mut self,
        key: Key,
        edge: Edge,
        mut send: impl FnMut(Key, Edge) -> bool,
    ) -> Decision {
        let i = key as usize;
        if key.is_right() && !self.right {
            return Decision::Pass;
        }
        let decision = match (self.slots[i], edge) {
            (Slot::Idle, Edge::Down) if matches!(self.mode, Mode::Enabled | Mode::Draining) => {
                if self.emit(key.target(), Edge::Down, &mut send) {
                    self.slots[i] = Slot::Held;
                    Decision::Suppress
                } else {
                    self.slots[i] = Slot::Native;
                    Decision::Pass
                }
            }
            (Slot::Idle, Edge::Down) => {
                // Keep the complete native down/up pair when faulted.
                if self.mode != Mode::Disabled {
                    self.slots[i] = Slot::Native;
                }
                Decision::Pass
            }
            (Slot::Idle, Edge::Up) => Decision::Pass,
            (Slot::Native, Edge::Down) => Decision::Pass,
            (Slot::Native, Edge::Up) => {
                self.slots[i] = Slot::Idle;
                Decision::Pass
            }
            (Slot::Held | Slot::Owed | Slot::Suppressed, Edge::Down) => Decision::Suppress,
            (Slot::Held | Slot::Owed, Edge::Up) => {
                if self.emit(key.target(), Edge::Up, &mut send) {
                    self.slots[i] = Slot::Idle;
                } else {
                    self.slots[i] = Slot::Owed;
                }
                Decision::Suppress
            }
            (Slot::Suppressed, Edge::Up) => {
                self.slots[i] = Slot::Idle;
                Decision::Suppress
            }
        };
        self.finish_drain();
        decision
    }

    /// Release only successfully injected targets. A failed up remains owned.
    /// The hook must remain installed while owned output is unresolved.
    pub fn emergency(&mut self, mut send: impl FnMut(Key, Edge) -> bool) -> bool {
        self.mode = Mode::Disabled;
        for key in Key::ALL {
            let i = key as usize;
            let slot = self.slots[i];
            if matches!(slot, Slot::Held | Slot::Owed)
                && self.emit(key.target(), Edge::Up, &mut send)
            {
                self.slots[i] = if slot == Slot::Held {
                    Slot::Suppressed
                } else {
                    Slot::Idle
                };
            }
        }
        if self.owned_mask() != 0 {
            self.mode = Mode::Fault;
            false
        } else {
            true
        }
    }

    /// Only after a confirmed session boundary or explicit emergency reset.
    /// Do not discard an unresolved injected target.
    pub fn reset_sources(&mut self) -> bool {
        if self.owned_mask() != 0 {
            return false;
        }
        self.slots = [Slot::Idle; 4];
        self.mode = Mode::Disabled;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled() -> Engine {
        let mut e = Engine::default();
        assert!(e.enable(true));
        e
    }

    #[test]
    fn default_is_passthrough() {
        let mut e = Engine::default();
        for key in Key::ALL {
            for edge in [Edge::Down, Edge::Up] {
                assert_eq!(e.handle(key, edge, |_, _| panic!()), Decision::Pass);
            }
        }
        assert!(!e.has_pending());
    }

    #[test]
    fn held_alt_survives_repeated_tab() {
        let mut e = enabled();
        let mut events = vec![];
        let mut send = |key, edge| {
            events.push((key, edge));
            true
        };
        assert_eq!(
            e.handle(Key::LeftWin, Edge::Down, &mut send),
            Decision::Suppress
        );
        // Ordinary Tab down/up never enters the engine.
        for _ in 0..10 {
            assert_eq!(e.owned_mask(), 1 << Key::LeftAlt as u8);
        }
        assert_eq!(
            e.handle(Key::LeftWin, Edge::Up, &mut send),
            Decision::Suppress
        );
        assert_eq!(
            events,
            [(Key::LeftAlt, Edge::Down), (Key::LeftAlt, Edge::Up)]
        );
        assert_eq!(e.owned_mask(), 0);
    }

    #[test]
    fn repeat_down_does_not_inject() {
        let mut e = enabled();
        for _ in 0..20 {
            assert_eq!(e.handle(Key::LeftAlt, Edge::Down, |_, _| true), Decision::Suppress);
        }
        assert_eq!(e.injected(), 1);
        e.handle(Key::LeftAlt, Edge::Up, |_, _| true);
        assert_eq!(e.injected(), 2);
    }

    #[test]
    fn right_side_is_opt_in() {
        let mut e = enabled();
        assert_eq!(e.handle(Key::RightAlt, Edge::Down, |_, _| panic!()), Decision::Pass);
        e.request_stop();
        assert!(e.set_right(true));
        assert!(e.enable(true));
        assert_eq!(e.handle(Key::RightAlt, Edge::Down, |k, _| k == Key::RightWin), Decision::Suppress);
        e.handle(Key::RightWin, Edge::Down, |_, _| true);
        e.handle(Key::RightAlt, Edge::Up, |_, _| true);
        assert_eq!(e.owned_mask(), 1 << Key::RightAlt as u8);
        e.handle(Key::RightWin, Edge::Up, |_, _| true);
        assert!(!e.has_pending());
    }

    #[test]
    fn drain_keeps_mapping_until_all_modifiers_release() {
        let mut e = enabled();
        e.handle(Key::LeftWin, Edge::Down, |_, _| true);
        e.request_stop();
        assert_eq!(e.mode(), Mode::Draining);
        assert_eq!(e.handle(Key::LeftAlt, Edge::Down, |_, _| true), Decision::Suppress);
        e.handle(Key::LeftWin, Edge::Up, |_, _| true);
        assert_eq!(e.mode(), Mode::Draining);
        assert_eq!(e.handle(Key::LeftAlt, Edge::Up, |_, _| true), Decision::Suppress);
        assert_eq!(e.mode(), Mode::Disabled);
    }

    #[test]
    fn injection_down_failure_passes_original() {
        let mut e = enabled();
        assert_eq!(e.handle(Key::LeftWin, Edge::Down, |_, _| false), Decision::Pass);
        assert_eq!(e.mode(), Mode::Fault);
        assert_eq!(e.owned_mask(), 0);
        assert_eq!(e.handle(Key::LeftWin, Edge::Up, |_, _| panic!()), Decision::Pass);
        assert_eq!(e.failures(), 1);
        assert!(e.emergency(|_, _| panic!()));
        assert!(e.enable(true));
    }

    #[test]
    fn failed_up_is_retried_without_losing_ownership() {
        let mut e = enabled();
        e.handle(Key::LeftWin, Edge::Down, |_, _| true);
        assert_eq!(e.handle(Key::LeftWin, Edge::Up, |_, _| false), Decision::Suppress);
        assert!(!e.reset_sources());
        assert!(!e.emergency(|_, _| false));
        assert_eq!(e.mode(), Mode::Fault);
        assert!(e.emergency(|key, edge| key == Key::LeftAlt && edge == Edge::Up));
        assert_eq!(e.owned_mask(), 0);
        assert!(e.reset_sources());
    }

    #[test]
    fn emergency_suppresses_later_source_up() {
        let mut e = enabled();
        e.handle(Key::LeftWin, Edge::Down, |_, _| true);
        assert!(e.emergency(|_, edge| edge == Edge::Up));
        assert!(!e.enable(true));
        assert_eq!(e.handle(Key::LeftWin, Edge::Up, |_, _| panic!()), Decision::Suppress);
        assert!(e.enable(true));
    }

    #[test]
    fn guard_refuses_held_keys_and_live_profile_change() {
        let mut e = Engine::default();
        assert!(!e.enable(false));
        assert!(e.enable(true));
        assert!(!e.set_right(true));
        assert!(!e.enable(true));
        e.request_stop();
        assert_eq!(e.mode(), Mode::Disabled);
    }
}
