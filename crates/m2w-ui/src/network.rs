//! Why a device may be missing on Windows: a network set to Public, or Windows Firewall keeping
//! peers out, and the first run's explanation of the firewall prompt. The Windows app reads the
//! firewall through `INetFwPolicy2` and hands the facts here; nothing here touches the OS.
//!
//! A firewall drops what it blocks without a word, and a connection to this PC's own address
//! never passes it, so the app cannot watch a connection fail. What it can read is the
//! firewall's own state, which decides it: whether the firewall is on for the active profile,
//! whether it blocks every incoming connection there, its default for incoming connections, and
//! the rules for this program.

/// `NET_FW_PROFILE2_DOMAIN`, `_PRIVATE` and `_PUBLIC`, as `CurrentProfileTypes` and a rule's
/// `Profiles` hold them.
pub const PROFILE_DOMAIN: i32 = 1;
pub const PROFILE_PRIVATE: i32 = 2;
pub const PROFILE_PUBLIC: i32 = 4;

/// `NET_FW_IP_PROTOCOL_TCP` and `_ANY`.
pub const PROTOCOL_TCP: i32 = 6;
pub const PROTOCOL_ANY: i32 = 256;

/// The rule the app adds, by name. It is the product's name, which neither language translates.
pub const RULE_NAME: &str = "Mac2Windows";

/// The remote addresses the app's rule lets in, as `INetFwRule::RemoteAddresses` takes them: the
/// networks this PC is on, never the whole internet. A Mac on the same network is all it serves.
/// A rule an older version added allows every address; the next Allow replaces it, since
/// `add_rule` removes every rule of `RULE_NAME` first.
pub const REMOTE_ADDRESSES: &str = "LocalSubnet";

/// The argument the elevated copy of the app runs with: it adds the rule and exits.
pub const ADD_RULE_ARG: &str = "--add-firewall-rule";

/// The network profiles in use now. A PC can be on several networks at once, each with its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Profiles {
    pub domain: bool,
    pub private: bool,
    pub public: bool,
}

impl Profiles {
    /// From `INetFwPolicy2::CurrentProfileTypes`.
    pub fn from_mask(mask: i32) -> Profiles {
        Profiles {
            domain: mask & PROFILE_DOMAIN != 0,
            private: mask & PROFILE_PRIVATE != 0,
            public: mask & PROFILE_PUBLIC != 0,
        }
    }

    /// Every network in use is Public, so discovery is blocked. A Public adapter beside a
    /// Private one, such as Hyper-V's or WSL's virtual adapter next to home Wi-Fi, does not
    /// count: devices on the Private network still find this PC.
    pub fn only_public(self) -> bool {
        self.public && !self.private && !self.domain
    }
}

/// The firewall's settings for one profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileState {
    /// `FirewallEnabled`.
    pub enabled: bool,
    /// `BlockAllInboundTraffic`: incoming connections are blocked, allowed apps included.
    pub block_all: bool,
    /// `DefaultInboundAction` is Allow, which Windows does not set by itself.
    pub default_allows: bool,
}

impl Default for ProfileState {
    /// Windows' own defaults: on, with incoming connections blocked unless a rule allows them.
    fn default() -> ProfileState {
        ProfileState {
            enabled: true,
            block_all: false,
            default_allows: false,
        }
    }
}

/// The parts of one firewall rule the decision reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    /// `ApplicationName`, empty for a rule that names no program.
    pub program: String,
    pub enabled: bool,
    /// `Direction` is incoming.
    pub inbound: bool,
    /// `Action` is Allow; otherwise Block.
    pub allow: bool,
    /// `Profiles`, a mask of `PROFILE_*`; Windows writes all bits for "all".
    pub profiles: i32,
    /// `Protocol`.
    pub protocol: i32,
}

