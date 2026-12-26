//! Disabled keyboard source mode. Remote injection never enters this gate.
use super::*;
use std::collections::BTreeSet;

/// Exact source chord, either modifier side, held for one second.
pub const KEYBOARD_RELEASE_HOLD_US: Micros = 1_000_000;
pub const KEYBOARD_RELEASE_KEYS: [&str; 4] = ["Ctrl", "Alt", "Shift", "U"];
static RELEASE_CHORD: std::sync::LazyLock<crate::Chord> =
    std::sync::LazyLock::new(|| crate::Chord::parse(&KEYBOARD_RELEASE_KEYS).expect("valid keyboard release chord"));

#[derive(Debug, Default)]
pub(super) struct Keyboard {
    pub(super) session_locked: bool,
    down: BTreeSet<KeyCode>,
    local_passed: BTreeSet<KeyCode>,
    pointer_seed: BTreeSet<KeyCode>,
    suppressed: BTreeSet<KeyCode>,
    since: Option<Micros>,
    injected_down: BTreeSet<KeyCode>,
    injected_since: Option<Micros>,
}
impl Keyboard {
    pub(super) fn retire_modifier(&mut self, code: KeyCode) {
        self.down.remove(&code);
        self.local_passed.remove(&code);
        self.pointer_seed.remove(&code);
        self.suppressed.remove(&code);
        self.since = None;
    }

    pub(super) fn adopt_injected(&mut self, code: KeyCode) {
        // Disable/withdrawal cleanup now releases through the shared target.
        self.local_passed.remove(&code);
    }

    pub(super) fn suppress(&mut self, code: KeyCode) {
        self.suppressed.insert(code);
        self.local_passed.remove(&code);
    }
    pub(super) fn record_pass(&mut self, ev: &CapturedEvent, disposition: Disposition) {
        if let InputEvent::Key { code, pressed } = ev.event {
            if !pressed {
                self.local_passed.remove(&code);
            } else if ev.physical && disposition == Disposition::Pass {
                self.local_passed.insert(code);
            }
        }
    }
    fn exact(&self) -> bool {
        Self::exact_keys(&self.down)
    }
    fn exact_keys(down: &BTreeSet<KeyCode>) -> bool {
        down.len() == KEYBOARD_RELEASE_KEYS.len()
            && down.contains(&RELEASE_CHORD.key)
            && crate::Mods::held(down.iter().copied()) == RELEASE_CHORD.mods
    }
    pub(super) fn cancel_injected_release_hold(&mut self) {
        self.injected_down.clear();
        self.injected_since = None;
    }
    pub(super) fn cancel_release_hold(&mut self) {
        self.since = None;
        self.down.clear();
        self.cancel_injected_release_hold();
    }
    pub(super) fn deadline(&self, disabled: bool) -> Option<Micros> {
        self.since
            .filter(|_| disabled && self.exact())
            .into_iter()
            .chain(
                self.injected_since
                    .filter(|_| disabled && Self::exact_keys(&self.injected_down)),
            )
            .map(|t| t + KEYBOARD_RELEASE_HOLD_US)
            .min()
    }
}
impl Router {
    /// Observe other applications' input without changing its routing policy.
    /// Keep its chord separate from hardware and Oink's own injected echoes.
    pub fn observe_injected_disable_release(&mut self, code: KeyCode, pressed: bool, now: Micros) {
        if self.fully_paused || !(self.keyboard_disabled() || self.mouse_disabled()) {
            self.keyboard.injected_down.clear();
            self.keyboard.injected_since = None;
            return;
        }
        if pressed {
            self.keyboard.injected_down.insert(code);
        } else {
            self.keyboard.injected_down.remove(&code);
        }
        if !Keyboard::exact_keys(&self.keyboard.injected_down) {
            self.keyboard.injected_since = None;
        } else if self.keyboard.injected_since.is_none() {
            self.keyboard.injected_since = Some(now);
        }
    }

