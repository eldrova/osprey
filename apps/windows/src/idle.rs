//! When the app gives its working set back. No `cfg`, so the rule is tested anywhere.
//!
//! The app trims its working set once on each way into quiet: the flyout hidden, and no send,
//! receive, Ask or pairing running. A trim frees no memory, it only lets the system take pages
//! back until they are touched again, so it runs once per quiet spell and never on a timer.

/// What `Quiet::settle` reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Activity {
    pub panel_open: bool,
    /// A send or a receive is running.
    pub transfer: bool,
    /// An Ask waits for an answer.
    pub ask: bool,
    /// A code or visible mode runs, with its timer armed.
    pub pairing: bool,
}

impl Activity {
    pub fn quiet(&self) -> bool {
        !(self.panel_open || self.transfer || self.ask || self.pairing)
    }
}

/// Remembers whether this quiet spell was already trimmed.
#[derive(Debug, Clone, Copy, Default)]
pub struct Quiet {
    trimmed: bool,
}

impl Quiet {
    /// True once when `now` is quiet after anything ran, false until something runs again.
    pub fn settle(&mut self, now: Activity) -> bool {
        if !now.quiet() {
            self.trimmed = false;
            return false;
        }
        !std::mem::replace(&mut self.trimmed, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUIET: Activity = Activity { panel_open: false, transfer: false, ask: false, pairing: false };
    const OPEN: Activity = Activity { panel_open: true, ..QUIET };

    #[test]
    fn a_hide_into_quiet_trims_once() {
        let mut quiet = Quiet::default();
        assert!(!quiet.settle(OPEN));
        assert!(quiet.settle(QUIET));
        // A second check with nothing run in between does nothing.
        assert!(!quiet.settle(QUIET));
    }

    #[test]
    fn a_show_and_hide_trims_again() {
        let mut quiet = Quiet::default();
        assert!(quiet.settle(QUIET));
        assert!(!quiet.settle(OPEN));
        assert!(quiet.settle(QUIET));
    }

    #[test]
    fn a_transfer_ending_while_hidden_trims() {
        let mut quiet = Quiet::default();
        assert!(quiet.settle(QUIET));
        assert!(!quiet.settle(Activity { transfer: true, ..QUIET }));
        assert!(quiet.settle(QUIET));
    }

    #[test]
    fn a_transfer_ending_while_open_waits_for_the_hide() {
        let mut quiet = Quiet::default();
        assert!(!quiet.settle(Activity { transfer: true, ..OPEN }));
        assert!(!quiet.settle(OPEN));
        assert!(quiet.settle(QUIET));
    }

    #[test]
    fn an_ask_or_pairing_holds_the_trim() {
        let mut quiet = Quiet::default();
        assert!(!quiet.settle(Activity { ask: true, ..QUIET }));
        assert!(!quiet.settle(Activity { pairing: true, ..QUIET }));
        assert!(quiet.settle(QUIET));
    }
}
