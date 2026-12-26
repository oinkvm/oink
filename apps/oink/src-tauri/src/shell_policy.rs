//! Window lifetime and activation shared by the native constructors and tests.
use serde::{Deserialize, Serialize};

/// A login/background start stays windowless even if backend startup fails.
pub(crate) fn shows_on_start(login: bool, background: bool) -> bool {
    !login && !background
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum View {
    Main,
    About,
    Quit,
}

impl View {
    pub fn label(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::About => "about",
            Self::Quit => "quit",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        [Self::Main, Self::About, Self::Quit]
            .into_iter()
            .find(|view| view.label() == label)
    }
}

/// Only an explicit local user action requests activation. Backend events do
/// not prove that the sender owns Windows foreground permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    User,
    Background,
}

/// Provenance is local shell input, not a backend event with a suggestive name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenTrigger {
    Launch,
    SecondInstance,
    Hotkey,
    WindowAction,
    Backend,
}
impl OpenTrigger {
    pub fn activation(self) -> Activation {
        match self {
            Self::Launch | Self::SecondInstance | Self::Hotkey | Self::WindowAction => Activation::User,
            Self::Backend => Activation::Background,
        }
    }
}

/// Wait for committed DOM/fonts, never for a frame from an invisible WebView.
/// Generations keep a late acknowledgement from a destroyed view from revealing
/// its replacement; repeated launch/reopen requests share the pending creation.
#[derive(Debug, Default)]
pub struct WindowReadyGate {
    next_generation: u32,
    windows: std::collections::HashMap<String, WindowReadiness>,
    #[cfg(any(windows, test))]
    foreground: std::collections::HashSet<&'static str>,
}
#[derive(Debug)]
struct WindowReadiness {
    generation: u32,
    creating: bool,
    ready: bool,
    revealed: bool,
}
impl WindowReadiness {
    fn take_reveal(&mut self) -> bool {
        if self.creating || !self.ready || self.revealed {
            return false;
        }
        self.revealed = true;
        true
    }
}
impl WindowReadyGate {
    pub fn begin_creation(&mut self, label: &str) -> u32 {
        self.next_generation = self
            .next_generation
            .checked_add(1)
            .expect("window generation exhausted");
        let generation = self.next_generation;
        self.windows.insert(
            label.to_owned(),
            WindowReadiness {
                generation,
                creating: true,
                ready: false,
                revealed: false,
            },
        );
        generation
    }
    pub fn created(&mut self, label: &str) -> bool {
        let Some(window) = self.windows.get_mut(label) else {
            return false;
        };
        window.creating = false;
        window.take_reveal()
    }
    // An explicit open can arrive on either side of a background request
    // during WebView startup. Consume that intent only at the actual reveal.
    #[cfg(any(windows, test))]
    pub(crate) fn request_activation(&mut self, view: View, activation: Activation) {
        if activation == Activation::User {
            self.foreground.insert(view.label());
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn take_activation(&mut self, label: &str) -> Activation {
        if self.foreground.remove(label) {
            Activation::User
        } else {
            Activation::Background
        }
    }

    pub fn forget(&mut self, label: &str) {
        #[cfg(any(windows, test))]
        self.foreground.remove(label);
        self.windows.remove(label);
    }
    pub fn ready(&mut self, label: &str, generation: u32) -> bool {
        let Some(window) = self.windows.get_mut(label) else {
            return false;
        };
        if window.generation != generation {
            return false;
        }
        window.ready = true;
        window.take_reveal()
    }
    pub fn can_show(&self, label: &str) -> bool {
        self.windows
            .get(label)
            .is_some_and(|window| window.ready && !window.creating)
    }
}

#[cfg(test)]
mod window_ready_tests {
    use super::*;
    #[test]
    fn acknowledgement_during_native_creation_waits_and_only_reveals_once() {
        let mut gate = WindowReadyGate::default();
        let generation = gate.begin_creation("main");
        assert!(!gate.ready("main", generation));
        assert!(!gate.can_show("main"));
        assert!(gate.created("main"));
        assert!(
            !gate.ready("main", generation),
            "late/duplicate ready must not steal focus"
        );
        assert!(!gate.created("main"));
        assert!(
            gate.can_show("main"),
            "an explicit later open still restores the window"
        );
    }
    #[test]
    fn startup_showwindow_and_reopen_coalesce_until_dom_ready_without_a_paint() {
        let mut gate = WindowReadyGate::default();
        let generation = gate.begin_creation("main");
        assert!(!gate.created("main"));
        for _ in 0..3 {
            assert!(!gate.can_show("main"));
        }
        assert!(gate.ready("main", generation));
        assert!(!gate.ready("main", generation));
        assert!(gate.can_show("main"));
    }
    #[test]
    fn tray_open_survives_a_background_request_only_until_reveal_or_close() {
        let mut gate = WindowReadyGate::default();
        gate.request_activation(View::Main, Activation::User);
        let generation = gate.begin_creation("main");
        assert!(!gate.created("main"));
        gate.request_activation(View::Main, Activation::Background);
        assert!(gate.ready("main", generation));
        assert_eq!(gate.take_activation("main"), Activation::User);
        assert_eq!(gate.take_activation("main"), Activation::Background);
        gate.request_activation(View::Main, Activation::User);
        gate.forget("main");
        assert_eq!(gate.take_activation("main"), Activation::Background);
    }
    #[test]
    fn destroyed_failed_and_recreated_views_reject_old_acknowledgements() {
        let mut gate = WindowReadyGate::default();
        let old = gate.begin_creation("main");
        gate.forget("main");
        assert!(!gate.ready("main", old));
        assert!(!gate.can_show("main"));
        let current = gate.begin_creation("main");
        assert_ne!(old, current);
        assert!(!gate.created("main"));
        assert!(!gate.ready("main", old));
        assert!(!gate.can_show("main"));
        let about = gate.begin_creation("about");
        assert!(!gate.created("about"));
        assert!(gate.ready("about", about));
        assert!(!gate.can_show("main"));
        assert!(gate.ready("main", current));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn login_and_background_starts_never_request_a_window() {
        for background in [false, true] {
            assert!(!super::shows_on_start(true, background));
        }
        assert!(!super::shows_on_start(false, true));
        assert!(super::shows_on_start(false, false));
    }
    use super::*;

    #[test]
    fn window_labels_round_trip() {
        for view in [View::Main, View::About, View::Quit] {
            assert_eq!(View::from_label(view.label()), Some(view));
        }
        assert_eq!(View::from_label("untrusted"), None);
    }

    #[test]
    fn update_flow_has_no_window_of_its_own() {
        // The update dialog is a modal inside the main window.
        assert_eq!(View::from_label("upgrade"), None);
        assert!(serde_json::from_str::<View>("\"upgrade\"").is_err());
    }
}

#[cfg(test)]
mod activation_tests {
    use super::*;
    #[test]
    fn only_local_user_triggers_request_activation() {
        for trigger in [
            OpenTrigger::Launch,
            OpenTrigger::SecondInstance,
            OpenTrigger::Hotkey,
            OpenTrigger::WindowAction,
        ] {
            assert_eq!(trigger.activation(), Activation::User);
        }
        assert_eq!(OpenTrigger::Backend.activation(), Activation::Background);
    }
}