    pub(super) fn brightness_event(&mut self, event: &InputEvent) -> Option<Disposition> {
        let InputEvent::Key { code, pressed } = *event else {
            return None;
        };
        if self.cfg.os != Os::MacOS || !code.is_brightness() {
            return None;
        }
        // These source-device controls bypass ordinary key transforms/hotkeys.
        // Command opts into controlling the remote focus; keep the first DOWN's route
        // for repeats and UP, including a local DOWN followed by Command/focus changes.
        if pressed {
            if let Some(targets) = self.keys.get(&code).cloned() {
                if !targets.contains(&Target::Local) {
                    self.forward_key_repeat(code, &targets);
                }
                return Some(disposition_for(targets.contains(&Target::Local)));
            }
            let target = if !self.keyboard_local()
                && [KeyCode::LEFT_GUI, KeyCode::RIGHT_GUI]
                    .iter()
                    .any(|k| self.keys.contains_key(k))
                && let Target::Remote(peer) = self.current_target()
            {
                Target::Remote(peer)
            } else {
                Target::Local
            };
            self.keys.insert(code, vec![target]);
            self.key_repeats.remove(&code);
            if let Target::Remote(peer) = target {
                self.send(peer, Message::Input(InputMsg::Key { code, pressed }));
            }
            Some(disposition_for(target == Target::Local))
        } else {
            let targets = self.keys.remove(&code).unwrap_or_else(|| vec![Target::Local]);
            Some(disposition_for(self.release_local_key(code, targets)))
        }
    }

    pub(super) fn cancel_fn_for_function_row(&mut self) {
        if self.cfg.os != Os::MacOS || !self.fn_sync_held || !self.keyboard.down.iter().copied().any(fn_row_key) {
            return;
        }
        // macOS can translate the same F-row gesture into a function or NX media
        // key before our session tap sees it. Retire only this source's mapped Fn
        // contribution, before routing that key; do not synthesize native Fn UP
        // or try to undo the system's local action. The dropped route keeps Fn
        // repeats and crossings from restoring it until a fresh physical press.
        self.fn_sync_held = false;
        let targets = self.keys.remove(&KeyCode::APPLE_FN).unwrap_or_else(|| {
            if (self.keyboard_local() || self.current_target() == Target::Local)
                && self.map_key(self.me(), KeyCode::APPLE_FN) == KeyCode::APPLE_FN
            {
                vec![Target::Local]
            } else {
                vec![Target::Dropped]
            }
        });
        let (native, mapped): (Vec<_>, Vec<_>) = targets.into_iter().partition(|t| *t == Target::Local);
        self.release_local_key(KeyCode::APPLE_FN, mapped);
        self.keys.insert(
            KeyCode::APPLE_FN,
            if native.is_empty() {
                vec![Target::Dropped]
            } else {
                native
            },
        );
    }

    /// Modifier flags on local physical pointer events must exclude blocked hardware
    /// modifiers, while preserving any modifier held by a remote injected source.
    pub fn keyboard_pointer_modifiers(&self) -> Vec<KeyCode> {
        let groups = [
            [KeyCode::LEFT_CTRL, KeyCode::RIGHT_CTRL],
            [KeyCode::LEFT_SHIFT, KeyCode::RIGHT_SHIFT],
            [KeyCode::LEFT_ALT, KeyCode::RIGHT_ALT],
            [KeyCode::LEFT_GUI, KeyCode::RIGHT_GUI],
            [KeyCode::new(0xff, 3), KeyCode::new(0xff, 3)],
        ];
        groups
            .into_iter()
            .filter(|g| {
                g.iter().any(|k| {
                    (self.keyboard.down.contains(k)
                        || (self.keyboard_disabled() && self.keyboard.pointer_seed.contains(k)))
                        && (self.keyboard_key_blocked(Some(*k))
                            || self.keys.get(k).is_some_and(|targets| {
                                !targets.contains(&Target::Local) && !targets.contains(&Target::LocalInjected)
                            }))
                }) && !g.iter().any(|k| self.key_refs.contains_key(k))
            })
            .flatten()
            .collect()
    }
    pub fn keyboard_disabled(&self) -> bool {
        self.cfg.settings.keyboard_mode == InputMode::Disabled
    }
    pub fn keyboard_key_blocked(&self, code: Option<KeyCode>) -> bool {
        if code.is_some_and(KeyCode::is_brightness) {
            return false;
        }
        (!self.fully_paused && self.keyboard_disabled()) || code.is_some_and(|k| self.keyboard.suppressed.contains(&k))
    }