impl Rule {
    /// The elevated copy turns this rule off before it adds its own: an enabled Block rule for
    /// incoming connections to `program` on a Private or Domain network. Windows makes such rules
    /// when a person cancels its prompt, and they would win over the app's rule. The rule is
    /// turned off, not removed, because Windows names its Allow and Block rules alike, so a
    /// removal by name could take an Allow rule, and a rule turned off can be turned on again.
    pub fn stands_in_the_way(&self, program: &str) -> bool {
        self.enabled
            && self.inbound
            && !self.allow
            && self.profiles & (PROFILE_PRIVATE | PROFILE_DOMAIN) != 0
            && same_program(&self.program, program)
    }

    /// The rule speaks about incoming TCP connections to `program` on `profile`.
    fn covers(&self, program: &str, profile: i32) -> bool {
        self.enabled
            && self.inbound
            && self.profiles & profile != 0
            && (self.protocol == PROTOCOL_TCP || self.protocol == PROTOCOL_ANY)
            && same_program(&self.program, program)
    }
}

/// What the firewall says, read without elevation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Firewall {
    pub domain: ProfileState,
    pub private: ProfileState,
    pub public: ProfileState,
    /// The rules that name a program. Others never make the decision.
    pub rules: Vec<Rule>,
}

impl Firewall {
    /// Whether the firewall lets incoming TCP connections reach `program` on `profile`. A Block
    /// rule wins over an Allow rule, as in Windows.
    pub fn lets_in(&self, program: &str, profile: i32) -> bool {
        let state = match profile {
            PROFILE_DOMAIN => self.domain,
            PROFILE_PRIVATE => self.private,
            _ => self.public,
        };
        if !state.enabled {
            return true;
        }
        if state.block_all {
            return false;
        }
        let rules = || self.rules.iter().filter(|rule| rule.covers(program, profile));
        if rules().any(|rule| !rule.allow) {
            return false;
        }
        state.default_allows || rules().any(|rule| rule.allow)
    }

    /// Incoming connections fail: on no network in use but a Public one does the firewall let
    /// them reach `program`. Public networks are left to `Warning::PublicNetwork`, since the
    /// app's rule leaves them out. False with no Private or Domain network in use.
    pub fn blocks(&self, program: &str, profiles: Profiles) -> bool {
        let active: Vec<i32> = [(profiles.domain, PROFILE_DOMAIN), (profiles.private, PROFILE_PRIVATE)]
            .into_iter()
            .filter_map(|(on, profile)| on.then_some(profile))
            .collect();
        !active.is_empty() && active.iter().all(|profile| !self.lets_in(program, *profile))
    }
}

/// The two programs are the same file: Windows paths compare without case, with either slash,
/// and with or without the `\\?\` long path prefix. An empty path names no program.
pub fn same_program(a: &str, b: &str) -> bool {
    fn plain(path: &str) -> String {
        let path = path.trim().trim_matches('"');
        let path = path.strip_prefix(r"\\?\").unwrap_or(path);
        path.replace('/', "\\").to_lowercase()
    }
    let (a, b) = (plain(a), plain(b));
    !a.is_empty() && a == b
}

/// What the idle panel warns about, above the devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warning {
    /// Every network in use is Public: discovery is blocked. Links to the setting.
    PublicNetwork,
    /// The firewall keeps incoming connections out. Offers to add the rule.
    Firewall,
}

/// The warning for what the app read, None when it could not read something. A Public network
/// comes first: it blocks discovery itself, and the app's rule does not cover it.
pub fn warning(profiles: Option<Profiles>, firewall: Option<&Firewall>, program: &str)
    -> Option<Warning> {
    let profiles = profiles?;
    if profiles.only_public() {
        return Some(Warning::PublicNetwork);
    }
    firewall.filter(|firewall| firewall.blocks(program, profiles)).map(|_| Warning::Firewall)
}

