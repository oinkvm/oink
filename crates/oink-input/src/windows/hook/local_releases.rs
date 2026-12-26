//! Match a third-party UP to the original hook press, even if CallNext or
//! native work reenters while State is borrowed. Never store ordinary key
//! identities in diagnostics.
use super::*;
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(super) struct Press {
    code: KeyCode,
    pub(super) generation: u64,
    swallowed: bool,
    output: KeyCode,
    physical: bool,
}
#[derive(Default)]
struct Ledger {
    next: u64,
    active: HashMap<KeyCode, Press>,
    // Some remappers replace UP entirely, others also let the hardware UP
    // through. That tail must not release a newer, software-generated press.
    replaced: HashSet<KeyCode>,
}
thread_local! { static LEDGER: RefCell<Ledger> = RefCell::new(Ledger::default()); }

pub(super) fn first_down(code: KeyCode, output: KeyCode, physical: bool, swallowed: bool) {
    LEDGER.with_borrow_mut(|ledger| {
        ledger.next = ledger.next.wrapping_add(1);
        let generation = ledger.next;
        ledger.active.insert(
            code,
            Press {
                code,
                output,
                generation,
                swallowed,
                physical,
            },
        );
    });
}
fn identity(info: &KBDLLHOOKSTRUCT) -> Option<KeyCode> {
    let sc = keyboard_scancode(info)?;
    Some(keymap::scancode_to_hid(sc).unwrap_or_else(|| KeyCode::new(0xFFAB, sc)))
}

pub(super) fn current(info: &KBDLLHOOKSTRUCT) -> Option<Press> {
    let code = identity(info)?;
    LEDGER.with_borrow(|ledger| ledger.active.get(&code).copied())
}
impl Press {
    pub(super) fn shared_modifier(self) -> bool {
        self.output.is_modifier() && crate::capture_loop::injected_key_held(self.output)
    }

    pub(super) fn swallow_replacement(self, local_down: bool) -> bool {
        // Passing a native UP would also lift an identical injected key
        // owned by a different source. Its final routed UP releases Windows.
        (self.swallowed && !local_down) || crate::capture_loop::injected_key_held(self.output)
    }

    // CallNext may already have ended this press. Retire its physical
    // observation now, even if routing must wait for a borrowed owner.
    pub(super) fn accept_replacement(self) -> bool {
        LEDGER.with_borrow_mut(|ledger| {
            let Some(active) = ledger.active.get_mut(&self.code) else {
                return false;
            };
            if active.generation != self.generation {
                return false;
            }
            if std::mem::take(&mut active.physical) {
                ledger.replaced.insert(self.code);
                external::retire_physical_key(self.code);
            }
            true
        })
    }

    pub(super) fn still_current(self) -> bool {
        LEDGER.with_borrow(|l| {
            l.active
                .get(&self.code)
                .is_some_and(|p| p.generation == self.generation)
        })
    }
}

pub(super) fn physical_tail(info: &KBDLLHOOKSTRUCT, down: bool) -> bool {
    let Some(code) = identity(info) else {
        return false;
    };
    LEDGER.with_borrow_mut(|ledger| {
        // A new physical DOWN starts a fresh generation even if the previous
        // UP was entirely replaced. Never swallow that new press's own UP.
        let replaced = ledger.replaced.remove(&code);
        if down && let Some(press) = ledger.active.get_mut(&code) {
            press.physical = true;
        }
        replaced && !down
    })
}

pub(super) fn forget(code: KeyCode) {
    LEDGER.with_borrow_mut(|ledger| {
        ledger.active.remove(&code);
    });
}
pub(super) fn clear() {
    LEDGER.with_borrow_mut(|ledger| {
        ledger.active.clear();
        ledger.replaced.clear();
    });
}