    pub fn release_session_keys(&mut self, keys: &[KeyCode]) {
        if self.cfg.os == Os::Windows
            && keys.iter().any(|k| {
                matches!(
                    *k,
                    KeyCode::LEFT_ALT | KeyCode::RIGHT_ALT | KeyCode::LEFT_GUI | KeyCode::RIGHT_GUI
                ) && !self.key_refs.contains_key(k)
                    && !self.keyboard.suppressed.contains(k)
            })
        {
            self.inject_menu_mask();
        }
        for &code in keys {
            if self.key_refs.contains_key(&code) {
                continue;
            }
            if code.is_modifier() || code == KeyCode::new(0xff, 3) {
                self.keyboard.pointer_seed.insert(code);
            }
            if !self.keyboard.suppressed.contains(&code) {
                self.out.push(Output::Inject(InjectEvent::Key { code, pressed: false }));
            }
        }
    }
    pub fn release_input_disables(&mut self) {
        if !self.keyboard_disabled() && !self.mouse_disabled() {
            return;
        }
        self.out.push(Output::Status(StatusEvent::InputDisablesReleased));
        self.keyboard.since = None;
        self.keyboard.injected_since = None;
        self.keyboard.injected_down.clear();
        let mut settings = self.cfg.settings.clone();
        for mode in [&mut settings.keyboard_mode, &mut settings.mouse_mode] {
            if *mode == InputMode::Disabled {
                *mode = InputMode::Shared;
            }
        }
        self.set_settings(settings);
    }
    /// Compatibility convenience command; the routing setting is the sole state.
    pub fn set_keyboard_disabled(&mut self, disabled: bool) {
        if self.keyboard_disabled() == disabled {
            return;
        }
        let mut settings = self.cfg.settings.clone();
        if disabled {
            settings.keyboard_mode = InputMode::Disabled;
        } else if settings.keyboard_mode == InputMode::Disabled {
            settings.keyboard_mode = InputMode::Shared;
        }
        self.set_settings(settings);
    }
    pub(super) fn keyboard_mode_changed(&mut self, disabled: bool) {
        self.publish_lock_escape();
        self.keyboard.since = None;
        self.keyboard.cancel_injected_release_hold();
        self.keyboard.pointer_seed.clear();
        // Presses made under the guard (including its release chord) must be lifted
        // before they can start a new gesture. Auto-repeat cannot revive them.
        self.keyboard.suppressed.extend(self.keyboard.down.iter().copied());
        if disabled {
            self.cancel_caps();
            self.release_local_transformed();
            // Alt/Win released for cleanup must not activate a menu or Start.
            self.mask_menu_keys();
            let keys: Vec<_> = self.keys.drain().collect();
            for (code, targets) in keys {
                self.keyboard.suppressed.insert(code);
                if self.release_local_key(code, targets) {
                    self.keyboard.local_passed.insert(code);
                }
            }
            let passed = std::mem::take(&mut self.keyboard.local_passed);
            for code in passed {
                self.keyboard.suppressed.insert(code);
                if !self.key_refs.contains_key(&code) {
                    self.out.push(Output::Inject(InjectEvent::Key { code, pressed: false }));
                }
            }
        }
        self.out.push(Output::Status(StatusEvent::KeyboardDisabled(disabled)));
    }