/// The first run's explanation of the firewall prompt, before the engine starts, because the
/// engine's first listen is what makes Windows ask. Only its two buttons answer it: the flyout
/// closes on any loss of focus (a screenshot tool, a click elsewhere, Windows' own alert), so a
/// close never counts as an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstRun {
    /// The explanation is on show, or waits for the next open while the panel is closed, and
    /// the engine waits.
    Asking,
    /// Allow was pressed: Windows asks for elevation, then the elevated copy adds the rule. The
    /// consent prompt takes the focus, which closes the panel, so a close decides nothing here.
    Elevating,
    /// Answered, now or on an earlier run: the engine may start.
    Done,
}

impl FirstRun {
    /// `explained` says an earlier run wrote that the explanation was answered.
    pub fn new(explained: bool) -> FirstRun {
        if explained { FirstRun::Done } else { FirstRun::Asking }
    }

    /// The explanation stands in for every other view.
    pub fn shows(self) -> bool {
        self != FirstRun::Done
    }

    /// Allow: true when an elevation should start now.
    pub fn allow(&mut self) -> bool {
        if *self != FirstRun::Asking {
            return false;
        }
        *self = FirstRun::Elevating;
        true
    }

    /// Not now, pressed or invoked: true when the engine should start now. Not now while
    /// Windows asks for elevation waits for that answer.
    pub fn later(&mut self) -> bool {
        if *self != FirstRun::Asking {
            return false;
        }
        *self = FirstRun::Done;
        true
    }

    /// The panel closed, by Escape, the tray icon or a loss of focus: it answers nothing, in
    /// any state, so the engine keeps waiting and the next open shows the explanation again.
    /// True when the explanation still stands for every other view.
    pub fn closed(self) -> bool {
        self.shows()
    }