    pub(super) fn retire_source_keyboard(&mut self) {
        self.fn_sync_held = false;
        self.cancel_caps();
        self.mask_menu_keys();
        let keys: Vec<_> = self.keys.drain().collect();
        let mut native = std::mem::take(&mut self.keyboard.local_passed);
        for (code, targets) in keys {
            self.keyboard.suppressed.insert(code);
            if self.release_local_key(code, targets) {
                native.insert(code);
            }
        }
        self.keyboard.suppressed.extend(self.keyboard.down.iter().copied());
        let mut released = HashSet::new();
        for code in native {
            self.keyboard.suppressed.insert(code);
            let mapped = self.local_mapped.get(&code).copied().unwrap_or(code);
            if mapped != KeyCode::NONE && !self.key_refs.contains_key(&mapped) && released.insert(mapped) {
                self.out.push(Output::Inject(InjectEvent::Key {
                    code: mapped,
                    pressed: false,
                }));
            }
        }
        self.local_mapped.clear();
        self.local_rewrite = None;
        self.key_repeats.clear();
    }

    /// Session transitions retire physical chord/tail observations, never the
    /// saved source mode. Credential input is not a source of presses for this tracker.
    pub fn keyboard_session_locked(&mut self, locked: Option<bool>) {
        // A capturable lock curtain can still deliver key events. Retire any
        // remote repeats before the next press; an unknown observation cannot
        // clear an observed lock. Disabled-source guards remain authoritative.
        if let Some(locked) = locked
            && locked != self.keyboard.session_locked
        {
            // A held key still belongs to its original destination even if
            // focus has since come home.
            if locked
                && !self.keyboard_local()
                && (self.holder != self.me()
                    || self
                        .keys
                        .values()
                        .flatten()
                        .any(|target| matches!(target, Target::Remote(_))))
            {
                self.retire_source_keyboard();
            }
            self.keyboard.session_locked = locked;
            self.publish_lock_escape();
        }
        if (self.keyboard_disabled() || self.mouse_disabled()) && locked.is_some() {
            self.keyboard.since = None;
            self.keyboard.cancel_release_hold();
            self.keyboard.suppressed.clear();
            self.keyboard.pointer_seed.clear();
        }
    }

    pub(super) fn keyboard_event(&mut self, ev: &CapturedEvent, now: Micros) -> Option<Disposition> {
        let InputEvent::Key { code, pressed } = ev.event else {
            return None;
        };
        if !ev.physical {
            self.observe_injected_disable_release(code, pressed, now);
        }
        if self.keyboard_disabled() && ev.physical && code.is_brightness() {
            // Return Pass here, before suppression, transforms and forwarding.
            return Some(Disposition::Pass);
        }
        if ev.physical {
            if pressed {
                self.keyboard.down.insert(code);
            } else {
                self.keyboard.down.remove(&code);
            }
        } else if !pressed {
            // Native lost-UP reconciliation only retires identities; it cannot arm release.
            self.keyboard.down.remove(&code);
        }
        let suppressed = self.keyboard.suppressed.contains(&code);
        if !pressed {
            self.keyboard.suppressed.remove(&code);
        }
        let disabled = self.keyboard_disabled() || self.mouse_disabled();
        if disabled && !self.fully_paused && ev.physical {
            let exact = self.keyboard.exact();
            if !exact {
                self.keyboard.since = None;
            } else if self.keyboard.since.is_none() {
                self.keyboard.since = Some(now);
            }
            // Releasing an unrelated key can leave exactly the escape chord.
            // Start the hold above, but route that UP to its original target.
            // A repeat while exact must not claim a previously routed UP either.
            if self.keyboard_disabled() || (pressed && exact) {
                if pressed && (self.keyboard_disabled() || !self.keys.contains_key(&code)) {
                    self.keyboard.suppressed.insert(code);
                }
                return Some(Disposition::Swallow);
            }
        }
        if !disabled || !self.keyboard.exact() {
            self.keyboard.since = None;
        }
        suppressed.then_some(Disposition::Swallow)
    }
}

fn fn_row_key(code: KeyCode) -> bool {
    (code.page() == KeyCode::PAGE_KEYBOARD && matches!(code.usage(), 0x3a..=0x45))
        || code.is_brightness()
        || code.is_volume()
        || (code.page() == KeyCode::PAGE_CONSUMER && matches!(code.usage(), 0xcd | 0xb3..=0xb6))
}