    /// The elevated copy ended, with the rule added or not, or the elevation was refused: true
    /// when the engine should start now. Without the rule, Windows' own prompt follows, which
    /// the explanation described.
    pub fn elevated(&mut self) -> bool {
        if *self != FirstRun::Elevating {
            return false;
        }
        *self = FirstRun::Done;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Users\Ada\AppData\Local\Mac2Windows\m2w-windows.exe";

    fn rule(allow: bool, profiles: i32) -> Rule {
        Rule {
            program: EXE.to_owned(),
            enabled: true,
            inbound: true,
            allow,
            profiles,
            protocol: PROTOCOL_TCP,
        }
    }

    fn private() -> Profiles {
        Profiles::from_mask(PROFILE_PRIVATE)
    }

    #[test]
    fn the_rule_lets_in_only_the_local_subnet() {
        // The keyword Windows Firewall documents for RemoteAddresses, which it matches without
        // case; "*" or an empty value would let in every address.
        assert_eq!(REMOTE_ADDRESSES, "LocalSubnet");
    }

    #[test]
    fn profiles_read_the_mask() {
        assert_eq!(Profiles::from_mask(0), Profiles::default());
        assert_eq!(Profiles::from_mask(7), Profiles { domain: true, private: true, public: true });
        assert_eq!(Profiles::from_mask(PROFILE_PUBLIC),
            Profiles { domain: false, private: false, public: true });
    }

    #[test]
    fn only_a_network_that_is_public_alone_blocks_discovery() {
        assert!(Profiles::from_mask(PROFILE_PUBLIC).only_public());
        // A virtual adapter on Public beside home Wi-Fi on Private.
        assert!(!Profiles::from_mask(PROFILE_PUBLIC | PROFILE_PRIVATE).only_public());
        assert!(!Profiles::from_mask(PROFILE_PUBLIC | PROFILE_DOMAIN).only_public());
        assert!(!Profiles::from_mask(0).only_public());
    }

    #[test]
    fn programs_compare_as_windows_paths() {
        assert!(same_program(EXE, &EXE.to_uppercase()));
        assert!(same_program(EXE, &EXE.replace('\\', "/")));
        assert!(same_program(&format!(r"\\?\{EXE}"), EXE));
        assert!(same_program(&format!("\"{EXE}\""), EXE));
        assert!(!same_program(EXE, r"C:\Other\m2w-windows.exe"));
        assert!(!same_program("", ""));
        assert!(!same_program("", EXE));
    }

    #[test]
    fn with_windows_defaults_and_no_rule_the_firewall_blocks() {
        let firewall = Firewall::default();
        assert!(!firewall.lets_in(EXE, PROFILE_PRIVATE));
        assert!(firewall.blocks(EXE, private()));
    }

    #[test]
    fn the_apps_rule_lets_connections_in() {
        let firewall = Firewall {
            rules: vec![rule(true, PROFILE_PRIVATE | PROFILE_DOMAIN)],
            ..Firewall::default()
        };
        assert!(firewall.lets_in(EXE, PROFILE_PRIVATE));
        assert!(firewall.lets_in(EXE, PROFILE_DOMAIN));
        assert!(!firewall.lets_in(EXE, PROFILE_PUBLIC));
        assert!(!firewall.blocks(EXE, private()));
    }

    #[test]
    fn a_block_rule_wins_over_an_allow_rule() {
        // Cancel on Windows' prompt makes Block rules, which win over the app's own.
        let firewall = Firewall {
            rules: vec![rule(true, PROFILE_PRIVATE), rule(false, PROFILE_PRIVATE)],
            ..Firewall::default()
        };
        assert!(firewall.blocks(EXE, private()));
        let in_the_way: Vec<bool> =
            firewall.rules.iter().map(|rule| rule.stands_in_the_way(EXE)).collect();
        assert_eq!(in_the_way, [false, true]);
    }

    #[test]
    fn only_enabled_block_rules_on_private_networks_are_turned_off() {
        assert!(rule(false, PROFILE_DOMAIN).stands_in_the_way(EXE));
        assert!(rule(false, 0x7FFF_FFFF).stands_in_the_way(EXE));
        assert!(!rule(false, PROFILE_PUBLIC).stands_in_the_way(EXE));
        let mut disabled = rule(false, PROFILE_PRIVATE);
        disabled.enabled = false;
        assert!(!disabled.stands_in_the_way(EXE));
        let mut outbound = rule(false, PROFILE_PRIVATE);
        outbound.inbound = false;
        assert!(!outbound.stands_in_the_way(EXE));
        assert!(!rule(false, PROFILE_PRIVATE).stands_in_the_way(r"C:\Otherpp.exe"));
    }

    #[test]
    fn rules_that_do_not_apply_are_left_out() {
        let mut other = rule(true, PROFILE_PRIVATE);
        other.program = r"C:\Other\app.exe".to_owned();
        let mut disabled = rule(true, PROFILE_PRIVATE);
        disabled.enabled = false;
        let mut outbound = rule(true, PROFILE_PRIVATE);
        outbound.inbound = false;
        let mut udp = rule(true, PROFILE_PRIVATE);
        udp.protocol = 17;
        let public_only = rule(true, PROFILE_PUBLIC);
        for unrelated in [other, disabled, outbound, udp, public_only] {
            let firewall = Firewall { rules: vec![unrelated.clone()], ..Firewall::default() };
            assert!(firewall.blocks(EXE, private()), "{unrelated:?}");
        }
        let mut any = rule(true, PROFILE_PRIVATE);
        any.protocol = PROTOCOL_ANY;
        assert!(!Firewall { rules: vec![any], ..Firewall::default() }.blocks(EXE, private()));
    }

    #[test]
    fn the_profiles_own_settings_decide_first() {
        let allowed = vec![rule(true, PROFILE_PRIVATE)];
        let off = Firewall {
            private: ProfileState { enabled: false, ..ProfileState::default() },
            rules: vec![rule(false, PROFILE_PRIVATE)],
            ..Firewall::default()
        };
        assert!(!off.blocks(EXE, private()));
        let block_all = Firewall {
            private: ProfileState { block_all: true, ..ProfileState::default() },
            rules: allowed,
            ..Firewall::default()
        };
        assert!(block_all.blocks(EXE, private()));
        let open = Firewall {
            private: ProfileState { default_allows: true, ..ProfileState::default() },
            ..Firewall::default()
        };
        assert!(!open.blocks(EXE, private()));
    }

    #[test]
    fn one_network_that_lets_connections_in_is_enough() {
        let firewall = Firewall {
            rules: vec![rule(true, PROFILE_PRIVATE)],
            ..Firewall::default()
        };
        let both = Profiles::from_mask(PROFILE_PRIVATE | PROFILE_DOMAIN);
        assert!(!firewall.blocks(EXE, both));
        assert!(firewall.blocks(EXE, Profiles::from_mask(PROFILE_DOMAIN)));
        // Nothing but Public, or nothing at all, is not the firewall's case.
        assert!(!firewall.blocks(EXE, Profiles::from_mask(PROFILE_PUBLIC)));
        assert!(!firewall.blocks(EXE, Profiles::default()));
    }

    #[test]
    fn a_public_network_comes_before_the_firewall() {
        let blocked = Firewall::default();
        assert_eq!(warning(Some(Profiles::from_mask(PROFILE_PUBLIC)), Some(&blocked), EXE),
            Some(Warning::PublicNetwork));
        assert_eq!(warning(Some(private()), Some(&blocked), EXE), Some(Warning::Firewall));
        let mixed = Profiles::from_mask(PROFILE_PUBLIC | PROFILE_PRIVATE);
        assert_eq!(warning(Some(mixed), Some(&blocked), EXE), Some(Warning::Firewall));
        let allowed = Firewall { rules: vec![rule(true, PROFILE_PRIVATE)], ..Firewall::default() };
        assert_eq!(warning(Some(mixed), Some(&allowed), EXE), None);
        // What could not be read warns of nothing.
        assert_eq!(warning(None, Some(&blocked), EXE), None);
        assert_eq!(warning(Some(private()), None, EXE), None);
        assert_eq!(warning(Some(Profiles::from_mask(PROFILE_PUBLIC)), None, EXE),
            Some(Warning::PublicNetwork));
    }

    #[test]
    fn the_first_run_waits_for_an_answer() {
        let mut run = FirstRun::new(false);
        assert!(run.shows());
        assert!(!run.elevated(), "nothing to end before Allow");
        assert!(run.later());
        assert_eq!(run, FirstRun::Done);
        assert!(!run.shows());
        assert!(!run.later() && !run.allow(), "answered once");
        assert_eq!(FirstRun::new(true), FirstRun::Done);
    }

    #[test]
    fn a_close_while_asking_answers_nothing() {
        let mut run = FirstRun::new(false);
        // A screenshot tool, a click elsewhere or Escape closes the panel, more than once.
        for _ in 0..3 {
            assert!(run.closed(), "the next open shows the explanation again");
            assert_eq!(run, FirstRun::Asking);
            assert!(run.shows());
        }
        // Only a button answers it, and either one still can.
        let mut later = run;
        assert!(later.later());
        assert_eq!(later, FirstRun::Done);
        assert!(!later.closed());
        assert!(run.allow());
        assert_eq!(run, FirstRun::Elevating);
    }

    #[test]
    fn a_close_during_elevation_decides_nothing() {
        let mut run = FirstRun::new(false);
        assert!(run.allow());
        assert!(!run.allow(), "one elevation at a time");
        // The consent prompt takes the focus and the panel closes.
        assert!(run.closed());
        assert_eq!(run, FirstRun::Elevating);
        assert!(!run.later(), "Not now waits for the elevation's answer");
        assert_eq!(run, FirstRun::Elevating);
        assert!(run.shows());
        assert!(run.elevated());
        assert_eq!(run, FirstRun::Done);
        assert!(!run.elevated());
    }
}
